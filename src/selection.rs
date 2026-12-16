//! What goes on one player: the whole library minus what is left out, or only
//! the music chosen for it.
//!
//! A [`Selection`] is saved per player in `sync.json` (`devices.<id>.selection`)
//! and is a list of rules, not a list of files, so it stays live: an artist
//! rule picks up an album added later, and a playlist rule follows the
//! playlist as it changes.
//!
//! * artist = a top-level library folder (what `excluded_albums` already uses);
//! * album = a file's parent folder (what the album sample uses);
//! * track = a library path, plus its content key so a moved file is found again;
//! * playlist = a playlist by source and name (library playlists resolve here;
//!   AudioMuse and Navidrome playlists are planned by `playlists.rs`).
//!
//! The most specific rule wins: track › playlist › album › artist › mode. On a
//! tie, exclude wins. A chosen playlist brings its tracks even from an
//! excluded artist or album, so no playlist points at a missing file. Excluding
//! a playlist only keeps the playlist itself off the player.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::storage;
use crate::sync::FileEntry;

/// Whether music not named by a rule goes on the player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// The whole library, minus what `exclude` names.
    #[default]
    All,
    /// Only what `include` names.
    Chosen,
}

/// One rule. In `sync.json`: `{"artist": "Radiohead"}`,
/// `{"album": "Radiohead/OK Computer"}`,
/// `{"track": "Radiohead/OK Computer/01 Airbag.flac", "key": "flac-…"}`,
/// `{"playlist": "library", "name": "Road Trip"}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Rule {
    Track {
        track: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        key: String,
    },
    Album {
        album: String,
    },
    Artist {
        artist: String,
    },
    Playlist {
        /// `library`, `audiomuse` or `navidrome`.
        playlist: String,
        #[serde(default)]
        name: String,
        /// The source's own id (Navidrome), when it has one.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
    },
}

impl Rule {
    /// Specificity: a higher level overrides a lower one.
    fn level(&self) -> u8 {
        match self {
            Rule::Track { .. } => LEVEL_TRACK,
            Rule::Playlist { .. } => LEVEL_PLAYLIST,
            Rule::Album { .. } => LEVEL_ALBUM,
            Rule::Artist { .. } => LEVEL_ARTIST,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Rule::Track { track, .. } => format!("track {track}"),
            Rule::Album { album } => format!("album {album}"),
            Rule::Artist { artist } => format!("artist {artist}"),
            Rule::Playlist { playlist, name, .. } => format!("{playlist} playlist “{name}”"),
        }
    }
}

const LEVEL_DEFAULT: u8 = 0;
const LEVEL_ARTIST: u8 = 1;
const LEVEL_ALBUM: u8 = 2;
const LEVEL_PLAYLIST: u8 = 3;
const LEVEL_TRACK: u8 = 4;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<Rule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<Rule>,
}

impl Selection {
    /// The whole library with nothing left out: today's behaviour, and not
    /// written to `sync.json`.
    pub fn is_default(&self) -> bool {
        self.mode == Mode::All && self.include.is_empty() && self.exclude.is_empty()
    }

    /// Whether a library playlist (by file name) goes on the player.
    pub fn wants_library_playlist(&self, file_name: &str) -> bool {
        let key = playlist_key(file_name);
        let named = |rules: &[Rule]| {
            rules.iter().any(|r| matches!(r, Rule::Playlist { playlist, name, .. }
                if playlist.eq_ignore_ascii_case("library") && playlist_key(name) == key))
        };
        if named(&self.exclude) {
            return false;
        }
        self.mode == Mode::All || named(&self.include)
    }

