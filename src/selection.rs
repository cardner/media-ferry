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
//! * playlist = a playlist by source and name (and the source's id, so a
//!   renamed Navidrome playlist is found again). Library playlists are read
//!   from the playlist folder; AudioMuse and Navidrome playlists from the copy
//!   cached at their last pull (`playlists::RemoteCache`).
//!
//! The most specific rule wins: track › playlist › album › artist › mode. On a
//! tie, exclude wins. A chosen playlist brings its tracks even from an
//! excluded artist or album, so no playlist points at a missing file. Excluding
//! a playlist only keeps the playlist itself off the player.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::storage;
use crate::sync::plan::FileEntry;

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
    /// Always put the liked songs on (the likes sync's list, as a playlist
    /// rule: it outranks artist and album excludes, not a track exclude).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub likes: bool,
}

/// The playlist the liked songs are offered as ([`Selection::likes`]).
pub const LIKES: &str = "likes";

impl Selection {
    /// The whole library with nothing left out: today's behaviour, and not
    /// written to `sync.json`.
    pub fn is_default(&self) -> bool {
        self.mode == Mode::All && self.include.is_empty() && self.exclude.is_empty() && !self.likes
    }

    /// The rules as resolved: `likes` becomes an include of the liked songs.
    fn effective(&self) -> std::borrow::Cow<'_, Selection> {
        if !self.likes {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut sel = self.clone();
        sel.include.push(Rule::Playlist {
            playlist: LIKES.into(),
            name: "Liked Songs".into(),
            id: String::new(),
        });
        std::borrow::Cow::Owned(sel)
    }

    /// Whether a song in one of these folders that the library's index does
    /// not have may still be one chosen: unless the rules leave no way for it,
    /// it is not taken off a player for being unknown.
    pub fn may_choose_in(&self, folders: &storage::CaseTwins) -> bool {
        let sel = self.effective();
        let names = |r: &Rule| match r {
            Rule::Artist { artist } => folders.holds(&storage::fold_rel(artist)),
            Rule::Album { album } => folders.holds(&storage::fold_rel(album)),
            Rule::Track { track, .. } => folders.holds(&storage::fold_rel(track)),
            // what a playlist names there is not known
            Rule::Playlist { .. } => true,
        };
        let artist_out = sel
            .exclude
            .iter()
            .any(|r| matches!(r, Rule::Artist { .. }) && names(r));
        (sel.mode == Mode::All && !artist_out) || sel.include.iter().any(names)
    }

    /// Whether a library playlist (by file name) goes on the player.
    pub fn wants_library_playlist(&self, file_name: &str) -> bool {
        self.wants_playlist("library", file_name, "")
    }

    /// Whether a playlist from `origin` (`library`, `audiomuse`, `navidrome`)
    /// goes on the player: only when an include names it (and no exclude
    /// does), in either mode. Playlists are never synced unasked.
    pub fn wants_playlist(&self, origin: &str, name: &str, id: &str) -> bool {
        self.includes_playlist(origin, name, id)
    }

    /// Is a playlist from the library's own folder chosen?
    pub fn needs_library_playlists(&self) -> bool {
        self.include.iter().any(
            |r| matches!(r, Rule::Playlist { playlist, .. } if origin_key(playlist) == "library"),
        )
    }

    /// Is the playlist named by an include rule?
    pub fn includes_playlist(&self, origin: &str, name: &str, id: &str) -> bool {
        !self.names_playlist(&self.exclude, origin, name, id)
            && self.names_playlist(&self.include, origin, name, id)
    }

    fn names_playlist(&self, rules: &[Rule], origin: &str, name: &str, id: &str) -> bool {
        let origin = origin_key(origin);
        let key = playlist_key(name);
        rules.iter().any(|r| match r {
            Rule::Playlist {
                playlist,
                name: n,
                id: rid,
            } => {
                origin_key(playlist) == origin
                    && (playlist_key(n) == key || (!id.is_empty() && rid == id))
            }
            _ => false,
        })
    }

