//! Choose music for the active player: the keyboard-first picker behind
//! dashboard key `4` and Settings ▸ Music on this player.
//!
//! The picker edits a copy of the player's [`Selection`] (rules, not files)
//! and shows what those rules resolve to as tri-state boxes: `[x]` all chosen,
//! `[~]` some, `[ ]` none (`[-]` in whole-library mode, where unchosen means
//! left out). Every change re-resolves the selection in memory, so the boxes
//! and the budget line are always what the next sync would copy.
//!
//! Keys: ↑↓/jk move, PgUp/PgDn/Home/End, space choose, x exclude, ⏎/→/l open
//! the next level (artist › albums › tracks, playlist › its tracks), ←/⌫/h up,
//! tab/⇧tab or 1–4 views, / filter, m mode, v rules, s save, ? help, esc leave.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::catalog::{self, Catalog, FileRow};
use crate::playlists::{Hidden, Origin, RemoteCache};
use crate::selection::{self, LibraryPlaylist, Mode, Rule, Selection};
use crate::storage;
use crate::sync::{self, AppConfig, FileEntry, ScanReport};
use crate::theme;
use crate::walkman::human_size;

// The shared palette (`theme.rs`).
const AMBER: Color = theme::AMBER;
const AMBER_SOFT: Color = theme::AMBER_SOFT;
const DIM: Color = theme::GROUP;
const MUTED: Color = theme::FAINT;
const RED: Color = theme::RED;
const GREEN: Color = theme::GREEN;
const CURSOR_BG: Color = theme::CURSOR;
const MARK_BG: Color = Color::Rgb(30, 40, 58);
const MARK_FG: Color = Color::Rgb(121, 192, 255);

// ---------------------------------------------------------------- library tree

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub entry: FileEntry,
    pub name: String,
    pub album: usize,
    pub on_device: bool,
    pub tags: TagSet,
}

/// Tag values under a row, for the `/` filter (`genre:`, `year:`, `artist:`)
/// and the Albums view. Lower-cased; empty until the library is re-indexed
/// with the tag reader that reads them (I on the dashboard).
#[derive(Clone, Debug, Default)]
pub struct TagSet {
    pub genres: Vec<String>,
    pub years: Vec<i32>,
    /// Album artist and artist tags.
    pub artists: Vec<String>,
}

impl TagSet {
    fn add(&mut self, other: &TagSet) {
        self.genres.extend(other.genres.iter().cloned());
        self.years.extend(other.years.iter().copied());
        self.artists.extend(other.artists.iter().cloned());
    }

    fn tidy(&mut self) {
        for v in [&mut self.genres, &mut self.artists] {
            v.sort();
            v.dedup();
        }
        self.years.sort_unstable();
        self.years.dedup();
    }

    /// "1958–1962 · Jazz, Bebop" for a row's detail column.
    fn label(&self, shown_genres: &[String]) -> String {
        let years = match (self.years.first(), self.years.last()) {
            (Some(a), Some(b)) if a == b => a.to_string(),
            (Some(a), Some(b)) => format!("{a}–{b}"),
            _ => String::new(),
        };
        let genres = shown_genres.join(", ");
        match (years.is_empty(), genres.is_empty()) {
            (true, _) => genres,
            (false, true) => years,
            (false, false) => format!("{years} · {genres}"),
        }
    }
}

/// The `/` filter: words that must all match. `genre:jazz`, `year:195`
/// (a prefix) and `artist:jamal` look at tags; a plain word at the name and
/// the tags.
#[derive(Debug, Default)]
struct Query {
    plain: Vec<String>,
    genre: Vec<String>,
    year: Vec<String>,
    artist: Vec<String>,
}

impl Query {
    fn parse(filter: &str) -> Self {
        let mut q = Query::default();
        for word in filter.to_lowercase().split_whitespace() {
            match word.split_once(':') {
                Some(("genre" | "g", v)) if !v.is_empty() => q.genre.push(v.into()),
                Some(("year" | "y", v)) if !v.is_empty() => q.year.push(v.into()),
                Some(("artist" | "a", v)) if !v.is_empty() => q.artist.push(v.into()),
                _ => q.plain.push(word.into()),
            }
        }
        q
    }

    fn is_empty(&self) -> bool {
        self.plain.is_empty()
            && self.genre.is_empty()
            && self.year.is_empty()
            && self.artist.is_empty()
    }

    /// Does a row named `name` with these tags match?
    fn hit(&self, name: &str, tags: &TagSet) -> bool {
        let name = name.to_lowercase();
        let any = |v: &[String], w: &str| v.iter().any(|x| x.contains(w));
        let year = |w: &str| tags.years.iter().any(|y| y.to_string().starts_with(w));
        self.genre.iter().all(|w| any(&tags.genres, w))
            && self.year.iter().all(|w| year(w))
            && self
                .artist
                .iter()
                .all(|w| name.contains(w.as_str()) || any(&tags.artists, w))
            && self.plain.iter().all(|w| {
                name.contains(w.as_str())
                    || any(&tags.genres, w)
                    || any(&tags.artists, w)
                    || year(w)
            })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Album {
    /// Library-relative folder, as stored in rules (`Artist/Album`).
    pub path: String,
    pub name: String,
    pub artist: usize,
    pub tracks: Vec<usize>,
    pub tags: TagSet,
    /// The genre most of its tracks have (as tagged), for the detail column.
    pub genre: String,
}

#[derive(Clone, Debug, Default)]
pub struct Artist {
    /// Top-level library folder, as stored in rules.
    pub folder: String,
    pub albums: Vec<usize>,
    pub tags: TagSet,
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub origin: Origin,
    /// Library: file name in the playlist folder. Others: the name.
    pub file: String,
    pub name: String,
    /// The source's id (Navidrome, AudioMuse).
    pub id: String,
    pub tracks: Vec<usize>,
    pub missing: Vec<String>,
    /// Why the Playlists view leaves it out, if it does.
    pub hidden: Hidden,
}

#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
    /// When each remote source was last read (cached), for the Playlists view.
    pub remote_ages: Vec<(Origin, u64)>,
    /// The liked songs found in the library (track indexes).
    pub liked: Vec<usize>,
}

impl Tree {
    /// From catalog rows (the library-wide exclusions already applied),
    /// library playlists `(file name, library rels)`, and whether a library
    /// file is on the player now.
    pub fn from_rows(
        rows: Vec<FileRow>,
        playlists: Vec<(String, Vec<String>)>,
        on_device: &dyn Fn(&str) -> bool,
    ) -> Self {
        let mut rows: Vec<FileRow> = rows
            .into_iter()
            .filter(|r| storage::display_rel(&r.rel).contains('/') && storage::is_audio(&r.rel))
            .collect();
        rows.sort_by(|a, b| {
            storage::fold_rel(&a.rel)
                .rsplit_once('/')
                .map(|x| x.0.to_string())
                .cmp(
                    &storage::fold_rel(&b.rel)
                        .rsplit_once('/')
                        .map(|x| x.0.to_string()),
                )
                .then(a.track_no.cmp(&b.track_no))
                .then_with(|| storage::fold_rel(&a.rel).cmp(&storage::fold_rel(&b.rel)))
        });
        let mut tree = Tree::default();
        let mut artist_ix: HashMap<String, usize> = HashMap::new();
        let mut album_ix: HashMap<String, usize> = HashMap::new();
        for r in rows {
            let rel = storage::display_rel(&r.rel);
            let (dir, file) = rel.rsplit_once('/').unwrap_or(("", &rel));
            let folder = rel.split('/').next().unwrap_or("").to_string();
            let a = *artist_ix
                .entry(folder.to_ascii_lowercase())
                .or_insert_with(|| {
                    tree.artists.push(Artist {
                        folder: folder.clone(),
                        ..Artist::default()
                    });
                    tree.artists.len() - 1
                });
            let al = *album_ix.entry(dir.to_ascii_lowercase()).or_insert_with(|| {
                let name = if dir == folder {
                    "(tracks without an album folder)".to_string()
                } else {
                    dir[folder.len() + 1..].to_string()
                };
                tree.albums.push(Album {
                    path: dir.to_string(),
                    name,
                    artist: a,
                    ..Album::default()
                });
                tree.artists[a].albums.push(tree.albums.len() - 1);
                tree.albums.len() - 1
            });
            let stem = Path::new(file)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = match (r.title.trim(), r.track_no) {
                ("", _) => stem,
                (t, n) if n > 0 => format!("{n:02}  {t}"),
                (t, _) => t.to_string(),
            };
            let on = on_device(&rel);
            let mut tags = TagSet::default();
            if !r.genre.trim().is_empty() {
                tags.genres.push(r.genre.trim().to_lowercase());
            }
            if r.year > 0 {
                tags.years.push(r.year);
            }
            for who in [&r.album_artist, &r.artist] {
                if !who.trim().is_empty() {
                    tags.artists.push(who.trim().to_lowercase());
                }
            }
            tags.tidy();
            tree.tracks.push(Track {
                entry: FileEntry {
                    rel_path: rel.clone(),
                    size: r.size,
                    mtime: r.mtime,
                    content_key: r.content_key,
                },
                name,
                album: al,
                on_device: on,
                tags,
            });
            tree.albums[al].tracks.push(tree.tracks.len() - 1);
        }
        // tags roll up: album from its tracks, artist from its albums
        for al in 0..tree.albums.len() {
            let mut set = TagSet::default();
            let mut counts: HashMap<String, usize> = HashMap::new();
            for &t in &tree.albums[al].tracks {
                set.add(&tree.tracks[t].tags);
                if let Some(g) = tree.tracks[t].tags.genres.first() {
                    *counts.entry(g.clone()).or_default() += 1;
                }
            }
            set.tidy();
            let top = counts
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
                .map(|(g, _)| g)
                .unwrap_or_default();
            // shown with the case the first track that has it uses
            let shown = tree.albums[al]
                .tracks
                .iter()
                .find_map(|&t| {
                    tree.tracks[t]
                        .tags
                        .genres
                        .first()
                        .filter(|g| **g == top)
                        .map(|_| t)
                })
                .map(|t| title_case(&tree.tracks[t].tags.genres[0]))
                .unwrap_or_default();
            tree.albums[al].tags = set;
            tree.albums[al].genre = shown;
        }
        for a in 0..tree.artists.len() {
            let mut set = TagSet::default();
            for &al in &tree.artists[a].albums {
                set.add(&tree.albums[al].tags);
            }
            set.tidy();
            tree.artists[a].tags = set;
        }
        tree.artists.sort_by_key(|a| a.folder.to_lowercase());
        // album lists point at artists by index: fix them after the sort
        for (i, artist) in tree.artists.iter().enumerate() {
            for &al in &artist.albums {
                tree.albums[al].artist = i;
            }
        }
        let by_rel: HashMap<String, usize> = tree
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (storage::fold_rel(&t.entry.rel_path), i))
            .collect();
        for (file, rels) in playlists {
            let mut p = Playlist {
                name: strip_ext(&file).to_string(),
                file,
                ..Playlist::default()
            };
            for rel in rels {
                match by_rel.get(&storage::fold_rel(&rel)) {
                    Some(&i) => p.tracks.push(i),
                    None => p.missing.push(rel),
                }
            }
            tree.playlists.push(p);
        }
        tree.playlists.sort_by_key(|p| p.name.to_lowercase());
        tree.tidy_playlists();
        tree
    }