    /// One-line summary for Settings and the dashboard.
    pub fn summary(&self) -> String {
        if self.is_default() {
            return "whole library".into();
        }
        let count = |rules: &[Rule]| {
            let mut c = [0usize; 4];
            for r in rules {
                match r {
                    Rule::Artist { .. } => c[0] += 1,
                    Rule::Album { .. } => c[1] += 1,
                    Rule::Track { .. } => c[2] += 1,
                    Rule::Playlist { .. } => c[3] += 1,
                }
            }
            let parts: Vec<String> = [("artist", c[0]), ("album", c[1]), ("track", c[2]), ("playlist", c[3])]
                .into_iter()
                .filter(|(_, n)| *n > 0)
                .map(|(what, n)| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
                .collect();
            parts.join(", ")
        };
        match self.mode {
            Mode::Chosen if self.exclude.is_empty() => format!("chosen: {}", count(&self.include)),
            Mode::Chosen => format!("chosen: {}; left out: {}", count(&self.include), count(&self.exclude)),
            Mode::All if self.include.is_empty() => format!("whole library, left out: {}", count(&self.exclude)),
            Mode::All => format!("whole library, left out: {}; kept: {}", count(&self.exclude), count(&self.include)),
        }
    }
}

/// A playlist name compared the way the playlist planner does: no extension, case folded.
fn playlist_key(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    for ext in [".m3u8", ".m3u"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    lower
}

/// A library playlist offered to the resolver: its file name and the library
/// files it lists.
#[derive(Clone, Debug, Default)]
pub struct LibraryPlaylist {
    pub name: String,
    pub tracks: Vec<String>,
}

/// Why a file is on the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Not named by any rule; the mode puts it on.
    Library,
    Rule(Rule),
}

impl Reason {
    pub fn describe(&self) -> String {
        match self {
            Reason::Library => "whole library".into(),
            Reason::Rule(r) => r.describe(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Resolved {
    /// Files to put on the player, most important first (the order a budget fills).
    pub files: Vec<(FileEntry, Reason)>,
    /// Include rules that matched no file (moved or deleted).
    pub unresolved: Vec<Rule>,
    /// Playlist rules for sources resolved elsewhere (AudioMuse, Navidrome).
    pub deferred: Vec<Rule>,
    /// Files per include rule, for the log.
    pub counts: Vec<(Rule, usize)>,
}

/// Lookups over one library, built once and reused for every selection
/// (the picker re-resolves on each key).
pub struct Resolver {
    library: Vec<FileEntry>,
    folded: Vec<String>,
    by_rel: HashMap<String, usize>,
    by_key: HashMap<String, usize>,
    by_artist: HashMap<String, Vec<usize>>,
    by_album: HashMap<String, Vec<usize>>,
    by_playlist: HashMap<String, Vec<usize>>,
}

impl Resolver {
    /// `library` is every library file the player may hold (the library-wide
    /// exclusions already applied); `playlists` are the library playlists.
    pub fn new(library: Vec<FileEntry>, playlists: &[LibraryPlaylist]) -> Self {
        let folded: Vec<String> = library.iter().map(|e| storage::fold_rel(&e.rel_path)).collect();
        let mut by_artist: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_album: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in folded.iter().enumerate() {
            by_artist.entry(f.split('/').next().unwrap_or("").to_string()).or_default().push(i);
            by_album.entry(f.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default()).or_default().push(i);
        }
        let by_rel: HashMap<String, usize> = folded.iter().enumerate().map(|(i, f)| (f.clone(), i)).collect();
        let by_key = library
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.content_key.is_empty())
            .map(|(i, e)| (e.content_key.clone(), i))
            .collect();
        let mut by_playlist: HashMap<String, Vec<usize>> = HashMap::new();
        for p in playlists {
            let hits = by_playlist.entry(playlist_key(&p.name)).or_default();
            hits.extend(p.tracks.iter().filter_map(|t| by_rel.get(&storage::fold_rel(t)).copied()));
        }
        Resolver { library, folded, by_rel, by_key, by_artist, by_album, by_playlist }
    }

    /// The files a rule names; None for playlists resolved elsewhere.
    fn matches(&self, rule: &Rule) -> Option<Vec<usize>> {
        Some(match rule {
            Rule::Artist { artist } => self.by_artist.get(&storage::fold_rel(artist)).cloned().unwrap_or_default(),
            Rule::Album { album } => self.by_album.get(&storage::fold_rel(album)).cloned().unwrap_or_default(),
            Rule::Track { track, key } => self
                .by_rel
                .get(&storage::fold_rel(track))
                .or_else(|| (!key.is_empty()).then(|| self.by_key.get(key)).flatten())
                .copied()
                .into_iter()
                .collect(),
            Rule::Playlist { playlist, name, .. } => {
                if !playlist.eq_ignore_ascii_case("library") {
                    return None;
                }
                self.by_playlist.get(&playlist_key(name)).cloned().unwrap_or_default()
            }
        })
    }

    /// Per file: on the player, and the include rule that put it there (None:
    /// the whole-library mode did).
    fn decide(&self, sel: &Selection, out: Option<&mut Resolved>) -> Vec<Option<Option<usize>>> {
        let n = self.library.len();
        let mut inc: Vec<Option<(u8, usize)>> = vec![None; n];
        let mut exc: Vec<u8> = vec![LEVEL_DEFAULT; n];
        let mut report = Resolved::default();
        for (ri, rule) in sel.include.iter().enumerate() {
            let Some(hits) = self.matches(rule) else {
                report.deferred.push(rule.clone());
                continue;
            };
            if hits.is_empty() {
                report.unresolved.push(rule.clone());
            }
            let level = rule.level();
            for &i in &hits {
                if inc[i].map_or(true, |(l, _)| level > l) {
                    inc[i] = Some((level, ri));
                }
            }
            report.counts.push((rule.clone(), hits.len()));
        }
        for rule in &sel.exclude {
            // excluding a playlist keeps the playlist off, not its tracks
            if matches!(rule, Rule::Playlist { .. }) {
                continue;
            }
            let level = rule.level();
            for i in self.matches(rule).unwrap_or_default() {
                exc[i] = exc[i].max(level);
            }
        }
        if let Some(out) = out {
            *out = report;
        }
        (0..n)
            .map(|i| {
                let (level, rule) = inc[i].map_or((LEVEL_DEFAULT, None), |(l, r)| (l, Some(r)));
                let keep = if level == LEVEL_DEFAULT && exc[i] == LEVEL_DEFAULT { sel.mode == Mode::All } else { level > exc[i] };
                keep.then_some(rule)
            })
            .collect()
    }

    /// Per file: whether it goes on the player. Cheap enough for every key.
    pub fn chosen(&self, sel: &Selection) -> Vec<bool> {
        self.decide(sel, None).into_iter().map(|d| d.is_some()).collect()
    }

    pub fn resolve(&self, sel: &Selection) -> Resolved {
        let mut out = Resolved::default();
        let decided = self.decide(sel, Some(&mut out));
        let mut picked: Vec<(u8, usize, Reason)> = decided
            .into_iter()
            .enumerate()
            .filter_map(|(i, d)| {
                d.map(|rule| match rule {
                    Some(ri) => (sel.include[ri].level(), i, Reason::Rule(sel.include[ri].clone())),
                    None => (LEVEL_DEFAULT, i, Reason::Library),
                })
            })
            .collect();
        // budget order: the most specific choices first, then by path
        picked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| self.folded[a.1].cmp(&self.folded[b.1])));
        out.files = picked.into_iter().map(|(_, i, reason)| (self.library[i].clone(), reason)).collect();
        out
    }
}

/// Which files the selection puts on the player. `library` is every library
/// file the player may hold (the library-wide exclusions already applied);
/// `playlists` are the library playlists.
pub fn resolve(sel: &Selection, library: &[FileEntry], playlists: &[LibraryPlaylist]) -> Resolved {
    Resolver::new(library.to_vec(), playlists).resolve(sel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(paths: &[&str]) -> Vec<FileEntry> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| FileEntry { rel_path: p.to_string(), size: 10, mtime: 0.0, content_key: format!("k{i}") })
            .collect()
    }