    /// Tidy before saving: drop repeated rules, and an include that the same
    /// exclude cancels (exclude wins the tie, so the include does nothing).
    pub fn normalize(&mut self) {
        fn dedup(rules: &mut Vec<Rule>) {
            let mut seen = HashSet::new();
            rules.retain(|r| seen.insert(r.clone()));
        }
        dedup(&mut self.include);
        dedup(&mut self.exclude);
        let excluded: HashSet<Rule> = self.exclude.iter().cloned().collect();
        let probe = Selection {
            exclude: self.exclude.clone(),
            ..Selection::default()
        };
        self.include.retain(|r| {
            !excluded.contains(r)
                && !matches!(r, Rule::Playlist { playlist, name, id } if probe.names_playlist(&probe.exclude, playlist, name, id))
        });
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
            let parts: Vec<String> = [
                ("artist", c[0]),
                ("album", c[1]),
                ("track", c[2]),
                ("playlist", c[3]),
            ]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(what, n)| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
            .collect();
            parts.join(", ")
        };
        let likes = if self.likes { " + liked songs" } else { "" };
        let base = match self.mode {
            Mode::Chosen if self.include.is_empty() && self.exclude.is_empty() => {
                "chosen: nothing yet".to_string()
            }
            Mode::Chosen if self.exclude.is_empty() => format!("chosen: {}", count(&self.include)),
            Mode::Chosen => format!(
                "chosen: {}; left out: {}",
                count(&self.include),
                count(&self.exclude)
            ),
            Mode::All if self.include.is_empty() => {
                format!("whole library, left out: {}", count(&self.exclude))
            }
            Mode::All if self.include.is_empty() && self.exclude.is_empty() => {
                "whole library".to_string()
            }
            Mode::All => format!(
                "whole library, left out: {}; kept: {}",
                count(&self.exclude),
                count(&self.include)
            ),
        };
        format!("{base}{likes}")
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

/// A playlist source's name as rules store it; empty means the library.
fn origin_key(origin: &str) -> String {
    let o = origin.trim().to_ascii_lowercase();
    if o.is_empty() {
        "library".into()
    } else {
        o
    }
}

/// A playlist offered to the resolver: its source (empty: the library), its
/// name (a library playlist's file name), its id at the source, and the
/// library files it lists.
#[derive(Clone, Debug, Default)]
pub struct LibraryPlaylist {
    pub origin: String,
    pub name: String,
    pub id: String,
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
    /// Playlist rules for a source with nothing cached yet (never pulled).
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
    by_playlist_id: HashMap<String, Vec<usize>>,
    /// Every playlist offered: (origin, name, id, its library files).
    lists: Vec<(String, String, String, Vec<usize>)>,
    /// Sources whose playlists were offered.
    origins: HashSet<String>,
}

impl Resolver {
    /// `library` is every library file the player may hold (the library-wide
    /// exclusions already applied); `playlists` are the library playlists.
    pub fn new(library: Vec<FileEntry>, playlists: &[LibraryPlaylist]) -> Self {
        let _span = crate::trace::span("selection.resolver_new");
        let folded: Vec<String> = library
            .iter()
            .map(|e| storage::fold_rel(&e.rel_path))
            .collect();
        let mut by_artist: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_album: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in folded.iter().enumerate() {
            by_artist
                .entry(f.split('/').next().unwrap_or("").to_string())
                .or_default()
                .push(i);
            by_album
                .entry(
                    f.rsplit_once('/')
                        .map(|(d, _)| d.to_string())
                        .unwrap_or_default(),
                )
                .or_default()
                .push(i);
        }
        let by_rel: HashMap<String, usize> = folded
            .iter()
            .enumerate()
            .map(|(i, f)| (f.clone(), i))
            .collect();
        let by_key = library
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.content_key.is_empty())
            .map(|(i, e)| (e.content_key.clone(), i))
            .collect();
        let mut by_playlist: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_playlist_id: HashMap<String, Vec<usize>> = HashMap::new();
        let mut origins: HashSet<String> = HashSet::new();
        let mut lists = Vec::new();
        origins.insert("library".into());
        for p in playlists {
            let origin = origin_key(&p.origin);
            let hits: Vec<usize> = p
                .tracks
                .iter()
                .filter_map(|t| by_rel.get(&storage::fold_rel(t)).copied())
                .collect();
            lists.push((origin.clone(), p.name.clone(), p.id.clone(), hits.clone()));
            if !p.id.is_empty() {
                by_playlist_id
                    .entry(format!("{origin}\u{0}{}", p.id))
                    .or_default()
                    .extend(hits.iter().copied());
            }
            by_playlist
                .entry(format!("{origin}\u{0}{}", playlist_key(&p.name)))
                .or_default()
                .extend(hits);
            origins.insert(origin);
        }
        Resolver {
            library,
            folded,
            by_rel,
            by_key,
            by_artist,
            by_album,
            by_playlist,
            by_playlist_id,
            lists,
            origins,
        }
    }