    /// Of the playlists with the same name, show only the one with the most
    /// tracks in the library; hide those with fewer than half in it.
    fn tidy_playlists(&mut self) {
        let lists: Vec<_> = self
            .playlists
            .iter()
            .map(|p| (p.origin, p.name.as_str(), p.tracks.len(), p.missing.len()))
            .collect();
        let verdicts = crate::playlists::hidden(&lists);
        for (p, h) in self.playlists.iter_mut().zip(verdicts) {
            p.hidden = h;
        }
    }

    /// Folded device paths on the active player, from the last scan.
    pub fn held(config: &AppConfig, report: Option<&ScanReport>) -> HashSet<String> {
        report
            .and_then(|r| r.device_scans.get(&config.dest_drive()))
            .map(|s| s.files.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The active player's library, from the catalog; `held` is [`Tree::held`].
    pub fn load(config: &AppConfig, held: &HashSet<String>) -> Self {
        let _span = crate::trace::span("picker.tree_load");
        let src = config.source_dir();
        let excluded: Vec<String> = config
            .excluded_albums()
            .iter()
            .map(|e| storage::fold_rel(e))
            .collect();
        let rows: Vec<FileRow> = Catalog::open(None)
            .map(|cat| cat.files_for(catalog::KIND_SOURCE, Some(&src)))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                let top = storage::fold_rel(&r.rel);
                let top = top.split('/').next().unwrap_or("");
                !excluded.iter().any(|e| e == top)
            })
            .collect();
        let dir = config.playlist_dir();
        let lists = if Path::new(&dir).is_dir() {
            sync::library_playlist_files(&dir)
                .into_iter()
                .map(|f| {
                    let name = f
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (name, sync::playlist_tracks(&f, &src))
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut tree = Tree::from_rows(rows, lists, &|rel| {
            held.contains(&storage::fold_rel(&config.device_rel(rel)))
        });
        tree.add_remote(&RemoteCache::load_matched(&src));
        let state = crate::likes::State::load(&crate::paths::likes_state_path());
        if !state.liked.is_empty() {
            let index = crate::likes::LibraryIndex::from_catalog(&src);
            tree.set_liked(&index.liked_tracks(&state));
        }
        tree
    }

    /// Mark the liked songs (library rels).
    pub fn set_liked(&mut self, rels: &[String]) {
        let by_rel: HashMap<String, usize> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (storage::fold_rel(&t.entry.rel_path), i))
            .collect();
        self.liked = rels
            .iter()
            .filter_map(|r| by_rel.get(&storage::fold_rel(r)).copied())
            .collect();
        self.liked.sort_unstable();
        self.liked.dedup();
    }

    /// Replace the AudioMuse and Navidrome playlists with the cached ones.
    pub fn add_remote(&mut self, cache: &RemoteCache) {
        self.playlists.retain(|p| p.origin == Origin::Library);
        let by_rel: HashMap<String, usize> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (storage::fold_rel(&t.entry.rel_path), i))
            .collect();
        self.remote_ages.clear();
        for source in &cache.sources {
            let origin = match source.origin.as_str() {
                "navidrome" => Origin::Navidrome,
                "audiomuse" => Origin::AudioMuse,
                _ => continue,
            };
            self.remote_ages.push((origin, source.fetched_at));
            for cached in &source.playlists {
                let mut p = Playlist {
                    origin,
                    file: cached.name.clone(),
                    name: cached.name.clone(),
                    id: cached.id.clone(),
                    ..Playlist::default()
                };
                for rel in &cached.tracks {
                    match by_rel.get(&storage::fold_rel(rel)) {
                        Some(&i) => p.tracks.push(i),
                        None => p.missing.push(rel.clone()),
                    }
                }
                p.missing.extend(cached.missing.iter().cloned());
                self.playlists.push(p);
            }
        }
        self.playlists.sort_by(|a, b| {
            a.origin
                .cmp(&b.origin)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        self.tidy_playlists();
    }
}

/// "post-punk" → "Post-Punk", for showing a lower-cased genre.
fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut up = true;
    for c in s.chars() {
        if up {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        up = !c.is_alphanumeric();
    }
    out
}

fn source_label(origin: Origin) -> &'static str {
    match origin {
        Origin::Library => "Library",
        Origin::AudioMuse => "AudioMuse",
        Origin::Navidrome => "Navidrome",
    }
}

fn build_resolver(tree: &Tree) -> selection::Resolver {
    let entries: Vec<FileEntry> = tree.tracks.iter().map(|t| t.entry.clone()).collect();
    let lists: Vec<LibraryPlaylist> = tree
        .playlists
        .iter()
        .map(|p| LibraryPlaylist {
            origin: p.origin.as_str().to_string(),
            name: p.file.clone(),
            id: p.id.clone(),
            tracks: p
                .tracks
                .iter()
                .map(|&i| tree.tracks[i].entry.rel_path.clone())
                .collect(),
        })
        .chain(std::iter::once(LibraryPlaylist {
            origin: selection::LIKES.into(),
            name: "Liked Songs".into(),
            tracks: tree
                .liked
                .iter()
                .map(|&i| tree.tracks[i].entry.rel_path.clone())
                .collect(),
            ..LibraryPlaylist::default()
        }))
        .collect();
    selection::Resolver::new(entries, &lists)
}

fn strip_ext(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".m3u8", ".m3u"] {
        if lower.ends_with(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

// ---------------------------------------------------------------- picker state

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Artists,
    Albums,
    Tracks,
    Playlists,
}

const VIEWS: [View; 4] = [View::Artists, View::Albums, View::Tracks, View::Playlists];

impl View {
    fn label(self) -> &'static str {
        match self {
            View::Artists => "Artists",
            View::Albums => "Albums",
            View::Tracks => "Tracks",
            View::Playlists => "Playlists",
        }
    }
}

/// What a row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    Artist(usize),
    Album(usize),
    Track(usize),
    Playlist(usize),
    /// A playlist line not in the library: (playlist, missing index).
    Missing(usize, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlay {
    None,
    Help,
    Rules,
    Leave,
}

/// What the app should do after a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    /// Save the selection (and stay, or leave when `leave`).
    Save {
        leave: bool,
    },
    /// Leave without saving.
    Leave,
    /// Read AudioMuse and Navidrome again (`p`), then [`Picker::set_remote`].
    PullPlaylists,
}

pub struct Picker {
    pub tree: Tree,
    pub sel: Selection,
    saved: Selection,
    resolver: selection::Resolver,
    /// Per track: on the player after the next sync.
    chosen: Vec<bool>,
    /// Per playlist: written to the player.
    wanted: Vec<bool>,
    pub view: View,
    artist: Option<usize>,
    album: Option<usize>,
    playlist: Option<usize>,
    /// The Playlists view shows only this source's playlists (`o` cycles).
    pub source: Option<Origin>,
    /// The Playlists view also lists, dimmed, the playlists with fewer than
    /// half their tracks in the library (`i` toggles).
    pub show_incomplete: bool,
    pub filter: String,
    pub filtering: bool,
    pub cursor: usize,
    stack: Vec<usize>,
    pub overlay: Overlay,
    rules_cursor: usize,
    pub budget: u64,
    pub device_name: String,
    pub saved_note: bool,
    /// Rows marked with `a` or shift+↑↓: space and x act on all of them.
    pub marks: HashSet<Item>,
    /// The player is an iPod (playlists of either player sync only when chosen).
    pub ipod: bool,
    offset: Cell<usize>,
    page: Cell<usize>,
}

impl Picker {
    pub fn new(tree: Tree, sel: Selection, budget: u64, device_name: String) -> Self {
        let resolver = build_resolver(&tree);
        let mut p = Picker {
            resolver,
            tree,
            saved: sel.clone(),
            sel,
            chosen: Vec::new(),
            wanted: Vec::new(),
            view: View::Artists,
            artist: None,
            album: None,
            playlist: None,
            source: None,
            show_incomplete: false,
            filter: String::new(),
            filtering: false,
            cursor: 0,
            stack: Vec::new(),
            overlay: Overlay::None,
            rules_cursor: 0,
            budget,
            device_name,
            saved_note: false,
            marks: HashSet::new(),
            ipod: true,
            offset: Cell::new(0),
            page: Cell::new(20),
        };
        p.resolve();
        p
    }

    /// Everything the picker needs from the app, taken on the UI thread so
    /// the slow part ([`Picker::load`]) can run on a worker.
    pub fn inputs(config: &AppConfig, report: Option<&ScanReport>) -> (HashSet<String>, u64) {
        let held_bytes = report
            .and_then(|r| r.device_scans.get(&config.dest_drive()))
            .map(|s| s.total_size())
            .unwrap_or(0);
        (
            Tree::held(config, report),
            crate::podcast::sync::music_budget(config, config.dest_budget_bytes(held_bytes)),
        )
    }

    pub fn load(config: &AppConfig, held: &HashSet<String>, budget: u64) -> Self {
        // the title names the model and firmware, as the status names the player
        let kind = config
            .settings
            .active_profile()
            .map(|p| p.device_kind.clone())
            .unwrap_or_default();
        let mut p = Picker::new(
            Tree::load(config, held),
            config.selection(),
            budget,
            crate::sprites::kind_label(
                &kind,
                &config
                    .settings
                    .active_profile()
                    .map(|p| p.model.clone())
                    .unwrap_or_default(),
            ),
        );
        p.ipod = config.is_ipod();
        p.resolve();
        p
    }

    /// New AudioMuse and Navidrome playlists from the cache, keeping the
    /// choices made so far.
    pub fn set_remote(&mut self, cache: &RemoteCache) {
        self.tree.add_remote(cache);
        self.resolver = build_resolver(&self.tree);
        self.marks.clear();
        if self.view == View::Playlists {
            self.playlist = None;
            self.stack.clear();
            self.cursor = 0;
        }
        self.resolve();
    }

    pub fn dirty(&self) -> bool {
        self.sel != self.saved
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.sel.clone();
        self.saved_note = true;
    }

    fn resolve(&mut self) {
        // the resolver's library is the tree's tracks, in order
        self.chosen = self.resolver.chosen(&self.sel);
        self.wanted = self
            .tree
            .playlists
            .iter()
            .map(|p| self.sel.wants_playlist(p.origin.as_str(), &p.name, &p.id))
            .collect();
    }

    fn edit(&mut self, f: impl FnOnce(&mut Selection)) {
        f(&mut self.sel);
        self.saved_note = false;
        self.resolve();
    }

    // ---- what a row covers

    fn tracks_of(&self, item: Item) -> Vec<usize> {
        match item {
            Item::Artist(a) => self.tree.artists[a]
                .albums
                .iter()
                .flat_map(|&al| self.tree.albums[al].tracks.clone())
                .collect(),
            Item::Album(al) => self.tree.albums[al].tracks.clone(),
            Item::Track(t) => vec![t],
            Item::Playlist(p) => self.tree.playlists[p].tracks.clone(),
            Item::Missing(..) => Vec::new(),
        }
    }

    /// (chosen, total) tracks under a row.
    fn tally(&self, item: Item) -> (usize, usize) {
        let ts = self.tracks_of(item);
        (ts.iter().filter(|&&t| self.chosen[t]).count(), ts.len())
    }

    fn rule_for(&self, item: Item) -> Option<Rule> {
        Some(match item {
            Item::Artist(a) => Rule::Artist {
                artist: self.tree.artists[a].folder.clone(),
            },
            Item::Album(al) => Rule::Album {
                album: self.tree.albums[al].path.clone(),
            },
            Item::Track(t) => {
                let e = &self.tree.tracks[t].entry;
                Rule::Track {
                    track: e.rel_path.clone(),
                    key: e.content_key.clone(),
                }
            }
            Item::Playlist(p) => {
                let pl = &self.tree.playlists[p];
                Rule::Playlist {
                    playlist: pl.origin.as_str().into(),
                    name: pl.name.clone(),
                    id: pl.id.clone(),
                }
            }
            Item::Missing(..) => return None,
        })
    }

    /// Does `rule` name `item` or something inside it?
    fn covers(&self, item: Item, rule: &Rule) -> bool {
        let under = |path: &str, scope: &str| {
            let p = storage::fold_rel(path);
            p == scope || p.starts_with(&format!("{scope}/"))
        };
        match (item, rule) {
            (Item::Artist(a), Rule::Artist { artist }) => {
                storage::fold_rel(artist) == storage::fold_rel(&self.tree.artists[a].folder)
            }
            (Item::Artist(a), Rule::Album { album }) => {
                under(album, &storage::fold_rel(&self.tree.artists[a].folder))
            }
            (Item::Artist(a), Rule::Track { track, .. }) => {
                under(track, &storage::fold_rel(&self.tree.artists[a].folder))
            }
            (Item::Album(al), Rule::Album { album }) => {
                storage::fold_rel(album) == storage::fold_rel(&self.tree.albums[al].path)
            }
            (Item::Album(al), Rule::Track { track, .. }) => {
                storage::fold_rel(track)
                    .rsplit_once('/')
                    .map(|x| x.0.to_string())
                    == Some(storage::fold_rel(&self.tree.albums[al].path))
            }
            (Item::Track(t), Rule::Track { track, key }) => {
                let e = &self.tree.tracks[t].entry;
                storage::fold_rel(track) == storage::fold_rel(&e.rel_path)
                    || (!key.is_empty() && *key == e.content_key)
            }
            (Item::Playlist(p), Rule::Playlist { playlist, name, id }) => {
                let pl = &self.tree.playlists[p];
                let origin = if playlist.is_empty() {
                    "library"
                } else {
                    playlist.as_str()
                };
                origin.eq_ignore_ascii_case(pl.origin.as_str())
                    && (strip_ext(name).to_lowercase() == pl.name.to_lowercase()
                        || (!id.is_empty() && *id == pl.id))
            }
            _ => false,
        }
    }

    /// Is everything under the row on the player (a playlist: written)?
    fn fully_chosen(&self, item: Item) -> bool {
        match item {
            Item::Playlist(p) => self.wanted[p],
            Item::Missing(..) => false,
            _ => {
                let (n, total) = self.tally(item);
                total > 0 && n == total
            }
        }
    }

    /// Space: choose the row, or unchoose it when it is all chosen.
    pub fn toggle(&mut self, item: Item) {
        let on = !self.fully_chosen(item);
        self.set_chosen(item, on);
    }

    /// x: leave the row out, overriding a broader choice.
    pub fn exclude(&mut self, item: Item) {
        self.set_chosen(item, false);
    }

    /// Choose the row (`on`) or leave it out, with as few rules as it takes:
    /// rules at or under the row are dropped first, and a new rule is added
    /// only when the broader ones do not already give the wanted result.
    pub fn set_chosen(&mut self, item: Item, on: bool) {
        let Some(rule) = self.rule_for(item) else {
            return;
        };
        if let Item::Playlist(p) = item {
            if self.wanted[p] == on {
                return;
            }
            let inc: Vec<bool> = self
                .sel
                .include
                .iter()
                .map(|r| self.covers(item, r))
                .collect();
            let exc: Vec<bool> = self
                .sel
                .exclude
                .iter()
                .map(|r| self.covers(item, r))
                .collect();
            self.edit(|s| {
                let mut i = 0;
                s.include.retain(|_| {
                    i += 1;
                    !inc[i - 1]
                });
                let mut i = 0;
                s.exclude.retain(|_| {
                    i += 1;
                    !exc[i - 1]
                });
            });
            if self.wanted[p] != on {
                self.edit(|s| {
                    if on {
                        s.include.push(rule)
                    } else {
                        s.exclude.push(rule)
                    }
                });
            }
            return;
        }
        let inc: Vec<bool> = self
            .sel
            .include
            .iter()
            .map(|r| self.covers(item, r))
            .collect();
        let exc: Vec<bool> = self
            .sel
            .exclude
            .iter()
            .map(|r| self.covers(item, r))
            .collect();
        if inc.iter().any(|c| *c) || exc.iter().any(|c| *c) {
            self.edit(|s| {
                let mut i = 0;
                s.include.retain(|_| {
                    i += 1;
                    !inc[i - 1]
                });
                let mut i = 0;
                s.exclude.retain(|_| {
                    i += 1;
                    !exc[i - 1]
                });
            });
        }
        let (n, total) = self.tally(item);
        if on && n < total {
            self.edit(|s| s.include.push(rule));
        } else if !on && n > 0 {
            self.edit(|s| s.exclude.push(rule));
        }
    }

    /// Space on marked rows: choose them all, or unchoose them all when every
    /// one is already chosen. x leaves them all out.
    pub fn set_marked(&mut self, on: Option<bool>) {
        let items: Vec<Item> = self
            .items()
            .into_iter()
            .filter(|i| self.marks.contains(i))
            .collect();
        let on = on.unwrap_or_else(|| !items.iter().all(|&i| self.fully_chosen(i)));
        for item in items {
            self.set_chosen(item, on);
        }
    }

    /// `a`: mark every row in the list, or clear the marks when all are marked.
    pub fn mark_all(&mut self) {
        let items: Vec<Item> = self
            .items()
            .into_iter()
            .filter(|i| !matches!(i, Item::Missing(..)))
            .collect();
        if !items.is_empty() && items.iter().all(|i| self.marks.contains(i)) {
            self.marks.clear();
        } else {
            self.marks = items.into_iter().collect();
        }
    }

    /// shift+↑↓: mark the row under the cursor and move, extending the marks.
    fn mark_and_move(&mut self, d: isize) {
        if let Some(item) = self.current() {
            if !matches!(item, Item::Missing(..)) {
                self.marks.insert(item);
            }
        }
        self.move_by(d);
        if let Some(item) = self.current() {
            if !matches!(item, Item::Missing(..)) {
                self.marks.insert(item);
            }
        }
    }

    pub fn toggle_mode(&mut self) {
        self.edit(|s| {
            s.mode = if s.mode == Mode::All {
                Mode::Chosen
            } else {
                Mode::All
            }
        });
    }

    // ---- rows

    fn matches(&self, text: &str) -> bool {
        self.hit(text, &TagSet::default())
    }

    fn hit(&self, name: &str, tags: &TagSet) -> bool {
        let q = Query::parse(&self.filter);
        q.is_empty() || q.hit(name, tags)
    }

    pub fn items(&self) -> Vec<Item> {
        match self.view {
            View::Artists => (0..self.tree.artists.len())
                .filter(|&a| self.hit(&self.tree.artists[a].folder, &self.tree.artists[a].tags))
                .map(Item::Artist)
                .collect(),
            View::Albums => {
                let albums: Vec<usize> = match self.artist {
                    Some(a) => self.tree.artists[a].albums.clone(),
                    None => self
                        .tree
                        .artists
                        .iter()
                        .flat_map(|a| a.albums.clone())
                        .collect(),
                };
                albums
                    .into_iter()
                    .filter(|&al| {
                        let a = &self.tree.albums[al];
                        self.hit(
                            &format!("{} {}", a.name, self.tree.artists[a.artist].folder),
                            &a.tags,
                        )
                    })
                    .map(Item::Album)
                    .collect()
            }
            View::Tracks => match self.album {
                Some(al) => self.tree.albums[al]
                    .tracks
                    .iter()
                    .copied()
                    .filter(|&t| self.hit(&self.tree.tracks[t].name, &self.tree.tracks[t].tags))
                    .map(Item::Track)
                    .collect(),
                None if self.filter.chars().count() >= 2 => (0..self.tree.tracks.len())
                    .filter(|&t| {
                        self.hit(
                            &self.tree.tracks[t].entry.rel_path,
                            &self.tree.tracks[t].tags,
                        )
                    })
                    .take(2000)
                    .map(Item::Track)
                    .collect(),
                None => Vec::new(),
            },
            View::Playlists => match self.playlist {
                Some(p) => {
                    let pl = &self.tree.playlists[p];
                    let mut v: Vec<Item> = pl
                        .tracks
                        .iter()
                        .copied()
                        .filter(|&t| self.matches(&self.tree.tracks[t].entry.rel_path))
                        .map(Item::Track)
                        .collect();
                    v.extend(
                        (0..pl.missing.len())
                            .filter(|&m| self.matches(&pl.missing[m]))
                            .map(|m| Item::Missing(p, m)),
                    );
                    v
                }
                None => (0..self.tree.playlists.len())
                    .filter(|&p| self.listed(p) && self.matches(&self.tree.playlists[p].name))
                    .map(Item::Playlist)
                    .collect(),
            },
        }
    }

    /// Is the playlist in the Playlists view? Not a duplicate, from the
    /// chosen source, and mostly in the library (or named by a rule, or
    /// mostly-missing ones are shown).
    fn listed(&self, p: usize) -> bool {
        let pl = &self.tree.playlists[p];
        if self.source.is_some_and(|o| o != pl.origin) {
            return false;
        }
        match pl.hidden {
            Hidden::No => true,
            Hidden::Duplicate => false,
            Hidden::Missing => {
                (self.show_incomplete && !pl.tracks.is_empty())
                    || self
                        .sel
                        .include
                        .iter()
                        .chain(&self.sel.exclude)
                        .any(|r| self.covers(Item::Playlist(p), r))
            }
        }
    }

    /// The sources with playlists, for `o`.
    fn sources(&self) -> Vec<Origin> {
        let mut v: Vec<Origin> = self.tree.playlists.iter().map(|p| p.origin).collect();
        v.sort();
        v.dedup();
        v
    }

    /// All sources → each source with playlists → all again.
    fn next_source(&mut self) {
        let sources = self.sources();
        self.source = match self
            .source
            .and_then(|o| sources.iter().position(|s| *s == o))
        {
            None => sources.first().copied(),
            Some(i) => sources.get(i + 1).copied(),
        };
        self.marks.clear();
        self.cursor = 0;
    }

    /// (shown, duplicates hidden, mostly missing hidden, mostly missing shown
    /// dimmed) for the source shown.
    fn playlist_counts(&self) -> (usize, usize, usize, usize) {
        let mut c = (0, 0, 0, 0);
        for (p, pl) in self.tree.playlists.iter().enumerate() {
            if self.source.is_some_and(|o| o != pl.origin) {
                continue;
            }
            if pl.hidden == Hidden::Missing && self.listed(p) {
                c.3 += 1;
            } else if self.listed(p) {
                c.0 += 1;
            } else if pl.hidden == Hidden::Duplicate {
                c.1 += 1;
            } else {
                c.2 += 1;
            }
        }
        c
    }

    fn current(&self) -> Option<Item> {
        let items = self.items();
        items
            .get(self.cursor.min(items.len().saturating_sub(1)))
            .copied()
    }

    // ---- navigation

    fn set_view(&mut self, v: View) {
        self.marks.clear();
        self.view = v;
        self.cursor = 0;
        self.stack.clear();
        self.filter.clear();
        self.playlist = None;
        if v == View::Artists {
            self.artist = None;
        }
    }

    fn open_row(&mut self) {
        let Some(item) = self.current() else { return };
        let push = |p: &mut Self| {
            p.marks.clear();
            p.stack.push(p.cursor);
            p.cursor = 0;
            p.filter.clear();
        };
        match item {
            Item::Artist(a) => {
                push(self);
                self.artist = Some(a);
                self.view = View::Albums;
            }
            Item::Album(al) => {
                push(self);
                self.album = Some(al);
                self.artist = Some(self.tree.albums[al].artist);
                self.view = View::Tracks;
            }
            Item::Playlist(p) => {
                push(self);
                self.playlist = Some(p);
            }
            Item::Track(_) | Item::Missing(..) => {}
        }
    }

    fn up(&mut self) {
        let back = match self.view {
            View::Tracks if self.album.is_some() => {
                self.view = View::Albums;
                true
            }
            View::Albums if self.artist.is_some() => {
                self.view = View::Artists;
                self.artist = None;
                true
            }
            View::Playlists if self.playlist.is_some() => {
                self.playlist = None;
                true
            }
            _ => false,
        };
        if back {
            self.marks.clear();
            self.filter.clear();
            self.cursor = self.stack.pop().unwrap_or(0);
        }
    }

    fn move_by(&mut self, d: isize) {
        let n = self.items().len();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as isize + d).clamp(0, n as isize - 1) as usize;
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('a') && self.overlay == Overlay::None && !self.filtering {
                self.mark_all();
            }
            return Outcome::Stay;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match self.overlay {
            Overlay::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Enter | KeyCode::Char('q')
                ) {
                    self.overlay = Overlay::None;
                }
                return Outcome::Stay;
            }
            Overlay::Leave => {
                return match key.code {
                    KeyCode::Char('s') => Outcome::Save { leave: true },
                    KeyCode::Char('y') => Outcome::Leave,
                    KeyCode::Char('n') | KeyCode::Esc => {
                        self.overlay = Overlay::None;
                        Outcome::Stay
                    }
                    _ => Outcome::Stay,
                };
            }
            Overlay::Rules => {
                let n = self.sel.include.len() + self.sel.exclude.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('v') | KeyCode::Char('q') => {
                        self.overlay = Overlay::None
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.rules_cursor = self.rules_cursor.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.rules_cursor = (self.rules_cursor + 1).min(n.saturating_sub(1))
                    }
                    KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if n > 0 => {
                        let i = self.rules_cursor.min(n - 1);
                        let inc = self.sel.include.len();
                        self.edit(|s| {
                            if i < inc {
                                s.include.remove(i);
                            } else {
                                s.exclude.remove(i - inc);
                            }
                        });
                        self.rules_cursor = self.rules_cursor.min((n - 1).saturating_sub(1));
                    }
                    _ => {}
                }
                return Outcome::Stay;
            }
            Overlay::None => {}
        }
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                    self.cursor = 0;
                    self.marks.clear();
                }
                KeyCode::Enter | KeyCode::Down | KeyCode::Tab => self.filtering = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.cursor = 0;
                    self.marks.clear();
                }
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.cursor = 0;
                    self.marks.clear();
                }
                _ => {}
            }
            return Outcome::Stay;
        }
        let page = self.page.get().max(1) as isize;
        match key.code {
            KeyCode::Up if shift => self.mark_and_move(-1),
            KeyCode::Down if shift => self.mark_and_move(1),
            KeyCode::Char('K') => self.mark_and_move(-1),
            KeyCode::Char('J') => self.mark_and_move(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Char('a') => self.mark_all(),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.move_by(isize::MIN / 2),
            KeyCode::End => self.move_by(isize::MAX / 2),
            KeyCode::Char(' ') if !self.marks.is_empty() => self.set_marked(None),
            KeyCode::Char('x') if !self.marks.is_empty() => self.set_marked(Some(false)),
            KeyCode::Char(' ') => {
                if let Some(item) = self.current() {
                    self.toggle(item);
                }
            }
            KeyCode::Char('x') => {
                if let Some(item) = self.current() {
                    self.exclude(item);
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_row(),
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.up(),
            KeyCode::Tab => {
                let i = VIEWS.iter().position(|v| *v == self.view).unwrap_or(0);
                self.set_view(VIEWS[(i + 1) % 4]);
            }
            KeyCode::BackTab => {
                let i = VIEWS.iter().position(|v| *v == self.view).unwrap_or(0);
                self.set_view(VIEWS[(i + 3) % 4]);
            }
            KeyCode::Char(c @ '1'..='4') => self.set_view(VIEWS[c as usize - '1' as usize]),
            KeyCode::Char('/') => {
                self.filtering = true;
                self.cursor = 0;
            }
            KeyCode::Char('m') => self.toggle_mode(),
            KeyCode::Char('L') => self.edit(|s| s.likes = !s.likes),
            KeyCode::Char('v') => {
                self.overlay = Overlay::Rules;
                self.rules_cursor = 0;
            }
            KeyCode::Char('?') => self.overlay = Overlay::Help,
            KeyCode::Char('s') => return Outcome::Save { leave: false },
            KeyCode::Char('p') => return Outcome::PullPlaylists,
            KeyCode::Char('o') if self.view == View::Playlists && self.playlist.is_none() => {
                self.next_source()
            }
            KeyCode::Char('i') if self.view == View::Playlists && self.playlist.is_none() => {
                self.show_incomplete = !self.show_incomplete;
                self.marks.clear();
                self.cursor = 0;
            }
            KeyCode::Esc if !self.marks.is_empty() => self.marks.clear(),
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.dirty() {
                    self.overlay = Overlay::Leave;
                } else {
                    return Outcome::Leave;
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    // ---- totals

    pub fn chosen_tracks(&self) -> usize {
        self.chosen.iter().filter(|c| **c).count()
    }

    /// (chosen bytes, to copy, to remove)
    pub fn totals(&self) -> (u64, u64, u64) {
        let (mut sel, mut add, mut rm) = (0, 0, 0);
        for (t, track) in self.tree.tracks.iter().enumerate() {
            let s = track.entry.size;
            if self.chosen[t] {
                sel += s;
                if !track.on_device {
                    add += s;
                }
            } else if track.on_device {
                rm += s;
            }
        }
        (sel, add, rm)
    }
}

// ---------------------------------------------------------------- drawing

fn kbd(k: &str) -> Span<'static> {
    theme::keycap(k)
}

fn hint(k: &str, label: &str) -> Vec<Span<'static>> {
    theme::hint(k, label)
}

fn box_for(chosen: usize, total: usize, mode: Mode) -> (&'static str, Color) {
    if total > 0 && chosen == total {
        ("[x]", AMBER)
    } else if chosen > 0 {
        ("[~]", AMBER_SOFT)
    } else if mode == Mode::All {
        ("[-]", RED)
    } else {
        ("[ ]", MUTED)
    }
}

fn pad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n > w {
        let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
        t.push('…');
        t
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

fn rpad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w {
        s.chars().take(w).collect()
    } else {
        format!("{}{s}", " ".repeat(w - n))
    }
}

struct RowText {
    box_: (&'static str, Color),
    name: String,
    name_color: Color,
    detail: String,
    count: String,
    size: String,
    device: (String, Color),
    openable: bool,
}

impl Picker {
    fn row_text(&self, item: Item) -> RowText {
        let mode = self.sel.mode;
        let dev = |ts: &[usize]| {
            let on = ts
                .iter()
                .filter(|&&t| self.tree.tracks[t].on_device)
                .count();
            let glyph = if on == 0 {
                "  "
            } else if on == ts.len() {
                "● "
            } else {
                "◐ "
            };
            let add = ts
                .iter()
                .filter(|&&t| self.chosen[t] && !self.tree.tracks[t].on_device)
                .count();
            let rm = ts
                .iter()
                .filter(|&&t| !self.chosen[t] && self.tree.tracks[t].on_device)
                .count();
            let delta = match (add, rm) {
                (0, 0) => String::new(),
                (a, 0) => format!("+{a}"),
                (0, r) => format!("−{r}"),
                (a, r) => format!("+{a}−{r}"),
            };
            (format!("{glyph}{delta}"), if rm > 0 { RED } else { GREEN })
        };
        let size =
            |ts: &[usize]| human_size(ts.iter().map(|&t| self.tree.tracks[t].entry.size).sum());
        match item {
            Item::Artist(a) => {
                let ts = self.tracks_of(item);
                let (n, total) = self.tally(item);
                let albums = self.tree.artists[a].albums.len();
                RowText {
                    box_: box_for(n, total, mode),
                    name: self.tree.artists[a].folder.clone(),
                    name_color: Color::Reset,
                    detail: format!(
                        "{albums} album{}{}",
                        if albums == 1 { "" } else { "s" },
                        if n > 0 && n < total {
                            format!(" · {n} chosen")
                        } else {
                            String::new()
                        }
                    ),
                    count: total.to_string(),
                    size: size(&ts),
                    device: dev(&ts),
                    openable: true,
                }
            }
            Item::Album(al) => {
                let ts = self.tracks_of(item);
                let (n, total) = self.tally(item);
                let album = &self.tree.albums[al];
                RowText {
                    box_: box_for(n, total, mode),
                    name: album.name.clone(),
                    name_color: Color::Reset,
                    detail: {
                        let mut parts: Vec<String> = Vec::new();
                        if self.artist.is_none() {
                            parts.push(self.tree.artists[album.artist].folder.clone());
                        }
                        let shown: Vec<String> = if album.genre.is_empty() {
                            Vec::new()
                        } else {
                            vec![album.genre.clone()]
                        };
                        let tags = album.tags.label(&shown);
                        if !tags.is_empty() {
                            parts.push(tags);
                        }
                        if n > 0 && n < total {
                            parts.push(format!("{n} of {total} chosen"));
                        }
                        parts.join(" · ")
                    },
                    count: total.to_string(),
                    size: size(&ts),
                    device: dev(&ts),
                    openable: true,
                }
            }
            Item::Track(t) => {
                let track = &self.tree.tracks[t];
                let album = &self.tree.albums[track.album];
                let in_list = self.view == View::Playlists || self.album.is_none();
                let mut detail = if in_list {
                    format!(
                        "{} · {}",
                        self.tree.artists[album.artist].folder, album.name
                    )
                } else {
                    String::new()
                };
                if let (View::Playlists, Some(p)) = (self.view, self.playlist) {
                    let own = self.chosen[t] && !self.wanted[p];
                    if self.wanted[p] && !own {
                        detail.push_str(" · via this playlist");
                    }
                }
                RowText {
                    box_: box_for(usize::from(self.chosen[t]), 1, mode),
                    name: if self.tree.liked.binary_search(&t).is_ok() {
                        format!("{} ♥", track.name)
                    } else {
                        track.name.clone()
                    },
                    name_color: Color::Reset,
                    detail,
                    count: String::new(),
                    size: human_size(track.entry.size),
                    device: dev(&[t]),
                    openable: false,
                }
            }
            Item::Playlist(p) => {
                let pl = &self.tree.playlists[p];
                let found = pl.tracks.len();
                let on = self.wanted[p];
                let thin = pl.hidden == Hidden::Missing;
                RowText {
                    box_: if on { ("[x]", AMBER) } else { ("[ ]", MUTED) },
                    name: pl.name.clone(),
                    name_color: if thin { MUTED } else { Color::Reset },
                    detail: format!(
                        "{} · {found}/{} in library{}",
                        source_label(pl.origin),
                        found + pl.missing.len(),
                        if thin { " · mostly missing" } else { "" }
                    ),
                    count: found.to_string(),
                    size: size(&pl.tracks),
                    device: (String::new(), GREEN),
                    openable: true,
                }
            }
            Item::Missing(p, m) => RowText {
                box_: ("   ", MUTED),
                name: self.tree.playlists[p].missing[m].clone(),
                name_color: MUTED,
                detail: "not in the library — left out".into(),
                count: String::new(),
                size: String::new(),
                device: (String::new(), MUTED),
                openable: false,
            },
        }
    }

    fn crumbs(&self) -> String {
        match self.view {
            View::Artists => "Library".into(),
            View::Albums => match self.artist {
                Some(a) => format!("Library › {}", self.tree.artists[a].folder),
                None => "Library › all albums".into(),
            },
            View::Tracks => match self.album {
                Some(al) => {
                    let album = &self.tree.albums[al];
                    format!(
                        "Library › {} › {}",
                        self.tree.artists[album.artist].folder, album.name
                    )
                }
                None => "Library › all tracks".into(),
            },
            View::Playlists => match self.playlist {
                Some(p) => {
                    let pl = &self.tree.playlists[p];
                    format!("{} playlists › {}", source_label(pl.origin), pl.name)
                }
                None => {
                    let ages: Vec<String> = self
                        .tree
                        .remote_ages
                        .iter()
                        .map(|(o, t)| format!("{} {}", source_label(*o), crate::playlists::age(*t)))
                        .collect();
                    let (shown, dupes, thin, dimmed) = self.playlist_counts();
                    let mut hidden = Vec::new();
                    if dupes > 0 {
                        hidden.push(format!(
                            "{dupes} duplicate{}",
                            if dupes == 1 { "" } else { "s" }
                        ));
                    }
                    if thin > 0 {
                        hidden.push(format!(
                            "{thin} mostly missing{}",
                            if self.show_incomplete {
                                ""
                            } else {
                                " (i shows)"
                            }
                        ));
                    }
                    let mut hidden = if hidden.is_empty() {
                        String::new()
                    } else {
                        format!(" · hidden: {}", hidden.join(", "))
                    };
                    if self.show_incomplete {
                        hidden.push_str(&format!(" · {dimmed} mostly missing, dimmed (i hides)"));
                    }
                    let from = self.source.map(source_label).unwrap_or("All sources");
                    let pulled = if ages.is_empty() {
                        "p pulls Navidrome and AudioMuse".into()
                    } else {
                        format!("{} · p pulls again", ages.join(" · "))
                    };
                    format!("{from} · {shown} shown{hidden} · {pulled}")
                }
            },
        }
    }
}

pub fn draw(frame: &mut Frame, area: Rect, p: &Picker) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title
            Constraint::Length(1), // gap
            Constraint::Length(1), // mode
            Constraint::Min(6),    // list box
            Constraint::Length(1), // totals
            Constraint::Length(1), // bar
            Constraint::Length(1), // budget note
            Constraint::Length(2), // keys
        ])
        .split(area);
    let rows = [
        rows[0], rows[2], rows[3], rows[4], rows[5], rows[7], rows[6],
    ];

    frame.render_widget(
        Paragraph::new(theme::page_title("Choose music", &p.device_name)),
        rows[0],
    );

    let all = p.sel.mode == Mode::All;
    let on = Style::default()
        .fg(theme::INK)
        .bg(AMBER)
        .add_modifier(Modifier::BOLD);
    let off = Style::default().fg(theme::TEXT);
    let edge = Style::default().fg(theme::LINE);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            kbd("m"),
            Span::styled(" Music on this player  ", Style::default().fg(theme::MUTED)),
            Span::styled("▕", edge),
            Span::styled(" Whole library ", if all { on } else { off }),
            Span::styled(" Only chosen music ", if all { off } else { on }),
            Span::styled("▏", edge),
            Span::styled(
                if all {
                    "  everything except [-] items   "
                } else {
                    "  nothing except [x] items   "
                },
                Style::default().fg(DIM),
            ),
            kbd("L"),
            Span::styled(
                format!(
                    " ♥ liked songs always on: {}",
                    if p.sel.likes { "yes" } else { "no" }
                ),
                if p.sel.likes {
                    Style::default().fg(AMBER)
                } else {
                    Style::default().fg(DIM)
                },
            ),
            Span::styled(
                if p.sel.likes {
                    format!(" ({})", p.tree.liked.len())
                } else {
                    String::new()
                },
                Style::default().fg(DIM),
            ),
        ])),
        rows[1],
    );
    let state = if p.dirty() {
        Span::styled("● unsaved changes   ", Style::default().fg(AMBER))
    } else if p.saved_note {
        Span::styled("✓ saved · preview refreshed   ", Style::default().fg(GREEN))
    } else {
        Span::raw("")
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![state, kbd("s"), Span::raw(" Save ")]))
            .alignment(ratatui::layout::Alignment::Right),
        rows[1],
    );

    // the list box: tabs, crumbs + filter, header, rows
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::LINE));
    let inner = block.inner(rows[2]);
    frame.render_widget(block, rows[2]);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);
    let mut tabs: Vec<Span> = Vec::new();
    for (i, v) in VIEWS.iter().enumerate() {
        let here = *v == p.view;
        let style = if here {
            Style::default()
                .fg(theme::INK)
                .bg(AMBER)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        let num = if here {
            style
        } else {
            Style::default().fg(AMBER).add_modifier(Modifier::BOLD)
        };
        tabs.push(Span::styled(format!(" {} ", i + 1), num));
        tabs.push(Span::styled(format!("{} ", v.label()), style));
        tabs.push(Span::styled("│", Style::default().fg(theme::LINE)));
    }
    tabs.push(Span::styled("  tab ⇥  ", Style::default().fg(DIM)));
    tabs.push(Span::styled(p.crumbs(), Style::default().fg(theme::MUTED)));
    frame.render_widget(Paragraph::new(Line::from(tabs)), parts[0]);

    let filter_line = if p.filtering {
        Line::from(vec![
            kbd("/"),
            Span::raw(format!(" {}", p.filter)),
            Span::styled("▏", Style::default().fg(AMBER)),
            Span::styled(
                "   ⏎ or ↓ back to the list · esc clears",
                Style::default().fg(DIM),
            ),
        ])
    } else if p.filter.is_empty() {
        Line::from(vec![
            kbd("/"),
            Span::styled(
                " filter — type to narrow, ⏎ or ↓ back to the list, esc clears",
                Style::default().fg(DIM),
            ),
        ])
    } else {
        Line::from(vec![
            kbd("/"),
            Span::raw(format!(" {}", p.filter)),
            Span::styled(
                "   / edit · esc in the filter clears",
                Style::default().fg(DIM),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(filter_line), parts[1]);
    if !p.filter.is_empty() {
        let n = p.items().len();
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("{n} match{} ", if n == 1 { "" } else { "es" }),
                Style::default().fg(DIM),
            ))
            .alignment(ratatui::layout::Alignment::Right),
            parts[1],
        );
    }

    let width = parts[3].width as usize;
    let (w_count, w_size, w_dev) = (7usize, 10usize, 11usize);
    let w_detail = if width > 100 {
        30
    } else if width > 80 {
        20
    } else {
        0
    };
    let w_name = width
        .saturating_sub(2 + 4 + w_detail + w_count + w_size + w_dev + 1)
        .max(10);
    let name_head = match p.view {
        View::Artists => "artist",
        View::Albums => "album",
        View::Tracks => "track",
        View::Playlists if p.playlist.is_some() => "track",
        View::Playlists => "playlist",
    };
    let head = format!(
        "      {}{}{}{}{}",
        pad(name_head, w_name),
        if w_detail > 0 {
            pad("", w_detail)
        } else {
            String::new()
        },
        rpad("tracks", w_count),
        rpad("size", w_size),
        rpad("on player", w_dev)
    );
    frame.render_widget(
        Paragraph::new(Span::styled(head, Style::default().fg(DIM))),
        parts[2],
    );

    let items = p.items();
    let h = parts[3].height as usize;
    p.page.set(h.saturating_sub(1).max(1));
    let cursor = p.cursor.min(items.len().saturating_sub(1));
    let mut off = p.offset.get();
    if cursor < off {
        off = cursor;
    }
    if cursor >= off + h {
        off = cursor + 1 - h;
    }
    p.offset.set(off);
    let mut lines: Vec<Line> = Vec::new();
    if items.is_empty() {
        let msg = match p.view {
            View::Tracks if p.album.is_none() && p.filter.chars().count() < 2 => {
                "Open an album (⏎ on it in Albums), or type / and two letters to search every track."
            }
            _ if !p.filter.is_empty() => "No matches. esc in the filter clears it.",
            View::Playlists if p.playlist.is_none() && !p.tree.playlists.is_empty() => {
                "No playlists to show here: o shows another source, i shows mostly-missing ones (duplicates stay hidden)."
            }
            View::Playlists => "No playlists yet: library playlists come from the playlist folder; p pulls Navidrome and AudioMuse.",
            _ => "Nothing here yet — index the library first (i on the dashboard).",
        };
        lines.push(Line::from(Span::styled(
            format!("  {msg}"),
            Style::default().fg(DIM),
        )));
    }
    for (i, item) in items.iter().enumerate().skip(off).take(h) {
        let r = p.row_text(*item);
        let here = i == cursor;
        let marked = p.marks.contains(item);
        let bg = if here {
            CURSOR_BG
        } else if marked {
            MARK_BG
        } else {
            Color::Reset
        };
        let base = Style::default().bg(bg);
        let name = format!("{}{}", r.name, if r.openable { " ›" } else { "" });
        let gutter = match (here, marked) {
            (true, true) => Span::styled("▸•", base.fg(AMBER).add_modifier(Modifier::BOLD)),
            (true, false) => Span::styled("▸ ", base.fg(AMBER).add_modifier(Modifier::BOLD)),
            (false, true) => Span::styled(" •", base.fg(MARK_FG).add_modifier(Modifier::BOLD)),
            (false, false) => Span::styled("  ", base),
        };
        let mut spans = vec![
            gutter,
            Span::styled(
                format!("{} ", r.box_.0),
                base.fg(r.box_.1).add_modifier(Modifier::BOLD),
            ),
            Span::styled(pad(&name, w_name), base.fg(r.name_color)),
        ];
        if w_detail > 0 {
            spans.push(Span::styled(pad(&r.detail, w_detail), base.fg(DIM)));
        }
        spans.push(Span::styled(rpad(&r.count, w_count), base.fg(DIM)));
        spans.push(Span::styled(rpad(&r.size, w_size), base));
        spans.push(Span::styled(rpad(&r.device.0, w_dev), base.fg(r.device.1)));
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), parts[3]);

    // totals and budget
    let (sel, add, rm) = p.totals();
    let budget = if p.budget > 0 {
        format!(" of {} budget", human_size(p.budget))
    } else {
        String::new()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" Selected "),
            Span::styled(
                p.chosen_tracks().to_string(),
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" tracks · "),
            Span::styled(
                human_size(sel),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(budget),
        ])),
        rows[3],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!("+{} to copy", human_size(add)),
                Style::default().fg(GREEN),
            ),
            Span::raw("   "),
            Span::styled(
                format!("−{} to remove ", human_size(rm)),
                Style::default().fg(RED),
            ),
        ]))
        .alignment(ratatui::layout::Alignment::Right),
        rows[3],
    );
    let ratio = if p.budget > 0 {
        sel as f64 / p.budget as f64
    } else {
        0.0
    };
    let bar_color = if ratio > 1.0 {
        Color::Rgb(255, 107, 107)
    } else if ratio > 0.9 {
        Color::Rgb(255, 159, 67)
    } else {
        AMBER
    };
    let bar_w = (rows[4].width as usize).saturating_sub(2);
    let filled = ((ratio.min(1.0)) * bar_w as f64).round() as usize;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled("█".repeat(filled), Style::default().fg(bar_color)),
            Span::styled(
                "░".repeat(bar_w.saturating_sub(filled)),
                Style::default().fg(Color::Rgb(48, 54, 61)),
            ),
        ])),
        rows[4],
    );
    let note = if ratio > 1.0 {
        Span::styled(
            format!(
                " {} won't fit: the broadest choices are cut first",
                human_size(sel - p.budget)
            ),
            Style::default().fg(RED),
        )
    } else {
        Span::styled(
            format!(
                " If space runs out: tracks › playlists › albums › artists{} keep priority",
                if all { " › rest of library" } else { "" }
            ),
            Style::default().fg(DIM),
        )
    };
    frame.render_widget(Paragraph::new(note), rows[6]);

    let mut keys = Vec::new();
    if p.marks.is_empty() {
        // (key, label, priority): the lowest priorities give way on a narrow terminal
        let mut all = vec![
            ("↑↓", "move", 3),
            ("space", "choose", 9),
            ("x", "exclude", 6),
            ("a", "mark all", 4),
            ("⏎", "open", 7),
            ("⌫", "up", 2),
            ("tab", "view", 1),
            ("/", "filter", 5),
            ("v", "rules", 0),
            ("s", "save", 8),
            ("?", "keys", 10),
        ];
        if p.view == View::Playlists {
            all.insert(9, ("p", "pull", 5));
            if p.playlist.is_none() {
                all.insert(9, ("o", "source", 9));
            }
        }
        let width = |v: &[(&str, &str, i32)]| {
            v.iter()
                .map(|(k, l, _)| k.chars().count() + l.chars().count() + 6)
                .sum::<usize>()
        };
        while width(&all) > rows[5].width as usize {
            let Some(i) = all
                .iter()
                .enumerate()
                .min_by_key(|(_, h)| h.2)
                .map(|(i, _)| i)
            else {
                break;
            };
            all.remove(i);
        }
        for (k, l, _) in all {
            keys.extend(hint(k, l));
        }
    } else {
        let n = p.items().iter().filter(|i| p.marks.contains(i)).count();
        let all_on = p
            .items()
            .iter()
            .filter(|i| p.marks.contains(i))
            .all(|&i| p.fully_chosen(i));
        keys.push(Span::styled(
            format!(" {n} marked   "),
            Style::default().fg(MARK_FG).add_modifier(Modifier::BOLD),
        ));
        for (k, l) in [
            ("space", if all_on { "unchoose all" } else { "choose all" }),
            ("x", "leave all out"),
            ("⇧↑↓", "extend"),
            ("a", "mark all / none"),
            ("esc", "clear marks"),
        ] {
            keys.extend(hint(k, l));
        }
    }
    let rule = Line::from(Span::styled(
        "─".repeat(rows[5].width as usize),
        Style::default().fg(theme::RULE),
    ));
    frame.render_widget(Paragraph::new(vec![rule, Line::from(keys)]), rows[5]);

    match p.overlay {
        Overlay::None => {}
        Overlay::Help => draw_help(frame, area),
        Overlay::Leave => draw_leave(frame, area),
        Overlay::Rules => draw_rules(frame, area, p),
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn overlay_block(title: &str) -> Block<'static> {
    theme::popup(title, AMBER)
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let r = centered(area, 72, 24);
    frame.render_widget(Clear, r);
    let rows: Vec<Line> = [
        ("↑ ↓  j k", "move"),
        ("PgUp PgDn Home End", "jump"),
        ("space", "choose / unchoose (all marked rows, if any)"),
        ("a  ctrl+a", "mark every row in the list (again: none)"),
        ("⇧↑ ⇧↓  J K", "mark rows one by one"),
        ("x", "exclude (overrides a broader choice)"),
        ("esc", "clear the marks, then back to the menu"),
        ("⏎ → l", "open the next level"),
        ("← ⌫ h", "up one level"),
        ("tab ⇧tab  1–4", "switch view"),
        ("/", "filter (⏎ back to the list, esc clears)"),
        (
            "  genre: year: artist:",
            "filter by tag: /genre:jazz year:195",
        ),
        ("m", "whole library ⇄ only chosen music"),
        ("L", "liked songs always on / off (♥ marks them)"),
        ("p", "pull Navidrome and AudioMuse playlists again"),
        ("o", "playlists from: all → library → AudioMuse → Navidrome"),
        ("i", "mostly-missing playlists: hidden ⇄ shown dimmed"),
        ("v", "rules (d deletes one)"),
        ("s", "save"),
    ]
    .into_iter()
    .map(|(k, l)| Line::from(vec![kbd(k), Span::raw(format!("  {l}"))]))
    .chain([
        Line::raw(""),
        Line::from(Span::styled(
            "⏎ drills down: artist › albums › tracks, playlist › its tracks.",
            Style::default().fg(DIM),
        )),
        Line::from(Span::styled(
            "space only chooses — it never opens.   ? or esc closes",
            Style::default().fg(DIM),
        )),
    ])
    .collect();
    frame.render_widget(Paragraph::new(rows).block(overlay_block("Keys")), r);
}