    fn names(r: &Resolved) -> Vec<String> {
        let mut v: Vec<String> = r.files.iter().map(|(e, _)| e.rel_path.clone()).collect();
        v.sort();
        v
    }

    const LIB: &[&str] = &[
        "Radiohead/OK Computer/01 Airbag.flac",
        "Radiohead/OK Computer/12 The Tourist.flac",
        "Radiohead/Kid A/01 Everything.flac",
        "Portishead/Dummy/11 Glory Box.flac",
        "Bjork/Post/03 Hyperballad.flac",
    ];

    #[test]
    fn default_is_whole_library_and_not_saved() {
        let sel = Selection::default();
        assert!(sel.is_default());
        assert_eq!(resolve(&sel, &lib(LIB), &[]).files.len(), LIB.len());
        assert_eq!(serde_json::to_string(&sel).unwrap(), r#"{"mode":"all"}"#);
    }

    #[test]
    fn chosen_takes_only_what_is_named() {
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Album { album: "Portishead/Dummy".into() }],
            exclude: vec![],
        };
        assert_eq!(names(&resolve(&sel, &lib(LIB), &[])), vec!["Portishead/Dummy/11 Glory Box.flac"]);
    }

    #[test]
    fn more_specific_rule_wins_and_exclude_wins_ties() {
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist { artist: "radiohead".into() },
                Rule::Track { track: "Radiohead/Kid A/01 Everything.flac".into(), key: String::new() },
            ],
            exclude: vec![
                Rule::Album { album: "Radiohead/Kid A".into() },
                Rule::Track { track: "Radiohead/OK Computer/12 The Tourist.flac".into(), key: String::new() },
            ],
        };
        // album exclude beats the artist include, but the track include beats the album exclude
        assert_eq!(
            names(&resolve(&sel, &lib(LIB), &[])),
            vec!["Radiohead/Kid A/01 Everything.flac", "Radiohead/OK Computer/01 Airbag.flac"]
        );
        let tie = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Album { album: "Portishead/Dummy".into() }],
            exclude: vec![Rule::Album { album: "Portishead/Dummy".into() }],
        };
        assert!(resolve(&tie, &lib(LIB), &[]).files.is_empty());
    }

    #[test]
    fn whole_library_minus_excludes() {
        let sel = Selection {
            mode: Mode::All,
            include: vec![Rule::Album { album: "Radiohead/Kid A".into() }],
            exclude: vec![Rule::Artist { artist: "Radiohead".into() }],
        };
        assert_eq!(
            names(&resolve(&sel, &lib(LIB), &[])),
            vec!["Bjork/Post/03 Hyperballad.flac", "Portishead/Dummy/11 Glory Box.flac", "Radiohead/Kid A/01 Everything.flac"]
        );
    }

    #[test]
    fn playlist_brings_tracks_past_an_exclude() {
        let pl = LibraryPlaylist { name: "Road Trip.m3u8".into(), tracks: vec!["Bjork/Post/03 Hyperballad.flac".into(), "Not/In/Library.flac".into()] };
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Playlist { playlist: "library".into(), name: "road trip".into(), id: String::new() }],
            exclude: vec![Rule::Artist { artist: "Bjork".into() }],
        };
        let r = resolve(&sel, &lib(LIB), &[pl]);
        assert_eq!(names(&r), vec!["Bjork/Post/03 Hyperballad.flac"]);
        assert!(sel.wants_library_playlist("Road Trip.m3u8"));
        assert!(!sel.wants_library_playlist("Gym.m3u8"));
    }

    #[test]
    fn moved_track_is_found_by_key_and_missing_rules_are_reported() {
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Track { track: "Old/Place/Hyperballad.flac".into(), key: "k4".into() },
                Rule::Album { album: "Gone/Album".into() },
                Rule::Playlist { playlist: "navidrome".into(), name: "Late".into(), id: "x".into() },
            ],
            exclude: vec![],
        };
        let r = resolve(&sel, &lib(LIB), &[]);
        assert_eq!(names(&r), vec!["Bjork/Post/03 Hyperballad.flac"]);
        assert_eq!(r.unresolved, vec![Rule::Album { album: "Gone/Album".into() }]);
        assert_eq!(r.deferred.len(), 1);
    }

    #[test]
    fn budget_order_puts_specific_choices_first() {
        let sel = Selection {
            mode: Mode::All,
            include: vec![Rule::Track { track: "Portishead/Dummy/11 Glory Box.flac".into(), key: String::new() }],
            exclude: vec![],
        };
        let r = resolve(&sel, &lib(LIB), &[]);
        assert_eq!(r.files[0].0.rel_path, "Portishead/Dummy/11 Glory Box.flac");
        assert_eq!(r.files[1].1, Reason::Library);
    }

    #[test]
    fn rules_round_trip_through_json() {
        let json = r#"{"mode":"chosen","include":[{"artist":"Radiohead"},{"album":"A/B"},{"track":"A/B/c.flac","key":"flac-1"},{"playlist":"library","name":"Road Trip"}],"exclude":[{"track":"A/B/d.flac"}]}"#;
        let sel: Selection = serde_json::from_str(json).unwrap();
        assert_eq!(sel.mode, Mode::Chosen);
        assert_eq!(sel.include[0], Rule::Artist { artist: "Radiohead".into() });
        assert_eq!(sel.include[3], Rule::Playlist { playlist: "library".into(), name: "Road Trip".into(), id: String::new() });
        assert_eq!(serde_json::to_string(&sel).unwrap(), json);
        assert_eq!(sel.summary(), "chosen: 1 artist, 1 album, 1 track, 1 playlist; left out: 1 track");
    }
}