    /// The files a playlist include adds: those of the playlists it names
    /// (by name, else by id, as [`Self::matches`]) that no exclude names, the
    /// same test that keeps an excluded playlist's file off the player. None:
    /// nothing cached from that source; Some(None): every playlist it names
    /// is excluded.
    fn included_playlist_hits(&self, sel: &Selection, rule: &Rule) -> Option<Option<Vec<usize>>> {
        let Rule::Playlist { playlist, name, id } = rule else {
            return Some(self.matches(rule));
        };
        let origin = origin_key(playlist);
        if !self.origins.contains(&origin) {
            return None;
        }
        let key = playlist_key(name);
        let of_origin = || self.lists.iter().filter(|l| l.0 == origin);
        let mut named: Vec<_> = of_origin().filter(|l| playlist_key(&l.1) == key).collect();
        if named.is_empty() && !id.is_empty() {
            named = of_origin().filter(|l| &l.2 == id).collect();
        }
        if named.is_empty() {
            return Some(Some(Vec::new()));
        }
        let kept: Vec<_> = named
            .into_iter()
            .filter(|l| !sel.names_playlist(&sel.exclude, &l.0, &l.1, &l.2))
            .collect();
        if kept.is_empty() {
            return Some(None);
        }
        Some(Some(
            kept.into_iter().flat_map(|l| l.3.iter().copied()).collect(),
        ))
    }

    /// The files a rule names; None for playlists resolved elsewhere.
    fn matches(&self, rule: &Rule) -> Option<Vec<usize>> {
        Some(match rule {
            Rule::Artist { artist } => self
                .by_artist
                .get(&storage::fold_rel(artist))
                .cloned()
                .unwrap_or_default(),
            Rule::Album { album } => self
                .by_album
                .get(&storage::fold_rel(album))
                .cloned()
                .unwrap_or_default(),
            Rule::Track { track, key } => self
                .by_rel
                .get(&storage::fold_rel(track))
                .or_else(|| (!key.is_empty()).then(|| self.by_key.get(key)).flatten())
                .copied()
                .into_iter()
                .collect(),
            Rule::Playlist { playlist, name, id } => {
                let origin = origin_key(playlist);
                if !self.origins.contains(&origin) {
                    return None;
                }
                self.by_playlist
                    .get(&format!("{origin}\u{0}{}", playlist_key(name)))
                    .or_else(|| {
                        (!id.is_empty())
                            .then(|| self.by_playlist_id.get(&format!("{origin}\u{0}{id}")))
                            .flatten()
                    })
                    .cloned()
                    .unwrap_or_default()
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
            // an excluded playlist adds no tracks, however the include names it
            let hits = match self.included_playlist_hits(sel, rule) {
                None => {
                    report.deferred.push(rule.clone());
                    continue;
                }
                Some(None) => continue,
                Some(Some(hits)) => hits,
            };
            if hits.is_empty() {
                report.unresolved.push(rule.clone());
            }
            let level = rule.level();
            for &i in &hits {
                if inc[i].is_none_or(|(l, _)| level > l) {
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
                let keep = if level == LEVEL_DEFAULT && exc[i] == LEVEL_DEFAULT {
                    sel.mode == Mode::All
                } else {
                    level > exc[i]
                };
                keep.then_some(rule)
            })
            .collect()
    }

    /// Per file: whether it goes on the player. Cheap enough for every key.
    pub fn chosen(&self, sel: &Selection) -> Vec<bool> {
        self.decide(&sel.effective(), None)
            .into_iter()
            .map(|d| d.is_some())
            .collect()
    }

    pub fn resolve(&self, sel: &Selection) -> Resolved {
        let sel = &*sel.effective();
        let mut out = Resolved::default();
        let decided = self.decide(sel, Some(&mut out));
        let mut picked: Vec<(u8, usize, Reason)> = decided
            .into_iter()
            .enumerate()
            .filter_map(|(i, d)| {
                d.map(|rule| match rule {
                    Some(ri) => (
                        sel.include[ri].level(),
                        i,
                        Reason::Rule(sel.include[ri].clone()),
                    ),
                    None => (LEVEL_DEFAULT, i, Reason::Library),
                })
            })
            .collect();
        // budget order: the most specific choices first, then by path
        picked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| self.folded[a.1].cmp(&self.folded[b.1]))
        });
        out.files = picked
            .into_iter()
            .map(|(_, i, reason)| (self.library[i].clone(), reason))
            .collect();
        out
    }
}