fn draw_leave(frame: &mut Frame, area: Rect) {
    let r = centered(area, 64, 7);
    frame.render_widget(Clear, r);
    let lines = vec![
        Line::from(Span::styled(
            "Your choices for this player are not saved yet.",
            Style::default().fg(DIM),
        )),
        Line::raw(""),
        Line::from(vec![
            kbd("s"),
            Span::raw(" Save and leave   "),
            kbd("y"),
            Span::raw(" Discard and leave   "),
            kbd("n"),
            Span::raw(" Keep editing"),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(overlay_block("Leave with unsaved changes?"))
            .wrap(Wrap { trim: false }),
        r,
    );
}

fn draw_rules(frame: &mut Frame, area: Rect, p: &Picker) {
    // a page of its own over the picker, under the title row
    let r = Rect {
        y: area.y + 2,
        height: area.height.saturating_sub(2),
        ..area
    };
    frame.render_widget(Clear, r);
    let resolved = p.resolver.resolve(&p.sel);
    let unresolved: HashSet<&Rule> = resolved.unresolved.iter().collect();
    let counts: HashMap<&Rule, usize> = resolved.counts.iter().map(|(r, n)| (r, *n)).collect();
    let inner_w = r.width.saturating_sub(4) as usize;
    let (w_mark, w_kind, w_res) = (8usize, 10usize, (inner_w / 3).clamp(20, 44));
    let w_value = inner_w.saturating_sub(w_mark + w_kind + w_res).max(10);
    let head = Style::default().fg(DIM);
    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "What is saved in sync.json for this player · mode: {}.",
                if p.sel.mode == Mode::All { "whole library" } else { "only chosen music" }
            ),
            Style::default().fg(theme::MUTED),
        )),
        Line::from(Span::styled(
            "Rules are live: an artist rule picks up albums added later; a playlist follows its source.",
            Style::default().fg(theme::MUTED),
        )),
        Line::raw(""),
        Line::from(vec![
            Span::styled(pad("  rule", w_mark), head),
            Span::styled(pad("kind", w_kind), head),
            Span::styled(pad("value", w_value), head),
            Span::styled("resolves to", head),
        ]),
        Line::from(Span::styled("─".repeat(inner_w), Style::default().fg(theme::RULE))),
    ];
    let mut i = 0usize;
    for (title, rules, sign, color) in [
        ("Include", &p.sel.include, "+", GREEN),
        ("Exclude", &p.sel.exclude, "−", RED),
    ] {
        lines.push(Line::from(Span::styled(
            title,
            Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
        )));
        if rules.is_empty() {
            lines.push(Line::from(Span::styled("  none", Style::default().fg(DIM))));
        }
        for rule in rules.iter() {
            let here = i == p.rules_cursor;
            let base = Style::default().bg(if here { CURSOR_BG } else { Color::Reset });
            let (kind, value) = match rule {
                Rule::Track { track, .. } => ("track", track.clone()),
                Rule::Album { album } => ("album", album.clone()),
                Rule::Artist { artist } => ("artist", artist.clone()),
                Rule::Playlist { playlist, name, .. } => {
                    ("playlist", format!("{playlist} · {name}"))
                }
            };
            let (mark, note, nc) = if unresolved.contains(rule) {
                ("!", "matches nothing — moved or deleted?".to_string(), RED)
            } else {
                let n = counts.get(rule).copied().unwrap_or(0);
                (
                    sign,
                    format!("{n} track{}", if n == 1 { "" } else { "s" }),
                    theme::MUTED,
                )
            };
            lines.push(Line::from(vec![
                Span::styled(
                    if here { "▸ " } else { "  " },
                    base.fg(AMBER).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    pad(mark, w_mark - 2),
                    base.fg(if mark == "!" { RED } else { color })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(pad(kind, w_kind), base),
                Span::styled(pad(&value, w_value), base),
                Span::styled(pad(&note, w_res), base.fg(nc)),
            ]));
            i += 1;
        }
        lines.push(Line::raw(""));
    }
    if p.sel.likes {
        lines.push(Line::from(vec![
            Span::styled(pad("  ♥", w_mark), Style::default().fg(GREEN)),
            Span::styled(pad("likes", w_kind), Style::default()),
            Span::styled(pad("liked songs always on", w_value), Style::default()),
            Span::styled(
                format!(
                    "{} found in the library (L turns it off)",
                    p.tree.liked.len()
                ),
                Style::default().fg(theme::MUTED),
            ),
        ]));
        lines.push(Line::raw(""));
    }
    // the notes and keys sit at the bottom
    let notes = [
        "Most specific wins: track › playlist › album › artist › mode. On a tie, exclude wins.",
        "A chosen playlist brings its tracks even from an excluded artist or album, so no playlist points at a missing file.",
    ];
    let body_h = r.height.saturating_sub(2) as usize;
    let tail = notes.len() + 3;
    while lines.len() + tail < body_h {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(Span::styled(
        "─".repeat(inner_w),
        Style::default().fg(theme::RULE),
    )));
    for n in notes {
        lines.push(Line::from(Span::styled(
            n,
            Style::default().fg(theme::MUTED),
        )));
    }
    let mut keys = Vec::new();
    for (k, l) in [
        ("↑↓", "move"),
        ("d", "delete rule"),
        ("esc", "back to the picker"),
    ] {
        keys.extend(hint(k, l));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(keys));
    frame.render_widget(
        Paragraph::new(lines).block(overlay_block("Choose music ▸ Rules")),
        r,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(rel: &str, n: i32, title: &str) -> FileRow {
        FileRow {
            rel: rel.into(),
            size: 100,
            track_no: n,
            title: title.into(),
            content_key: format!("k-{rel}"),
            ..FileRow::default()
        }
    }

    fn picker(mode: Mode) -> Picker {
        let rows = vec![
            row("Radiohead/OK Computer/01.flac", 1, "Airbag"),
            row("Radiohead/OK Computer/12.flac", 12, "The Tourist"),
            row("Radiohead/Kid A/01.flac", 1, "Everything"),
            row("Bjork/Post/03.flac", 3, "Hyperballad"),
            row("loose.flac", 0, ""),
        ];
        let lists = vec![(
            "Road Trip.m3u8".to_string(),
            vec!["Bjork/Post/03.flac".to_string(), "Gone/x.flac".to_string()],
        )];
        let tree = Tree::from_rows(rows, lists, &|rel| rel.starts_with("Radiohead/OK"));
        Picker::new(
            tree,
            Selection {
                mode,
                ..Selection::default()
            },
            1000,
            "iPod".into(),
        )
    }

    fn press(p: &mut Picker, code: KeyCode) -> Outcome {
        p.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn tree_groups_by_folder_and_names_tracks() {
        let p = picker(Mode::Chosen);
        assert_eq!(
            p.tree
                .artists
                .iter()
                .map(|a| a.folder.as_str())
                .collect::<Vec<_>>(),
            ["Bjork", "Radiohead"]
        );
        assert_eq!(
            p.tree.albums.len(),
            3,
            "a file outside any folder is not listed"
        );
        let ok = p
            .tree
            .albums
            .iter()
            .find(|a| a.name == "OK Computer")
            .unwrap();
        assert_eq!(p.tree.tracks[ok.tracks[0]].name, "01  Airbag");
        assert!(p.tree.tracks[ok.tracks[0]].on_device);
        assert_eq!(p.tree.playlists[0].missing, ["Gone/x.flac"]);
    }

    #[test]
    fn enter_drills_down_and_space_only_chooses() {
        let mut p = picker(Mode::Chosen);
        press(&mut p, KeyCode::Down); // Radiohead
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(
            p.sel.include,
            vec![Rule::Artist {
                artist: "Radiohead".into()
            }]
        );
        assert_eq!(p.view, View::Artists, "space did not open anything");
        press(&mut p, KeyCode::Enter);
        assert_eq!(p.view, View::Albums);
        press(&mut p, KeyCode::Enter); // first album of Radiohead
        assert_eq!(p.view, View::Tracks);
        assert_eq!(
            p.items().len(),
            1,
            "Kid A, the first Radiohead album, has one track"
        );
        press(&mut p, KeyCode::Left);
        press(&mut p, KeyCode::Left);
        assert_eq!(
            (p.view, p.cursor),
            (View::Artists, 1),
            "back to the row we opened"
        );
        // playlists open too
        press(&mut p, KeyCode::Char('4'));
        press(&mut p, KeyCode::Enter);
        assert_eq!(
            p.items(),
            vec![
                Item::Track(p.tree.playlists[0].tracks[0]),
                Item::Missing(0, 0)
            ]
        );
    }

    #[test]
    fn unchoosing_inside_a_chosen_artist_adds_an_exclude() {
        let mut p = picker(Mode::Chosen);
        let rh = Item::Artist(1);
        p.toggle(rh);
        let ok = p
            .tree
            .albums
            .iter()
            .position(|a| a.name == "OK Computer")
            .unwrap();
        let tourist = p.tree.albums[ok].tracks[1];
        p.toggle(Item::Track(tourist));
        assert_eq!(
            p.sel.exclude,
            vec![Rule::Track {
                track: "Radiohead/OK Computer/12.flac".into(),
                key: "k-Radiohead/OK Computer/12.flac".into()
            }]
        );
        assert_eq!(p.tally(rh), (2, 3));
        // choosing the artist again clears the exclude beneath it
        p.toggle(rh);
        assert!(p.sel.exclude.is_empty());
        assert_eq!(
            p.sel.include,
            vec![Rule::Artist {
                artist: "Radiohead".into()
            }]
        );
        assert_eq!(p.tally(rh), (3, 3));
        // and unchoosing it drops the include instead of adding an exclude
        p.toggle(rh);
        assert!(p.sel.include.is_empty() && p.sel.exclude.is_empty());
    }

    #[test]
    fn whole_library_mode_leaves_out_with_excludes_and_playlists_toggle() {
        let mut p = picker(Mode::All);
        assert_eq!(p.chosen_tracks(), 4);
        p.toggle(Item::Artist(0));
        assert_eq!(
            p.sel.exclude,
            vec![Rule::Artist {
                artist: "Bjork".into()
            }]
        );
        assert_eq!(p.chosen_tracks(), 3);
        // even in whole-library mode a playlist is written only when chosen
        assert!(!p.wanted[0]);
        p.toggle(Item::Playlist(0));
        assert!(p.wanted[0] && p.sel.include.len() == 1);
        p.toggle(Item::Playlist(0));
        assert!(!p.wanted[0] && p.sel.include.is_empty() && p.sel.exclude.len() == 1);
    }

    #[test]
    fn filter_esc_and_leave_flow() {
        let mut p = picker(Mode::Chosen);
        press(&mut p, KeyCode::Char('/'));
        for c in "bj".chars() {
            press(&mut p, KeyCode::Char(c));
        }
        assert_eq!(p.items(), vec![Item::Artist(0)]);
        press(&mut p, KeyCode::Esc);
        assert_eq!(p.items().len(), 2, "esc in the filter clears it");
        assert_eq!(
            press(&mut p, KeyCode::Esc),
            Outcome::Leave,
            "nothing changed: leave at once"
        );
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Stay);
        assert_eq!(p.overlay, Overlay::Leave);
        assert_eq!(
            press(&mut p, KeyCode::Char('s')),
            Outcome::Save { leave: true }
        );
    }

    #[test]
    fn totals_count_copies_and_removals() {
        let mut p = picker(Mode::Chosen);
        assert_eq!(
            p.totals(),
            (0, 0, 200),
            "two OK Computer tracks on the player, none chosen"
        );
        p.toggle(Item::Artist(0));
        assert_eq!(p.totals(), (100, 100, 200));
    }

    #[test]
    fn mark_all_then_space_chooses_and_unchooses_every_row() {
        let mut p = picker(Mode::Chosen);
        press(&mut p, KeyCode::Char('a'));
        assert_eq!(p.marks.len(), 2, "both artists marked");
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(p.chosen_tracks(), 4, "every artist chosen");
        assert_eq!(p.sel.include.len(), 2);
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(p.chosen_tracks(), 0, "space again unchooses them all");
        assert!(
            p.sel.include.is_empty() && p.sel.exclude.is_empty(),
            "no leftover rules"
        );
        // a mixed list: one chosen, one not → space chooses the rest
        p.toggle(Item::Artist(0));
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(p.chosen_tracks(), 4);
        // x leaves all marked rows out
        press(&mut p, KeyCode::Char('x'));
        assert_eq!(p.chosen_tracks(), 0);
        // a again clears the marks; esc clears them before it leaves
        press(&mut p, KeyCode::Char('a'));
        assert!(p.marks.is_empty());
        press(&mut p, KeyCode::Char('a'));
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Stay);
        assert!(p.marks.is_empty());
    }

    #[test]
    fn marks_follow_the_filter_and_shift_extends_them() {
        let mut p = picker(Mode::Chosen);
        press(&mut p, KeyCode::Char('2')); // all albums
        p.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(
            p.marks.len(),
            2,
            "shift+↓ marks the row it leaves and the row it lands on"
        );
        press(&mut p, KeyCode::Char(' '));
        let marked: Vec<Item> = p
            .items()
            .into_iter()
            .filter(|i| p.marks.contains(i))
            .collect();
        assert!(marked.iter().all(|&i| p.fully_chosen(i)));
        assert!(
            !p.fully_chosen(p.items()[2]),
            "the unmarked album is untouched"
        );
        // a filtered list: a marks only the matches
        press(&mut p, KeyCode::Esc);
        press(&mut p, KeyCode::Char('/'));
        for c in "kid".chars() {
            press(&mut p, KeyCode::Char(c));
        }
        press(&mut p, KeyCode::Enter);
        press(&mut p, KeyCode::Char('a'));
        assert_eq!(p.marks.len(), 1);
        // opening a row or switching view drops the marks
        press(&mut p, KeyCode::Enter);
        assert!(p.marks.is_empty());
        p.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(p.marks.len(), 1, "ctrl+a marks too");
        press(&mut p, KeyCode::Tab);
        assert!(p.marks.is_empty());
    }

    #[test]
    fn playlists_drop_duplicates_and_mostly_missing_and_filter_by_source() {
        use crate::playlists::{Source, SourcePlaylist};
        let list = |name: &str, id: &str, tracks: &[&str], missing: usize| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            missing: (0..missing).map(|i| format!("gone {i}")).collect(),
        };
        let mut cache = RemoteCache::default();
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![
                list("1990s", "a", &["Radiohead/Kid A/01.flac"], 0),
                list(
                    "1990s",
                    "b",
                    &["Radiohead/Kid A/01.flac", "Bjork/Post/03.flac"],
                    0,
                ),
                list("1990s", "c", &[], 0),
                // the library's Road Trip has 1 of 2: this copy has 2 of 2
                list(
                    "Road Trip",
                    "d",
                    &["Radiohead/Kid A/01.flac", "Bjork/Post/03.flac"],
                    0,
                ),
                list("Thin", "e", &["Bjork/Post/03.flac"], 2),
                list("Empty", "f", &[], 3),
            ],
        });
        cache.put(&Source {
            origin: Origin::AudioMuse,
            playlists: vec![list("Mix", "m", &["Bjork/Post/03.flac"], 1)],
        });
        let mut p = picker(Mode::All);
        p.set_remote(&cache);
        press(&mut p, KeyCode::Char('4'));
        let shown = |p: &Picker| -> Vec<String> {
            p.items()
                .into_iter()
                .map(|i| match i {
                    Item::Playlist(x) => format!(
                        "{}:{}",
                        p.tree.playlists[x].origin.as_str(),
                        p.tree.playlists[x].id
                    ),
                    _ => unreachable!(),
                })
                .collect()
        };
        assert_eq!(
            shown(&p),
            ["audiomuse:m", "navidrome:b", "navidrome:d"],
            "one of each name, the fullest; none mostly missing"
        );
        assert!(
            p.crumbs()
                .contains("3 shown · hidden: 3 duplicates, 2 mostly missing (i shows)"),
            "{}",
            p.crumbs()
        );
        // i: mostly-missing ones with any track in the library show, dimmed;
        // one with none stays hidden
        press(&mut p, KeyCode::Char('i'));
        assert_eq!(
            shown(&p),
            ["audiomuse:m", "navidrome:b", "navidrome:d", "navidrome:e"]
        );
        assert!(
            p.crumbs().contains(
                "hidden: 3 duplicates, 1 mostly missing · 1 mostly missing, dimmed (i hides)"
            ),
            "{}",
            p.crumbs()
        );
        let thin_row = p.row_text(Item::Playlist(
            p.tree.playlists.iter().position(|pl| pl.id == "e").unwrap(),
        ));
        assert_eq!(thin_row.name_color, MUTED);
        assert!(
            thin_row.detail.ends_with("1/3 in library · mostly missing"),
            "{}",
            thin_row.detail
        );
        press(&mut p, KeyCode::Char('i'));
        assert_eq!(shown(&p).len(), 3);
        // o: library → AudioMuse → Navidrome → all
        press(&mut p, KeyCode::Char('o'));
        assert_eq!(p.source, Some(Origin::Library));
        assert!(
            shown(&p).is_empty(),
            "the library's Road Trip lost to Navidrome's"
        );
        press(&mut p, KeyCode::Char('o'));
        assert_eq!(shown(&p), ["audiomuse:m"]);
        press(&mut p, KeyCode::Char('o'));
        assert_eq!(shown(&p), ["navidrome:b", "navidrome:d"]);
        assert!(
            p.crumbs().starts_with("Navidrome · 2 shown"),
            "{}",
            p.crumbs()
        );
        press(&mut p, KeyCode::Char('o'));
        assert_eq!(p.source, None);
        // a mostly-missing playlist a rule names stays, so it can be unchosen
        let thin = p.tree.playlists.iter().position(|pl| pl.id == "e").unwrap();
        p.toggle(Item::Playlist(thin));
        assert!(shown(&p).contains(&"navidrome:e".to_string()));
    }

    #[test]
    fn navidrome_playlists_from_the_cache_are_chosen_like_library_ones() {
        use crate::playlists::{Source, SourcePlaylist};
        let mut cache = RemoteCache::default();
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![SourcePlaylist {
                name: "Late".into(),
                id: "nd-1".into(),
                tracks: vec!["Radiohead/Kid A/01.flac".into()],
                missing: vec!["Someone – gone".into()],
            }],
        });
        let mut p = picker(Mode::All);
        p.ipod = false;
        p.set_remote(&cache);
        let late = p
            .tree
            .playlists
            .iter()
            .position(|pl| pl.origin == Origin::Navidrome)
            .unwrap();
        assert_eq!(p.tree.playlists[late].missing.len(), 1);
        assert!(
            !p.wanted[late],
            "a Walkman takes Navidrome playlists only when chosen"
        );
        p.toggle(Item::Playlist(late));
        assert!(p.wanted[late]);
        assert_eq!(
            p.sel.include,
            vec![Rule::Playlist {
                playlist: "navidrome".into(),
                name: "Late".into(),
                id: "nd-1".into()
            }]
        );
        p.toggle(Item::Playlist(late));
        assert!(!p.wanted[late] && p.sel.include.is_empty() && p.sel.exclude.is_empty());
        // in only-chosen mode, choosing it brings its track
        p.toggle_mode();
        assert_eq!(p.chosen_tracks(), 0);
        p.toggle(Item::Playlist(late));
        assert_eq!(p.chosen_tracks(), 1);
        // an iPod takes only the chosen ones too
        let mut q = picker(Mode::All);
        q.set_remote(&cache);
        assert!(q.wanted.iter().all(|w| !*w));
        // the Playlists view says when the source was read and that p reads it again
        q.set_view(View::Playlists);
        assert!(q.crumbs().contains("Navidrome just now"), "{}", q.crumbs());
        assert_eq!(press(&mut q, KeyCode::Char('p')), Outcome::PullPlaylists);
    }

    #[test]
    fn key_hints_fit_and_keep_save_and_help() {
        let p = picker(Mode::Chosen);
        for w in [80u16, 120, 160] {
            let backend = ratatui::backend::TestBackend::new(w, 20);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, f.area(), &p)).unwrap();
            let buf = terminal.backend().buffer().clone();
            let last: String = (0..w).map(|x| buf[(x, 19)].symbol().to_string()).collect();
            assert!(
                last.contains("save") && last.contains("keys") && last.contains("choose"),
                "{w}: {last}"
            );
        }
    }

    #[test]
    fn shift_l_keeps_liked_songs_on_the_player() {
        let mut p = picker(Mode::Chosen);
        p.tree.set_liked(&[
            "Bjork/Post/03.flac".to_string(),
            "Not/There.flac".to_string(),
        ]);
        p.resolver = build_resolver(&p.tree);
        p.resolve();
        assert_eq!(p.tree.liked.len(), 1);
        assert_eq!(p.chosen_tracks(), 0);
        press(&mut p, KeyCode::Char('L'));
        assert!(p.sel.likes && p.dirty());
        assert_eq!(p.chosen_tracks(), 1, "the liked song is chosen");
        assert!(p.sel.include.is_empty(), "as a switch, not a rule");
        assert!(p.row_text(Item::Track(p.tree.liked[0])).name.ends_with('♥'));
        press(&mut p, KeyCode::Char('L'));
        assert_eq!(p.chosen_tracks(), 0);
    }

    #[test]
    fn filter_by_genre_year_and_artist_tags() {
        let tagged = |rel: &str, genre: &str, year: i32, who: &str| FileRow {
            rel: rel.into(),
            size: 10,
            genre: genre.into(),
            year,
            album_artist: who.into(),
            content_key: format!("k-{rel}"),
            ..FileRow::default()
        };
        let rows = vec![
            tagged("Jamal/Live/01.flac", "Jazz", 1958, "Ahmad Jamal Trio"),
            tagged("Jamal/Live/02.flac", "Jazz", 1958, "Ahmad Jamal Trio"),
            tagged("Jamal/Later/01.flac", "Soul Jazz", 1970, "Ahmad Jamal"),
            tagged("AFI/Sing/01.flac", "Post-Punk", 2003, "AFI"),
        ];
        let mut p = Picker::new(
            Tree::from_rows(rows, vec![], &|_| false),
            Selection::default(),
            0,
            String::new(),
        );
        let names = |p: &Picker| {
            p.items()
                .iter()
                .map(|&i| p.row_text(i).name)
                .collect::<Vec<_>>()
        };
        p.set_view(View::Albums);
        p.filter = "genre:jazz".into();
        assert_eq!(names(&p), ["Later", "Live"]);
        p.filter = "jazz year:195".into();
        assert_eq!(names(&p), ["Live"]);
        p.filter = "artist:trio".into();
        assert_eq!(names(&p), ["Live"]);
        p.filter = "punk".into();
        assert_eq!(names(&p), ["Sing"], "a plain word matches the genre too");
        p.filter.clear();
        let live = p
            .items()
            .into_iter()
            .find(|&i| p.row_text(i).name == "Live")
            .unwrap();
        assert_eq!(p.row_text(live).detail, "Jamal · 1958 · Jazz");
        // artists roll their albums' tags up; the Tracks view searches them
        p.set_view(View::Artists);
        p.filter = "g:post".into();
        assert_eq!(names(&p), ["AFI"]);
        p.set_view(View::Tracks);
        p.filter = "year:1970".into();
        assert_eq!(p.items().len(), 1);
    }

    #[test]
    fn over_budget_warning_stays_on_screen() {
        let mut p = picker(Mode::All);
        p.budget = 150;
        let backend = ratatui::backend::TestBackend::new(100, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, f.area(), &p)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let text: String = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(text.contains("won't fit"), "{text}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn screens_look_choose_music() {
        use crate::ui::snapshot::{check, LARGE, SMALL};
        let _clock = crate::clock::stop();
        let named = |rel: &str, n: i32, title: &str, size: u64| FileRow {
            size: size << 20,
            ..row(rel, n, title)
        };
        let rows = vec![
            named("Aurora Vale/Night Ferry/01.flac", 1, "Slipway", 31),
            named("Aurora Vale/Night Ferry/02.flac", 2, "Lantern", 28),
            named(
                "Aurora Vale/A record with a very long name that goes on and on/01.flac",
                1,
                "One",
                12,
            ),
            named("夜の港/波止場にて/01.flac", 1, "霧笛", 40),
            named("The Copper Quartet/Blue Hours 🎷/01.flac", 1, "Dusk", 25),
        ];
        let lists = vec![
            (
                "Late.m3u8".to_string(),
                vec!["Aurora Vale/Night Ferry/01.flac".to_string()],
            ),
            (
                "霧の夜.m3u8".to_string(),
                vec![
                    "夜の港/波止場にて/01.flac".to_string(),
                    "Aurora Vale/Night Ferry/02.flac".to_string(),
                    "Gone/x.flac".to_string(),
                ],
            ),
        ];
        let tree = Tree::from_rows(rows, lists, &|rel| rel.contains("/Blue Hours"));
        let selection = Selection {
            include: vec![
                Rule::Album {
                    album: "Aurora Vale/Night Ferry".into(),
                },
                Rule::Artist {
                    artist: "夜の港".into(),
                },
                Rule::Album {
                    album: "Gone/Away".into(),
                },
            ],
            exclude: vec![Rule::Album {
                album: "The Copper Quartet/Blue Hours 🎷".into(),
            }],
            mode: Mode::Chosen,
            likes: true,
        };
        let mut p = Picker::new(tree, selection, 200 << 20, "Night Walkman".into());
        p.tree
            .set_liked(&["Aurora Vale/Night Ferry/02.flac".to_string()]);
        p.resolver = build_resolver(&p.tree);
        p.resolve();
        let both = |name: &str, p: &Picker| {
            for size in [SMALL, LARGE] {
                check(name, size, |f| {
                    theme::paint(f, f.area());
                    draw(f, f.area(), p);
                });
            }
        };
        both("choose-artists", &p);
        for (overlay, name) in [
            (Overlay::Help, "choose-help"),
            (Overlay::Leave, "choose-leave"),
            (Overlay::Rules, "choose-rules"),
        ] {
            p.overlay = overlay;
            both(name, &p);
        }
        p.overlay = Overlay::None;
        p.set_view(View::Albums);
        p.filter = "a".into();
        p.filtering = true;
        both("choose-albums", &p);
        p.filter.clear();
        p.filtering = false;
        p.set_view(View::Playlists);
        both("choose-playlists", &p);
        // everything, on a player that is too small, with rows marked
        p.set_view(View::Artists);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Char(' '));
        p.toggle_mode();
        p.budget = 60 << 20;
        p.mark_all();
        both("choose-over-budget", &p);
    }

    #[test]
    fn draws_without_panicking_in_small_and_large_terminals() {
        let mut p = picker(Mode::Chosen);
        for (w, h) in [(60, 16), (140, 40)] {
            let backend = ratatui::backend::TestBackend::new(w, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            p.mark_all();
            for overlay in [Overlay::None, Overlay::Help, Overlay::Rules, Overlay::Leave] {
                p.overlay = overlay;
                terminal.draw(|f| draw(f, f.area(), &p)).unwrap();
            }
        }
    }
}