/// Which files the selection puts on the player. `library` is every library
/// file the player may hold (the library-wide exclusions already applied);
/// `playlists` are the library playlists.
pub fn resolve(sel: &Selection, library: &[FileEntry], playlists: &[LibraryPlaylist]) -> Resolved {
    let _span = crate::trace::span("selection.resolve");
    Resolver::new(library.to_vec(), playlists).resolve(sel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(paths: &[&str]) -> Vec<FileEntry> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| FileEntry {
                folder: 0,
                rel_path: p.to_string(),
                size: 10,
                mtime: 0.0,
                content_key: format!("k{i}"),
            })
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
    fn an_unknown_song_in_a_case_twin_may_be_chosen_unless_the_rules_rule_it_out() {
        let twins = storage::CaseTwins {
            names: vec!["CAKE".into(), "Cake".into()],
        };
        let artist = |name: &str| Rule::Artist {
            artist: name.into(),
        };
        let sel = |mode, include: Vec<Rule>, exclude: Vec<Rule>| Selection {
            mode,
            include,
            exclude,
            likes: false,
        };
        let may = |s: Selection| s.may_choose_in(&twins);
        assert!(may(Selection::default()));
        assert!(may(sel(Mode::All, vec![], vec![artist("Other")])));
        assert!(!may(sel(Mode::All, vec![], vec![artist("cake")])));
        assert!(may(sel(Mode::Chosen, vec![artist("Cake")], vec![])));
        assert!(!may(sel(Mode::Chosen, vec![artist("Other")], vec![])));
        let album = Rule::Album {
            album: "CAKE/Comfort Eagle".into(),
        };
        assert!(may(sel(Mode::Chosen, vec![album], vec![artist("Cake")])));
        assert!(may(Selection {
            likes: true,
            ..sel(Mode::Chosen, vec![], vec![])
        }));
    }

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
            include: vec![Rule::Album {
                album: "Portishead/Dummy".into(),
            }],
            exclude: vec![],
            likes: false,
        };
        assert_eq!(
            names(&resolve(&sel, &lib(LIB), &[])),
            vec!["Portishead/Dummy/11 Glory Box.flac"]
        );
    }

    #[test]
    fn more_specific_rule_wins_and_exclude_wins_ties() {
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist {
                    artist: "radiohead".into(),
                },
                Rule::Track {
                    track: "Radiohead/Kid A/01 Everything.flac".into(),
                    key: String::new(),
                },
            ],
            exclude: vec![
                Rule::Album {
                    album: "Radiohead/Kid A".into(),
                },
                Rule::Track {
                    track: "Radiohead/OK Computer/12 The Tourist.flac".into(),
                    key: String::new(),
                },
            ],
            likes: false,
        };
        // album exclude beats the artist include, but the track include beats the album exclude
        assert_eq!(
            names(&resolve(&sel, &lib(LIB), &[])),
            vec![
                "Radiohead/Kid A/01 Everything.flac",
                "Radiohead/OK Computer/01 Airbag.flac"
            ]
        );
        let tie = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Album {
                album: "Portishead/Dummy".into(),
            }],
            exclude: vec![Rule::Album {
                album: "Portishead/Dummy".into(),
            }],
            likes: false,
        };
        assert!(resolve(&tie, &lib(LIB), &[]).files.is_empty());
    }

    #[test]
    fn whole_library_minus_excludes() {
        let sel = Selection {
            mode: Mode::All,
            include: vec![Rule::Album {
                album: "Radiohead/Kid A".into(),
            }],
            exclude: vec![Rule::Artist {
                artist: "Radiohead".into(),
            }],
            likes: false,
        };
        assert_eq!(
            names(&resolve(&sel, &lib(LIB), &[])),
            vec![
                "Bjork/Post/03 Hyperballad.flac",
                "Portishead/Dummy/11 Glory Box.flac",
                "Radiohead/Kid A/01 Everything.flac"
            ]
        );
    }

    #[test]
    fn playlist_brings_tracks_past_an_exclude() {
        let pl = LibraryPlaylist {
            name: "Road Trip.m3u8".into(),
            tracks: vec![
                "Bjork/Post/03 Hyperballad.flac".into(),
                "Not/In/Library.flac".into(),
            ],
            ..LibraryPlaylist::default()
        };
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Playlist {
                playlist: "library".into(),
                name: "road trip".into(),
                id: String::new(),
            }],
            exclude: vec![Rule::Artist {
                artist: "Bjork".into(),
            }],
            likes: false,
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
                Rule::Track {
                    track: "Old/Place/Hyperballad.flac".into(),
                    key: "k4".into(),
                },
                Rule::Album {
                    album: "Gone/Album".into(),
                },
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Late".into(),
                    id: "x".into(),
                },
            ],
            exclude: vec![],
            likes: false,
        };
        let r = resolve(&sel, &lib(LIB), &[]);
        assert_eq!(names(&r), vec!["Bjork/Post/03 Hyperballad.flac"]);
        assert_eq!(
            r.unresolved,
            vec![Rule::Album {
                album: "Gone/Album".into()
            }]
        );
        assert_eq!(r.deferred.len(), 1);
    }

    #[test]
    fn remote_playlists_resolve_from_the_cache_and_follow_a_rename() {
        let navi = LibraryPlaylist {
            origin: "navidrome".into(),
            name: "Late Night (new name)".into(),
            id: "nd-7".into(),
            tracks: vec!["Portishead/Dummy/11 Glory Box.flac".into()],
        };
        let same_name_in_library = LibraryPlaylist {
            name: "Late.m3u8".into(),
            tracks: vec!["Bjork/Post/03 Hyperballad.flac".into()],
            ..LibraryPlaylist::default()
        };
        let rule = Rule::Playlist {
            playlist: "navidrome".into(),
            name: "Late".into(),
            id: "nd-7".into(),
        };
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![rule],
            exclude: vec![],
            likes: false,
        };
        let r = resolve(&sel, &lib(LIB), &[navi, same_name_in_library]);
        assert_eq!(
            names(&r),
            vec!["Portishead/Dummy/11 Glory Box.flac"],
            "by id, and not the library's Late"
        );
        assert!(r.deferred.is_empty());
        // a source with nothing cached is deferred, not unresolved
        assert_eq!(resolve(&sel, &lib(LIB), &[]).deferred.len(), 1);
        // wants: only an include names it, even in whole-library mode
        assert!(sel.wants_playlist("navidrome", "Late", ""));
        assert!(sel.wants_playlist("Navidrome", "renamed", "nd-7"));
        assert!(!sel.wants_playlist("audiomuse", "Late", ""));
        let all = Selection::default();
        assert!(!all.wants_playlist("navidrome", "Gym", ""));
        assert!(!all.wants_library_playlist("Gym.m3u8"));
        assert!(!all.includes_playlist("navidrome", "Gym", ""));
    }

    #[test]
    fn an_excluded_playlist_adds_no_tracks_however_the_include_names_it() {
        let navi = LibraryPlaylist {
            origin: "navidrome".into(),
            name: "Late".into(),
            id: "nd-7".into(),
            tracks: vec!["Portishead/Dummy/11 Glory Box.flac".into()],
        };
        let artist = Rule::Artist {
            artist: "Bjork".into(),
        };
        // the include names it by id with another name, the exclude by name in
        // another case: not equal rules, but the same playlist
        let include = Rule::Playlist {
            playlist: "navidrome".into(),
            name: "Late Night".into(),
            id: "nd-7".into(),
        };
        let exclude = Rule::Playlist {
            playlist: "Navidrome".into(),
            name: "late".into(),
            id: String::new(),
        };
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![artist.clone(), include],
            exclude: vec![exclude],
            likes: false,
        };
        assert!(
            !sel.includes_playlist("navidrome", "Late", "nd-7"),
            "its file stays off"
        );
        let r = resolve(&sel, &lib(LIB), &[navi]);
        assert_eq!(
            names(&r),
            vec!["Bjork/Post/03 Hyperballad.flac"],
            "and so do its tracks"
        );
        // saving drops an include an exclude cancels by name in another case
        let mut sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                artist.clone(),
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Late".into(),
                    id: "nd-7".into(),
                },
            ],
            exclude: vec![Rule::Playlist {
                playlist: "Navidrome".into(),
                name: "late".into(),
                id: String::new(),
            }],
            likes: false,
        };
        sel.normalize();
        assert_eq!(
            sel.include,
            vec![artist],
            "the cancelled include is dropped on save"
        );
    }

    #[test]
    fn normalize_drops_repeats_and_cancelled_includes() {
        let a = Rule::Artist { artist: "A".into() };
        let b = Rule::Album {
            album: "B/C".into(),
        };
        let mut sel = Selection {
            mode: Mode::Chosen,
            include: vec![a.clone(), a.clone(), b.clone()],
            exclude: vec![b.clone(), b.clone()],
            likes: false,
        };
        let before = resolve(&sel, &lib(LIB), &[]).files.len();
        sel.normalize();
        assert_eq!(sel.include, vec![a]);
        assert_eq!(sel.exclude, vec![b]);
        assert_eq!(
            resolve(&sel, &lib(LIB), &[]).files.len(),
            before,
            "same music"
        );
    }

    #[test]
    fn liked_songs_come_along_when_asked() {
        let liked = LibraryPlaylist {
            origin: LIKES.into(),
            name: "Liked Songs".into(),
            tracks: vec!["Bjork/Post/03 Hyperballad.flac".into()],
            ..LibraryPlaylist::default()
        };
        let mut sel = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Artist {
                artist: "Portishead".into(),
            }],
            exclude: vec![Rule::Artist {
                artist: "Bjork".into(),
            }],
            likes: false,
        };
        assert_eq!(
            resolve(&sel, &lib(LIB), std::slice::from_ref(&liked))
                .files
                .len(),
            1
        );
        sel.likes = true;
        let r = resolve(&sel, &lib(LIB), &[liked]);
        assert_eq!(
            names(&r),
            vec![
                "Bjork/Post/03 Hyperballad.flac",
                "Portishead/Dummy/11 Glory Box.flac"
            ],
            "past the artist exclude"
        );
        assert_eq!(r.files[0].1.describe(), "likes playlist “Liked Songs”");
        assert!(!sel.is_default());
        assert_eq!(
            sel.summary(),
            "chosen: 1 artist; left out: 1 artist + liked songs"
        );
        assert!(
            sel.include.len() == 1,
            "the rule is not saved, only the switch"
        );
        let json = serde_json::to_string(&Selection {
            likes: true,
            ..Selection::default()
        })
        .unwrap();
        assert_eq!(json, r#"{"mode":"all","likes":true}"#);
    }

    #[test]
    fn budget_order_puts_specific_choices_first() {
        let sel = Selection {
            mode: Mode::All,
            include: vec![Rule::Track {
                track: "Portishead/Dummy/11 Glory Box.flac".into(),
                key: String::new(),
            }],
            exclude: vec![],
            likes: false,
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
        assert_eq!(
            sel.include[0],
            Rule::Artist {
                artist: "Radiohead".into()
            }
        );
        assert_eq!(
            sel.include[3],
            Rule::Playlist {
                playlist: "library".into(),
                name: "Road Trip".into(),
                id: String::new()
            }
        );
        assert_eq!(serde_json::to_string(&sel).unwrap(), json);
        assert_eq!(
            sel.summary(),
            "chosen: 1 artist, 1 album, 1 track, 1 playlist; left out: 1 track"
        );
    }
}
