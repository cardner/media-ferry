//! Three-way likes: device ⇄ ListenBrainz ⇄ MusicBee, keyed per Walkman serial.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};

use crate::catalog::{self, Catalog};
use crate::credentials::{self, Credentials};
use crate::ipod::ratings::fnv;
use crate::keys as audio_keys;
use crate::library::Library;
use crate::listenbrainz::{self, LbError, Listen, ListenBrainz};
use crate::musicos::client::Storage;
use crate::musicos::{names, player};
use crate::paths;
use crate::player::PlayerKind;
use crate::scrobble_log::{
    count_uploadable_scrobbles, is_uploadable_scrobble, log_client, log_time_zone_unknown,
    parse_scrobbler_log, scrobble_log_body, ScrobbleEntry,
};
use crate::song_key::{
    artist_candidates, loose_key, norm_artist, norm_title, primary_artist, split_key,
    strip_leading_track_no, track_key, TrackMeta, UNIT,
};
use crate::storage::target::{Guard, Target};
use crate::storage::{self, volume};
use crate::sync::config::AppConfig;
use crate::sync::result::SyncResult;
use crate::util::clock;
use crate::walkman;

pub const STATE_VERSION: u32 = 2;
pub const DEVICE_LOVED_TSV: &str = "cinder_loved.tsv";
pub const DEVICE_IMPORT_TSV: &str = "cinder_liked_import.tsv";
pub const LIKED_PLAYLIST: &str = "Liked Songs.m3u8";
pub const STOCK_LIKED_PLAYLIST: &str = "Liked Songs.m3u";
pub const IMPORT_HEADER: &str = "# artist\ttitle — liked list pushed from the PC (likesync).\n# Cinder replaces cinder_liked.conf on the next start and renames this file .done.\n";
const SOURCES: [&str; 3] = ["device", "listenbrainz", "musicbee"];

// ── state ──────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub keys: BTreeMap<String, TrackMeta>,
    #[serde(default)]
    pub taken: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    #[serde(skip)]
    pub path: PathBuf,
    #[serde(default)]
    pub snapshots: BTreeMap<String, Snapshot>,
    #[serde(default)]
    pub liked: BTreeMap<String, TrackMeta>,
    #[serde(default)]
    pub last_sync: f64,
    #[serde(default = "state_version")]
    pub version: u32,
    /// Relative paths last written to each stock volume's Liked Songs.m3u.
    /// Keyed `stock:<device id>:<internal|sd>`.
    #[serde(default)]
    pub stock_playlist_paths: BTreeMap<String, Vec<String>>,
    /// Likes ListenBrainz had no recording for, by key: when that was last
    /// found (Unix seconds). They are tried again after [`RETRY_UNMATCHED_SECS`].
    #[serde(default)]
    pub unmatched: BTreeMap<String, i64>,
    /// For each Zune's device snapshot: the handle of each hearted track as it
    /// was saved, so a heart is only taken as removed from that same object.
    #[serde(default)]
    pub zune_handles: BTreeMap<String, BTreeMap<String, u32>>,
    /// For each iPod's and Walkman's device snapshot: the files of each song that
    /// was liked there when it was saved, so a like only counts as taken off when
    /// one of those files has lost it. (`Rated::file`, [`walkman_file`])
    #[serde(default, rename = "ipod_files")]
    pub liked_files: BTreeMap<String, SongFiles>,
}

/// The files on a player that hold a song, by like key.
pub type SongFiles = BTreeMap<String, Vec<u32>>;

/// How long a like ListenBrainz couldn't match waits before it is tried
/// again: MusicBrainz grows, but every try is a lookup.
pub const RETRY_UNMATCHED_SECS: i64 = 30 * 24 * 3600;

fn state_version() -> u32 {
    STATE_VERSION
}

impl Default for State {
    fn default() -> Self {
        Self {
            path: paths::likes_state_path(),
            snapshots: BTreeMap::new(),
            liked: BTreeMap::new(),
            last_sync: 0.0,
            version: STATE_VERSION,
            stock_playlist_paths: BTreeMap::new(),
            unmatched: BTreeMap::new(),
            zune_handles: BTreeMap::new(),
            liked_files: BTreeMap::new(),
        }
    }
}

/// A like key whose artist starts with the track number, as an older reader
/// took it from file names (`01 Courtney Barnett - Elevator Operator.m4a`):
/// the key without it, when that differs.
fn without_track_number(key: &str) -> Option<String> {
    let (artist, title) = key.split_once(UNIT)?;
    let digits = artist.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let rest = artist[digits..].trim_start_matches([' ', '.', '-', '_']);
    if rest.len() == artist.len() - digits || rest.is_empty() {
        return None; // "311", "10cc": no separator after the number
    }
    Some(format!("{rest}{UNIT}{title}"))
}

/// Drops like keys that are another liked key with a track number stuck to
/// the artist (see [`without_track_number`]), from the likes and every
/// snapshot. Returns how many were dropped from the likes.
///
/// Likes with no artist go too when the same title is liked with one: they
/// come from files read before their tags were (`01 Red Shoes.m4a`).
fn drop_numbered_twins(state: &mut State) -> usize {
    let titled: HashSet<&str> = state
        .liked
        .keys()
        .filter_map(|k| k.split_once(UNIT))
        .filter(|(a, _)| !a.is_empty())
        .map(|(_, t)| t)
        .collect();
    let junk: Vec<String> = state
        .liked
        .keys()
        .filter(|k| {
            without_track_number(k).is_some_and(|clean| state.liked.contains_key(&clean))
                || k.split_once(UNIT)
                    .is_some_and(|(a, t)| a.is_empty() && titled.contains(t))
        })
        .cloned()
        .collect();
    for k in &junk {
        state.liked.remove(k);
        state.unmatched.remove(k);
        for snap in state.snapshots.values_mut() {
            snap.keys.remove(k);
        }
    }
    junk.len()
}

impl State {
    pub fn load(path: &Path) -> Self {
        let _span = crate::trace::span("likes.state_load");
        let mut state = Self {
            path: path.to_path_buf(),
            ..Self::default()
        };
        let Ok(text) = fs::read_to_string(path) else {
            return state;
        };
        let Ok(data) = serde_json::from_str::<State>(&text) else {
            return state;
        };
        if data.version > STATE_VERSION {
            return state;
        }
        state.snapshots = data.snapshots;
        state.liked = data.liked;
        state.last_sync = data.last_sync;
        state.version = data.version;
        state.stock_playlist_paths = data.stock_playlist_paths;
        state.unmatched = data.unmatched;
        state.zune_handles = data.zune_handles;
        state.liked_files = data.liked_files;
        drop_numbered_twins(&mut state);
        state
    }

    pub fn save(&self) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::private_file::write(&self.path, text.as_bytes())
    }

    pub fn snapshot(&self, name: &str) -> Snapshot {
        self.snapshots.get(name).cloned().unwrap_or_default()
    }

    pub fn set_snapshot(&mut self, name: &str, keys: BTreeMap<String, TrackMeta>) {
        let taken = clock::now().as_secs_f64();
        self.snapshots
            .insert(name.to_string(), Snapshot { keys, taken });
    }

    pub fn migrate_legacy_device_snapshot(&mut self, device_id: &str) -> bool {
        if device_id.is_empty() || !self.snapshots.contains_key("device") {
            return false;
        }
        let keyed = format!("device:{device_id}");
        let legacy = self.snapshots.remove("device").unwrap();
        self.snapshots.entry(keyed).or_insert(legacy);
        true
    }

    pub fn first_run(&self) -> bool {
        self.snapshots.is_empty()
    }
}

// ── config ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LikesConfig {
    /// Empty: the one in `sync.json`.
    #[serde(default)]
    pub source_dir: String,
    /// The library's other folders, copied in from `sync.json` at load.
    #[serde(skip)]
    pub extra_source_dirs: Vec<String>,
    #[serde(default)]
    pub playlist_dir: String,
    #[serde(default)]
    pub internal_root: String,
    #[serde(default)]
    pub sd_root: String,
    #[serde(default)]
    pub musicbee_loved_playlist: String,
    #[serde(default)]
    pub musicbee_rating_threshold: f64,
    #[serde(default = "default_true")]
    pub musicbee_export_playlist: bool,
    #[serde(default = "default_true", alias = "lastfm_enabled")]
    pub listenbrainz_enabled: bool,
    #[serde(default = "default_conflict")]
    pub conflict: String,
    #[serde(default = "default_dest")]
    pub dest: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default = "default_true")]
    pub device_playlist: bool,
    #[serde(default = "default_true")]
    pub device_import: bool,
    /// The active player's, copied in at load; `None` before that.
    #[serde(skip)]
    pub device_kind: Option<PlayerKind>,
    /// iPod: tracks on On-The-Go count as liked (the device setting
    /// `ipod_on_the_go_likes`, copied in at load).
    #[serde(skip)]
    pub ipod_otg_likes: bool,
    /// The player always takes its liked songs (`Selection::likes`, copied in
    /// at load), so an iPod's Liked Songs also lists those still to be copied.
    #[serde(skip)]
    pub always_liked: bool,
    /// Zune: the player (`zune://<serial>`) and the MTPZ key file setting,
    /// copied in at load. Its hearts are the device's likes.
    #[serde(skip)]
    pub zune_root: String,
    #[serde(skip)]
    pub zune_key_file: String,
    /// The player's `allow_same_volume`, copied in at load.
    #[serde(skip)]
    pub allow_same_volume: bool,
    /// A Walkman on Wi-Fi that has other software by cable, as Cinder: that one
    /// keeps its likes in another way, so what was read there is kept apart.
    #[serde(skip)]
    pub other_by_cable: bool,
}

fn default_true() -> bool {
    true
}
fn default_conflict() -> String {
    "liked".into()
}
fn default_dest() -> String {
    "auto".into()
}

impl Default for LikesConfig {
    fn default() -> Self {
        Self {
            source_dir: String::new(),
            extra_source_dirs: Vec::new(),
            playlist_dir: String::new(),
            internal_root: String::new(),
            sd_root: String::new(),
            musicbee_loved_playlist: String::new(),
            musicbee_rating_threshold: 0.0,
            musicbee_export_playlist: true,
            listenbrainz_enabled: true,
            conflict: default_conflict(),
            dest: default_dest(),
            device_id: String::new(),
            device_playlist: true,
            device_import: true,
            device_kind: None,
            ipod_otg_likes: false,
            always_liked: false,
            zune_root: String::new(),
            zune_key_file: String::new(),
            allow_same_volume: false,
            other_by_cable: false,
        }
    }
}

/// Whether another player is mounted where the active one was last by cable. Two
/// Walkmans have the same volume name, and one that syncs over Wi-Fi stays the
/// active one while another is plugged in. Folders set by hand are taken as set.
fn has_anothers_folders(settings: &walkman::SyncSettings) -> bool {
    let Some(player) = settings.active_profile() else {
        return false;
    };
    if player.wifi_serial.is_empty() || !settings.auto_detect_drives {
        return false;
    }
    let there = [&player.internal_drive, &player.sd_drive];
    if !there.iter().any(|d| !d.is_empty() && storage::isdir(d)) {
        return false;
    }
    let (internal, sd) = walkman::live_serials(&player.internal_drive, &player.sd_drive);
    !player.matches(&internal, &sd)
}

impl LikesConfig {
    /// What the player's folders are checked against before a write.
    fn guard(&self) -> Guard {
        Guard {
            library: [
                self.library().folders(),
                std::slice::from_ref(&self.playlist_dir),
            ]
            .concat(),
            allow_same_volume: self.allow_same_volume,
        }
    }

    /// The library whose songs are liked.
    pub fn library(&self) -> Library {
        let more = self.extra_source_dirs.iter().cloned();
        Library::new(std::iter::once(self.source_dir.clone()).chain(more))
    }

    pub fn load() -> Self {
        Self::of(&walkman::SyncSettings::load())
    }

    /// For the active player of a running app: only that knows a Walkman on
    /// Wi-Fi, as the way to it is not saved.
    pub fn for_player(config: &AppConfig) -> Self {
        Self::of(&config.settings)
    }

    fn of(settings: &walkman::SyncSettings) -> Self {
        let path = paths::data_root().join("likesync.json");
        let mut config = if let Ok(text) = fs::read_to_string(&path) {
            serde_json::from_str(&text).unwrap_or_default()
        } else {
            Self::default()
        };
        if config.source_dir.is_empty() {
            config.source_dir = settings.source_dir.clone();
        }
        if config.playlist_dir.is_empty() {
            config.playlist_dir = settings.playlist_dir.clone();
        }
        config.source_dir = walkman::resolve_library_path(&config.source_dir);
        // a library named here that is another one has no more folders
        let shared = walkman::resolve_library_path(&settings.source_dir);
        if storage::fold_path(&config.source_dir) == storage::fold_path(&shared) {
            let more = settings.extra_source_dirs.iter();
            config.extra_source_dirs = more.map(|d| walkman::resolve_library_path(d)).collect();
        }
        config.playlist_dir = walkman::resolve_library_path(&config.playlist_dir);
        let kind = settings.device_kind();
        config.device_kind = Some(kind);
        match kind {
            PlayerKind::Cinder => {}
            PlayerKind::Android | PlayerKind::Stock | PlayerKind::Ipod => {
                config.device_import = false;
            }
            PlayerKind::Zune => {
                // no files on a Zune: its hearts are read and written over MTP
                config.device_import = false;
                config.device_playlist = false;
                config.zune_root = settings.internal_drive();
                config.zune_key_file = settings.zune_key_file.clone();
            }
        }
        if config.dest.is_empty() || config.dest == "auto" {
            config.dest = settings.dest();
        }
        config.device_id = settings.active_device.clone();
        config.ipod_otg_likes = settings
            .active_profile()
            .is_some_and(|p| p.ipod_on_the_go_likes);
        config.always_liked = settings.active_profile().is_some_and(|p| p.selection.likes);
        config.allow_same_volume = settings
            .active_profile()
            .is_some_and(|p| p.allow_same_volume);
        if let Some(route) = settings.wifi_route() {
            // musicOS reads playlists, and what is above the music folder is out
            // of reach: likes are a playlist, whatever the Walkman has by cable
            config.device_kind = Some(PlayerKind::Stock);
            config.other_by_cable = kind != PlayerKind::Stock;
            config.device_import = false;
            config.internal_root = route.folder(Storage::Internal);
            config.sd_root = route.folder(Storage::Sd);
            let to_sd = route.dest(&settings.dest()) == config.sd_root;
            config.dest = if to_sd { "sd" } else { "internal" }.into();
            return config;
        }
        let (internal, sd) = match has_anothers_folders(settings) {
            true => Default::default(),
            false => (settings.internal_drive(), settings.sd_drive()),
        };
        if config.internal_root.is_empty() {
            config.internal_root = volume::volume_root(&internal);
        }
        if config.sd_root.is_empty() {
            config.sd_root = volume::volume_root(&sd);
        }
        credentials::import_first_run(&config.internal_root, &config.sd_root);
        config
    }

    /// Saves the conflict rule. The rest of what is held here belongs to the
    /// player that is active now, and would be taken for every player's.
    pub fn save_conflict(&self) {
        let path = paths::data_root().join("likesync.json");
        let saved = fs::read_to_string(&path).ok();
        let saved = saved.and_then(|text| serde_json::from_str(&text).ok());
        let mut fields: serde_json::Map<String, serde_json::Value> = saved.unwrap_or_default();
        fields.insert("conflict".into(), self.conflict.clone().into());
        if let Ok(text) = serde_json::to_string_pretty(&fields) {
            let _ = crate::private_file::write(&path, text.as_bytes());
        }
    }

    pub fn device_snapshot_key(&self) -> String {
        match self.memory().as_str() {
            "" => "device".into(),
            id => format!("device:{id}"),
        }
    }

    /// What the likes read on this player are remembered under.
    fn memory(&self) -> String {
        let mut id = self.device_id.clone();
        if self.is_over_wifi() && self.other_by_cable {
            id.push_str(":wifi");
        }
        if self.has_other_card() {
            id.push_str(":other-card");
        }
        id
    }

    fn is_over_wifi(&self) -> bool {
        player::is_address(&self.internal_root) || player::is_address(&self.sd_root)
    }

    /// Whether another SD card is in than the usual one, whose list of likes says
    /// nothing about this one's. Only looked at over Wi-Fi.
    fn has_other_card(&self) -> bool {
        player::has_other_card(&self.sd_root)
    }

    fn kind(&self) -> PlayerKind {
        self.device_kind
            .unwrap_or_else(|| walkman::SyncSettings::load().device_kind())
    }
    fn is_zune(&self) -> bool {
        self.device_kind == Some(PlayerKind::Zune)
    }
    fn is_ipod(&self) -> bool {
        self.device_kind == Some(PlayerKind::Ipod)
    }
    pub fn is_stock(&self) -> bool {
        self.device_kind == Some(PlayerKind::Stock)
    }
}

// ── library index ──────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct Entry {
    pub rel_path: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub track_no: i32,
    /// Which of the library's folders it is in.
    pub folder: usize,
}

/// What a shared [`LibraryIndex`] was built from.
#[derive(Clone, Debug, PartialEq)]
struct IndexKey {
    library: Library,
    generation: u64,
    changed_at: f64,
    file_count: i64,
}

/// One shared [`LibraryIndex`] and the key it was built for.
struct IndexCache(Mutex<Option<(IndexKey, Arc<LibraryIndex>)>>);

impl IndexCache {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// The cached index when `key` matches, else `build()`'s, kept for next
    /// time. The lock is held while building, so two tasks asking at once
    /// build it once.
    fn get(&self, key: IndexKey, build: impl FnOnce() -> LibraryIndex) -> Arc<LibraryIndex> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, index)) = slot.as_ref() {
            if *k == key {
                return Arc::clone(index);
            }
        }
        let index = Arc::new(build());
        *slot = Some((key, Arc::clone(&index)));
        index
    }
}

impl IndexKey {
    fn now(library: &Library) -> Self {
        let (changed_at, file_count) = Catalog::open(None)
            .map(|cat| library.version(&cat))
            .unwrap_or((0.0, 0));
        Self {
            library: library.clone(),
            generation: catalog::library_generation(),
            changed_at,
            file_count,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LibraryIndex {
    pub entries: Vec<Entry>,
    by_key: HashMap<String, usize>,
    by_loose: HashMap<String, usize>,
    by_folder: HashMap<String, usize>,
    /// Artist (tag or folder) without a leading "The", for the last try.
    by_bare: HashMap<String, usize>,
    by_rel: HashMap<String, usize>,
}

/// `artist` (already normalized) without a leading "the ": "The Smashing
/// Pumpkins" and "Smashing Pumpkins" are one artist.
fn drop_the(artist: &str) -> &str {
    artist
        .strip_prefix("the ")
        .map(str::trim_start)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(artist)
}

impl LibraryIndex {
    /// The library's index, shared: built once and reused until the
    /// library's catalog rows change (or another library is asked for). The
    /// plan, Choose music, likes and playlist matching all read the same one.
    pub fn from_catalog(library: &Library) -> Arc<Self> {
        static SHARED: IndexCache = IndexCache::new();
        SHARED.get(IndexKey::now(library), || {
            let mut span = crate::trace::span("likes.library_index_from_catalog");
            let index = Self::from_catalog_inner(library);
            span.rows(index.entries.len());
            index
        })
    }

    fn from_catalog_inner(library: &Library) -> Self {
        let mut index = Self::default();
        let Ok(cat) = Catalog::open(None) else {
            return index;
        };
        for row in library.rows(&cat) {
            let suffix = Path::new(&row.rel)
                .extension()
                .map(|s| format!(".{}", s.to_string_lossy().to_ascii_lowercase()))
                .unwrap_or_default();
            if !storage::AUDIO_EXT.contains(&suffix.as_str()) {
                continue;
            }
            let mut artist = row.artist;
            let mut title = row.title;
            if artist.is_empty() || title.is_empty() {
                let tags = audio_keys::tags_from_filename(&row.rel);
                if artist.is_empty() {
                    artist = tags.best_artist().to_string();
                }
                if title.is_empty() {
                    title = tags.title;
                }
            }
            index.add(Entry {
                rel_path: row.rel,
                artist,
                title,
                album: row.album,
                track_no: row.track_no,
                folder: row.folder,
            });
        }
        index
    }

    /// An index over the given library files (tests, and callers that already hold them).
    pub fn from_entries(entries: Vec<Entry>) -> Self {
        let mut index = Self::default();
        for entry in entries {
            index.add(entry);
        }
        index
    }

    fn add(&mut self, entry: Entry) {
        let key = track_key(&entry.artist, &entry.title);
        let loose = loose_key(&entry.artist, &entry.title);
        let folder = Path::new(&entry.rel_path)
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder_artist = folder.split(" - ").next().unwrap_or(&folder);
        let idx = self.entries.len();
        self.by_key.entry(key).or_insert(idx);
        self.by_loose.entry(loose).or_insert(idx);
        self.by_folder
            .entry(format!(
                "{}{UNIT}{}",
                folder_artist.to_lowercase(),
                norm_title(&entry.title)
            ))
            .or_insert(idx);
        // untagged (the title is the file name): "01 Ecruteak City" is also
        // found as "Ecruteak City" under its folder's artist
        if entry.artist.is_empty() {
            if let Some(bare) = strip_leading_track_no(&entry.title) {
                self.by_folder
                    .entry(format!(
                        "{}{UNIT}{}",
                        folder_artist.to_lowercase(),
                        norm_title(bare)
                    ))
                    .or_insert(idx);
            }
        }
        let bare_title = if entry.artist.is_empty() {
            strip_leading_track_no(&entry.title)
        } else {
            None
        };
        let artists = [
            norm_artist(&entry.artist),
            primary_artist(&entry.artist),
            norm_artist(folder_artist),
        ];
        for artist in artists.iter().filter(|a| !a.is_empty()) {
            for title in std::iter::once(entry.title.as_str()).chain(bare_title) {
                self.by_bare
                    .entry(format!("{}{UNIT}{}", drop_the(artist), norm_title(title)))
                    .or_insert(idx);
            }
        }
        self.by_rel
            .entry(storage::fold_rel(&entry.rel_path))
            .or_insert(idx);
        self.entries.push(entry);
    }

    /// The library files of the liked tracks kept in `state` (as of the last
    /// likes sync), for a player that always takes its liked songs.
    pub fn liked_tracks(&self, state: &State) -> Vec<String> {
        let mut out: Vec<String> = state
            .liked
            .values()
            .filter_map(|m| self.resolve(&m.artist, &m.title))
            .map(|e| e.rel_path.replace('\\', "/"))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn by_rel_path(&self, rel: &str) -> Option<&Entry> {
        self.by_rel
            .get(&storage::fold_rel(rel))
            .and_then(|&i| self.entries.get(i))
    }

    pub fn resolve(&self, artist: &str, title: &str) -> Option<&Entry> {
        let exact = track_key(artist, title);
        if let Some(&i) = self.by_key.get(&exact) {
            return self.entries.get(i);
        }
        let loose = loose_key(artist, title);
        if let Some(&i) = self.by_loose.get(&loose) {
            return self.entries.get(i);
        }
        for cand in artist_candidates(artist) {
            let k = format!("{cand}{UNIT}{}", norm_title(title));
            if let Some(&i) = self.by_key.get(&k).or_else(|| self.by_folder.get(&k)) {
                return self.entries.get(i);
            }
        }
        for cand in artist_candidates(artist) {
            let k = format!("{}{UNIT}{}", drop_the(&cand), norm_title(title));
            if let Some(&i) = self.by_bare.get(&k) {
                return self.entries.get(i);
            }
        }
        None
    }
}

// ── device ─────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct DeviceVolume {
    pub root: String,
    pub label: String,
    android: bool,
    stock: bool,
    ipod: bool,
}

impl DeviceVolume {
    /// Where a library file is on this volume, relative to its music folder:
    /// an iPod stores it under a short `Fnn/NAME` path.
    pub fn device_rel(&self, rel: &str) -> String {
        if self.ipod && crate::ipod::uses_short_names(&self.music_dir()) {
            crate::ipod::short_path(rel)
        } else {
            rel.to_string()
        }
    }
    pub fn music_dir(&self) -> String {
        if player::is_address(&self.root) {
            return self.root.clone();
        }
        let leaf = self
            .root
            .replace('\\', "/")
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
        if leaf.eq_ignore_ascii_case("music") {
            return self.root.clone();
        }
        if self.ipod && !storage::is_remote(&self.root) {
            // RockWheel keeps it in /Music, the others in iPod_Control/Music
            return walkman::ipod_music_path_for(&self.root, "");
        }
        if self.android && !storage::is_remote(&self.root) {
            if let Some(music) = walkman::ipod_music_dir(Path::new(&self.root)) {
                return music.to_string_lossy().into_owned();
            }
        }
        for name in walkman::music_folder_names(self.android) {
            let c = storage::join(&self.root, &[name]);
            if storage::isdir(&c) {
                return c;
            }
        }
        storage::join(&self.root, &[walkman::music_folder_names(self.android)[0]])
    }
    pub fn loved_path(&self) -> String {
        storage::join(&self.root, &[DEVICE_LOVED_TSV])
    }
    pub fn import_path(&self) -> String {
        storage::join(&self.root, &[DEVICE_IMPORT_TSV])
    }
    pub fn liked_playlist_name(&self) -> &'static str {
        if self.stock {
            STOCK_LIKED_PLAYLIST
        } else {
            LIKED_PLAYLIST
        }
    }
    pub fn playlist_path(&self) -> String {
        storage::join(&self.music_dir(), &[self.liked_playlist_name()])
    }
    pub fn present(&self) -> bool {
        !self.root.is_empty() && storage::isdir(&self.root)
    }
    pub fn import_pending(&self) -> bool {
        storage::exists(&self.import_path())
    }
    pub fn import_is_foreign(&self) -> bool {
        if !storage::exists(&self.import_path()) {
            return false;
        }
        let Ok(head) = storage::read_text(&self.import_path()) else {
            return false;
        };
        let head = head[..head.len().min(800)].to_ascii_lowercase();
        if head.contains("likesync") {
            return false;
        }
        head.contains("listen_pull") || head.contains("flint")
    }
}

pub fn volumes(internal_root: &str, sd_root: &str) -> Vec<DeviceVolume> {
    let kind = walkman::SyncSettings::load().device_kind();
    volumes_of(internal_root, sd_root, kind)
}

fn volumes_of(internal_root: &str, sd_root: &str, kind: PlayerKind) -> Vec<DeviceVolume> {
    // An iPod keeps `Music/Liked Songs.m3u8` like an Android Walkman; the
    // iTunesDB sync then lists it as a playlist.
    let android = kind == PlayerKind::Android || kind == PlayerKind::Ipod;
    let stock = kind == PlayerKind::Stock;
    let mut found = Vec::new();
    for (root, label) in [(internal_root, "internal"), (sd_root, "sd")] {
        if !root.is_empty() {
            found.push(DeviceVolume {
                root: root.to_string(),
                label: label.to_string(),
                android,
                stock,
                ipod: kind == PlayerKind::Ipod,
            });
        }
    }
    found
}

fn config_volumes(config: &LikesConfig) -> Vec<DeviceVolume> {
    let volumes = checked_volumes(config).into_iter();
    volumes.map(|(volume, _)| volume).collect()
}

/// The volumes that may be written to. One that may not counts as unplugged:
/// nothing is read from it either, so no like is lost.
fn checked_volumes(config: &LikesConfig) -> Vec<(DeviceVolume, Target)> {
    let kind = config.kind();
    if kind == PlayerKind::Zune {
        return Vec::new();
    }
    let guard = config.guard();
    volumes_of(&config.internal_root, &config.sd_root, kind)
        .into_iter()
        .filter(DeviceVolume::present)
        .filter_map(|v| guard.check_sync(&v.music_dir()).ok().map(|on| (v, on)))
        .collect()
}

/// The files in the music folder of a player, to ask for many of them.
enum SongsOn {
    Folder(String),
    /// A Walkman on Wi-Fi, with the sizes in its list.
    Listed(HashMap<String, u64>),
}

impl SongsOn {
    fn of(music_dir: String) -> Self {
        if !player::is_address(&music_dir) {
            return Self::Folder(music_dir);
        }
        let files = player::walked(&music_dir);
        let files = files.iter();
        Self::Listed(
            files
                .map(|f| (player::same_on_card(&f.rel), f.size))
                .collect(),
        )
    }

    fn has(&self, rel: &str) -> bool {
        match self {
            Self::Folder(dir) => storage::exists(&storage::join(dir, &[rel])),
            Self::Listed(files) => files.contains_key(&player::same_on_card(rel)),
        }
    }

    fn size(&self, rel: &str) -> Option<u64> {
        match self {
            Self::Folder(dir) => {
                let path = storage::join(dir, &[rel]);
                match storage::local_file(&path) {
                    Some(file) => Some(fs::metadata(file).ok()?.len()),
                    // told apart by name only
                    None => storage::exists(&path).then_some(0),
                }
            }
            Self::Listed(files) => files.get(&player::same_on_card(rel)).copied(),
        }
    }
}

/// Which file this is, of those that hold a song on a Walkman: another number
/// when a sync puts another file there, as a like stays with the file it was
/// given to. `None` when it is not there.
fn walkman_file(on: &SongsOn, rel: &str) -> Option<u32> {
    let size = on.size(rel)?;
    let name = fnv(0x811c_9dc5, storage::fold_rel(rel).as_bytes());
    Some(fnv(name, &size.to_le_bytes()))
}

/// The files on a Walkman of these songs, given as like key and library file.
fn walkman_files<'a>(
    vols: &[DeviceVolume],
    songs: impl Iterator<Item = (&'a String, &'a Entry)>,
) -> SongFiles {
    let dirs: Vec<SongsOn> = vols.iter().map(|v| SongsOn::of(v.music_dir())).collect();
    let mut out = SongFiles::new();
    for (key, entry) in songs {
        let files: Vec<u32> = dirs
            .iter()
            .filter_map(|dir| walkman_file(dir, &entry.rel_path))
            .collect();
        if !files.is_empty() {
            out.insert(key.clone(), files);
        }
    }
    out
}

/// The songs Cinder lists as liked, if it has a list on this volume.
fn read_loved(volume: &DeviceVolume) -> std::io::Result<Option<BTreeMap<String, TrackMeta>>> {
    let mut result = BTreeMap::new();
    for candidate in [
        volume.loved_path(),
        storage::join(&volume.music_dir(), &[DEVICE_LOVED_TSV]),
    ] {
        if !storage::exists(&candidate) {
            continue;
        }
        let body = storage::read_text(&candidate)?;
        for line in body.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.splitn(2, '\t');
            let Some(artist) = parts.next() else { continue };
            let Some(title) = parts.next() else { continue };
            let artist = artist.trim();
            let title = title.trim();
            if !artist.is_empty() && !title.is_empty() {
                result.insert(
                    track_key(artist, title),
                    TrackMeta {
                        artist: artist.to_string(),
                        title: title.to_string(),
                        when: 0,
                    },
                );
            }
        }
        return Ok(Some(result));
    }
    Ok(None)
}

/// [`read_loved`] of every volume. `None` when none has a list, or one cannot be
/// read: that says nothing about what was unliked.
fn read_all_loved(vols: &[DeviceVolume]) -> Option<BTreeMap<String, TrackMeta>> {
    let lists: std::io::Result<Vec<_>> = vols
        .iter()
        .filter(|v| v.present())
        .map(read_loved)
        .collect();
    lists
        .ok()?
        .into_iter()
        .flatten()
        .reduce(|mut all, mut one| {
            all.append(&mut one);
            all
        })
}

fn write_import(on: &Target, volume: &DeviceVolume, tracks: &[TrackMeta], dry_run: bool) -> usize {
    if dry_run {
        return tracks.len();
    }
    let mut body = IMPORT_HEADER.to_string();
    for track in tracks {
        body.push_str(&track.artist);
        body.push('\t');
        body.push_str(&track.title);
        body.push('\n');
    }
    let _ = on.write_text(&volume.import_path(), &body);
    tracks.len()
}

/// Writes the liked songs' playlist, and gives the paths in it.
fn write_device_playlist(
    on: &Target,
    volume: &DeviceVolume,
    rel_paths: &[String],
) -> std::io::Result<Vec<String>> {
    let over_wifi = player::is_address(&volume.root);
    let mut body = String::from("#EXTM3U\n");
    for path in rel_paths {
        body.push_str(&match over_wifi {
            // musicOS finds a song by its path letter for letter
            true => player::spelled_there(&volume.root, path),
            false => path.replace('\\', "/"),
        });
        body.push('\n');
    }
    let path = volume.playlist_path();
    let same = || storage::read_text(&path).is_ok_and(|there| there == body);
    if !(over_wifi && storage::exists(&path) && same()) {
        on.write_text(&path, &body)?;
    }
    // musicOS shows no `.m3u8`, and there it may be another program's
    if volume.stock && !over_wifi {
        let sibling = storage::join(&volume.music_dir(), &[LIKED_PLAYLIST]);
        if storage::fold_path(&sibling) != storage::fold_path(&volume.playlist_path()) {
            let _ = on.remove(&sibling);
        }
    }
    Ok(m3u_track_paths(&body))
}

fn stock_playlist_key(device_id: &str, label: &str) -> String {
    let id = if device_id.is_empty() {
        "device"
    } else {
        device_id
    };
    format!("stock:{id}:{label}")
}

/// Where musicOS has the music folders of a Walkman. Its own service, for web
/// pages and assistants, saves a playlist with these in front of each song; the
/// last two are its names for them.
const MUSICOS_FOLDERS: [&str; 4] = [
    "/contents/Music/",
    "/contents_ext/MUSIC/",
    "/internal/",
    "/sd/",
];

/// A line of a playlist, from the music folder on. One that still begins with a
/// `/` is in a folder that is not known.
fn from_music_folder(line: &str) -> &str {
    let within = |folder: &str| {
        let start = line.get(..folder.len());
        start.is_some_and(|s| s.eq_ignore_ascii_case(folder))
    };
    let folder = MUSICOS_FOLDERS.iter().find(|f| within(f));
    let rel = folder.map_or(line, |f| &line[f.len()..]);
    rel.strip_prefix("./").unwrap_or(rel)
}

fn m3u_track_paths(text: &str) -> Vec<String> {
    let mut paths: Vec<String> = text
        .lines()
        .map(|line| line.trim().trim_matches('"'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| names::in_library(from_music_folder(&line.replace('\\', "/"))))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

struct StockRead {
    tracks: BTreeMap<String, TrackMeta>,
    /// The text of each list on Wi-Fi.
    lists: BTreeMap<String, String>,
    matched_last_write: bool,
    /// Some lines are in a folder that is not known, so that a song which seems
    /// to be missing may be one of them.
    unknown_folder: bool,
}

/// Which likes the lines of a Walkman's list stand for.
struct ListedSongs<'a> {
    index: &'a LibraryIndex,
    /// The likes there were, by their file: a like can have another name than the
    /// file's own tags give it, and must not come back as a second one.
    liked: HashMap<String, BTreeMap<String, TrackMeta>>,
    /// The library's files as a card tells them apart. A Walkman may still have
    /// "émile" for the library's "Émile".
    on_card: HashMap<String, &'a Entry>,
}

impl<'a> ListedSongs<'a> {
    fn of(config: &LikesConfig, index: &'a LibraryIndex, state: &State) -> Self {
        let mut liked: HashMap<String, BTreeMap<String, TrackMeta>> = HashMap::new();
        let before = state.snapshot(&config.device_snapshot_key()).keys;
        for (key, meta) in before.iter().chain(&state.liked) {
            if let Some(entry) = index.resolve(&meta.artist, &meta.title) {
                let of_file = liked.entry(storage::fold_rel(&entry.rel_path));
                of_file.or_default().insert(key.clone(), meta.clone());
            }
        }
        let entries = index.entries.iter();
        let on_card = entries.map(|e| (player::same_on_card(&e.rel_path), e));
        Self {
            index,
            liked,
            on_card: on_card.collect(),
        }
    }

    fn named(&self, rel: &str) -> BTreeMap<String, TrackMeta> {
        let same = || self.on_card.get(&player::same_on_card(rel)).copied();
        let Some(entry) = self.index.by_rel_path(rel).or_else(same) else {
            return BTreeMap::new();
        };
        if let Some(liked) = self.liked.get(&storage::fold_rel(&entry.rel_path)) {
            return liked.clone();
        }
        let meta = TrackMeta {
            artist: entry.artist.clone(),
            title: entry.title.clone(),
            when: 0,
        };
        BTreeMap::from([(track_key(&meta.artist, &meta.title), meta)])
    }
}

/// Sees which SD card is in a Walkman on Wi-Fi that was just listed: the likes of
/// each card are remembered apart.
fn see_card(music_dir: &str) {
    if let Ok(catalog) = Catalog::open(None) {
        catalog.tell_cards_apart(crate::catalog::KIND_SD, music_dir);
    }
}

/// Reads a stock Walkman's likes as they are now. Over Wi-Fi its files are listed
/// first, or a list made a short while ago is used again.
fn read_stock_now(
    config: &LikesConfig,
    vols: &[DeviceVolume],
    index: &LibraryIndex,
    state: &State,
) -> std::io::Result<Option<StockRead>> {
    let folders = vols.iter().map(DeviceVolume::music_dir);
    let folders: Vec<String> = folders.filter(|d| player::is_address(d)).collect();
    let mut old = Vec::new();
    for folder in &folders {
        match player::listed(folder)? {
            true => see_card(folder),
            false => old.push(folder),
        }
    }
    let read = read_stock_likes(config, vols, index, state)?;
    let Some(now) = read.as_ref().filter(|_| !old.is_empty()) else {
        return Ok(read);
    };
    // a song that is off the list was unliked only if its file is still there,
    // and an older list does not tell
    let before = state.snapshot(&config.device_snapshot_key()).keys;
    let gone = before
        .iter()
        .filter(|(key, _)| !now.tracks.contains_key(*key));
    let gone = gone.filter_map(|(_, m)| index.resolve(&m.artist, &m.title));
    let gone: Vec<String> = gone.map(|entry| entry.rel_path.clone()).collect();
    for folder in &old {
        // many take longer to ask for than the whole list
        if gone.len() > 50 || !player::are_as_listed(folder, &gone)? {
            for folder in old {
                player::walk(folder)?;
                see_card(folder);
            }
            return read_stock_likes(config, vols, index, state);
        }
    }
    Ok(read)
}

/// Whether the list on a Walkman is still the one that was read for `view`. Over
/// Wi-Fi it can be used, and its list changed, until the moment of writing.
fn is_as_read(volume: &DeviceVolume, view: Option<&SourceView>) -> std::io::Result<bool> {
    if !player::is_address(&volume.root) {
        return Ok(true);
    }
    let now = match storage::read_text(&volume.playlist_path()) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok(now.as_ref() == view.and_then(|v| v.lists.get(&volume.root)))
}

fn read_stock_likes(
    config: &LikesConfig,
    vols: &[DeviceVolume],
    index: &LibraryIndex,
    state: &State,
) -> std::io::Result<Option<StockRead>> {
    let mut saw = false;
    let mut all_match = true;
    let mut unknown_folder = false;
    let mut resolved = BTreeMap::new();
    let mut lists = BTreeMap::new();
    let listed = ListedSongs::of(config, index, state);
    for volume in vols {
        let path = volume.playlist_path();
        // over Wi-Fi it may be newer than the list of files: the player is asked
        if !player::is_address(&path) && !storage::exists(&path) {
            continue;
        }
        let text = match storage::read_text(&path) {
            Ok(text) => text,
            // it went away: what it lists is not known, so it must not be written
            Err(e) if player::is_address(&path) && e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e)
            }
            Err(_) => continue,
        };
        saw = true;
        let paths = m3u_track_paths(&text);
        if player::is_address(&path) {
            lists.insert(volume.root.clone(), text);
        }
        let stored = state
            .stock_playlist_paths
            .get(&stock_playlist_key(&config.memory(), &volume.label));
        if stored.map(Vec::as_slice) != Some(paths.as_slice()) {
            all_match = false;
        }
        for rel in &paths {
            unknown_folder |= rel.starts_with('/');
            resolved.extend(listed.named(rel));
        }
    }
    if !saw {
        return Ok(None);
    }
    let snap_name = config.device_snapshot_key();
    if all_match && state.snapshots.contains_key(&snap_name) {
        return Ok(Some(StockRead {
            tracks: state.snapshot(&snap_name).keys,
            lists,
            matched_last_write: true,
            unknown_folder,
        }));
    }
    Ok(Some(StockRead {
        tracks: resolved,
        lists,
        matched_last_write: false,
        unknown_folder,
    }))
}

/// Like-list key and name for each tagged iPod track. A track whose exact key is
/// not in `known` but whose primary-artist key is takes that known key, so the
/// iPod and the other sources name a song the same way.
fn ipod_keys(
    tracks: &[crate::ipod::ratings::Rated],
    known: &BTreeMap<String, TrackMeta>,
) -> HashMap<u32, (String, TrackMeta)> {
    let loose: HashMap<String, &String> = known
        .iter()
        .map(|(k, m)| (loose_key(&m.artist, &m.title), k))
        .collect();
    let mut out = HashMap::new();
    for t in tracks {
        let Some(tg) = &t.row.tags else { continue };
        let artist = if tg.artist.trim().is_empty() {
            &tg.album_artist
        } else {
            &tg.artist
        };
        if artist.trim().is_empty() || tg.title.trim().is_empty() {
            continue;
        }
        let mut key = track_key(artist, &tg.title);
        if !known.contains_key(&key) {
            if let Some(k) = loose.get(&loose_key(artist, &tg.title)) {
                key = (*k).clone();
            }
        }
        let meta = TrackMeta {
            artist: artist.trim().to_string(),
            title: tg.title.trim().to_string(),
            when: 0,
        };
        out.insert(t.row.id, (key, meta));
    }
    out
}

/// The files of each song in `keys`, of the tracks that are `wanted`.
fn song_files(
    tracks: &[crate::ipod::ratings::Rated],
    keys: &HashMap<u32, (String, TrackMeta)>,
    wanted: impl Fn(&crate::ipod::ratings::Rated) -> bool,
) -> SongFiles {
    let mut out = SongFiles::new();
    for t in tracks.iter().filter(|t| wanted(t)) {
        if let Some((key, _)) = keys.get(&t.row.id) {
            out.entry(key.clone()).or_default().push(t.file);
        }
    }
    out
}

/// Zune tracks by handle: their like key (matched loosely to a known like, as
/// for the iPod), artist and title, and rating. Podcasts are left out.
fn zune_keys(
    tracks: &[crate::zune::track::DeviceTrack],
    known: &BTreeMap<String, TrackMeta>,
) -> HashMap<u32, (String, TrackMeta, u8)> {
    let loose: HashMap<String, &String> = known
        .iter()
        .map(|(k, m)| (loose_key(&m.artist, &m.title), k))
        .collect();
    let mut out = HashMap::new();
    for t in tracks.iter().filter(|t| !t.podcast) {
        let artist = if t.artist.trim().is_empty() {
            &t.album_artist
        } else {
            &t.artist
        };
        if artist.trim().is_empty() || t.title.trim().is_empty() {
            continue;
        }
        let mut key = track_key(artist, &t.title);
        if !known.contains_key(&key) {
            if let Some(k) = loose.get(&loose_key(artist, &t.title)) {
                key = (*k).clone();
            }
        }
        let meta = TrackMeta {
            artist: artist.trim().to_string(),
            title: t.title.trim().to_string(),
            when: 0,
        };
        out.insert(t.handle, (key, meta, t.rating));
    }
    out
}

/// What the Zune's ratings should become: a heart on each liked track (never
/// over a broken heart), and none on a hearted track no longer liked. Also
/// how many liked tracks keep a broken heart.
fn zune_heart_changes(
    keys: &HashMap<u32, (String, TrackMeta, u8)>,
    desired: &BTreeMap<String, TrackMeta>,
) -> (Vec<(u32, u8)>, usize) {
    use crate::zune::stats::{BROKEN_HEART, HEART};
    let mut changes = Vec::new();
    let mut kept_broken = 0;
    for (&handle, (key, _, rating)) in keys {
        let liked = desired.contains_key(key);
        match (*rating, liked) {
            (BROKEN_HEART, true) => kept_broken += 1,
            (HEART, false) => changes.push((handle, 0)),
            (r, true) if r != HEART => changes.push((handle, HEART)),
            _ => {}
        }
    }
    changes.sort();
    (changes, kept_broken)
}

/// Zune: hearts on the liked tracks, set over MTP. Returns the keys hearted
/// afterwards, for the device snapshot.
fn write_zune_hearts(
    config: &LikesConfig,
    plan: &Plan,
    dry_run: bool,
    result: &mut ApplyResult,
) -> Option<BTreeMap<String, TrackMeta>> {
    use crate::zune::stats::{self, HEART};
    let tracks = match stats::read_tracks(&config.zune_root) {
        Ok(t) => t,
        Err(e) => {
            result.log(format!("Zune hearts: {e}"));
            return None;
        }
    };
    let keys = zune_keys(&tracks, &plan.desired);
    let (changes, kept_broken) = zune_heart_changes(&keys, &plan.desired);
    let (add, clear) = (
        changes.iter().filter(|c| c.1 == HEART).count(),
        changes.iter().filter(|c| c.1 == 0).count(),
    );
    if kept_broken > 0 {
        result.log(format!(
            "Zune: {kept_broken} liked track(s) keep the broken heart you gave them"
        ));
    }
    if dry_run {
        result.log(format!(
            "Zune: {add} track(s) would get a heart, {clear} would lose one"
        ));
        return None;
    }
    let set = config
        .guard()
        .check(&config.zune_root)
        .and_then(|on| stats::set_ratings(&on, &config.zune_key_file, &changes));
    let done = match set {
        Ok(n) => {
            result.log(format!("Zune: {add} heart(s) set, {clear} taken off"));
            n
        }
        Err(e) => {
            result.log(format!("Zune hearts not written: {e}"));
            0
        }
    };
    // what is hearted now: the changes made, on top of what was there
    let set: HashMap<u32, u8> = changes.into_iter().take(done).collect();
    Some(
        keys.iter()
            .filter(|(h, (_, _, r))| set.get(h).copied().unwrap_or(*r) == HEART)
            .map(|(_, (k, m, _))| (k.clone(), m.clone()))
            .collect(),
    )
}

/// iPod: queue 5-star ratings for the liked tracks (applied by the next iTunesDB
/// write). Returns the keys at 5 stars afterwards, for the device snapshot.
fn write_ipod_ratings(
    on: &Target,
    otg_likes: bool,
    plan: &Plan,
    dry_run: bool,
    result: &mut ApplyResult,
) -> Option<(BTreeMap<String, TrackMeta>, SongFiles)> {
    use crate::ipod::ratings;
    let root = &on.root();
    let tracks = match ratings::read(root, otg_likes) {
        Ok(t) => t,
        Err(e) => {
            result.log(format!("iPod ratings: {e}"));
            return None;
        }
    };
    let keys = ipod_keys(&tracks, &plan.desired);
    let liked: HashSet<u32> = keys
        .iter()
        .filter(|(_, (k, _))| plan.desired.contains_key(k))
        .map(|(id, _)| *id)
        .collect();
    if dry_run {
        let raise = tracks
            .iter()
            .filter(|t| liked.contains(&t.row.id) && t.rating < ratings::LIKED)
            .count();
        result.log(format!("iPod: {raise} track(s) would be set to 5 stars"));
        return None;
    }
    match ratings::queue_likes(on, &liked, otg_likes) {
        Ok(w) => {
            result.log(format!(
                "iPod: {} track(s) set to 5 stars, {} put back to their earlier rating ({})",
                w.liked,
                w.restored,
                if w.written_now {
                    "written to RockWheel's library now"
                } else {
                    "on the next iTunesDB write"
                }
            ));
            if !w.kept.is_empty() {
                result.log(format!(
                    "iPod: {} track(s) unliked elsewhere keep the 5 stars you gave them on the iPod",
                    w.kept.len()
                ));
            }
            let songs = w
                .five_star
                .iter()
                .filter_map(|id| keys.get(id).cloned())
                .collect();
            let files = song_files(&tracks, &keys, |t| w.five_star.contains(&t.row.id));
            Some((songs, files))
        }
        Err(e) => {
            result.log(format!("iPod ratings not written: {e}"));
            None
        }
    }
}

fn remove_playlist(on: &Target, volume: &DeviceVolume, dry_run: bool) -> bool {
    if !storage::exists(&volume.playlist_path()) {
        return false;
    }
    if !dry_run {
        return on.remove(&volume.playlist_path()).is_ok();
    }
    true
}

// ── MusicBee ───────────────────────────────────────────────────

// MusicBee likes are read on Windows only.
#[cfg(windows)]
fn find_loved_playlist(playlist_dir: &str) -> String {
    let Ok(read) = fs::read_dir(playlist_dir) else {
        return String::new();
    };
    let wanted = [
        "loved",
        "love",
        "liked",
        "likes",
        "favourite",
        "favorite",
        "hearts",
    ];
    for entry in read.flatten() {
        let path = entry.path();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "m3u" | "m3u8") && wanted.contains(&stem.as_str()) {
            return path.to_string_lossy().into_owned();
        }
    }
    String::new()
}

#[cfg(any(windows, test))]
fn read_loved_playlist(
    path: &str,
    library: &Library,
    index: &LibraryIndex,
) -> BTreeMap<String, TrackMeta> {
    let Ok(body) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let playlist_dir = Path::new(path).parent().unwrap_or(Path::new("."));
    let mut loved = BTreeMap::new();
    for raw in body.lines() {
        let line = raw.trim().trim_matches('"');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let candidate = PathBuf::from(line.replace('\\', std::path::MAIN_SEPARATOR_STR));
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            playlist_dir.join(&candidate)
        };
        let resolved = without_dots(&resolved);
        let mut folders = library.folders().iter();
        if let Some(rel) = folders.find_map(|f| resolved.strip_prefix(f).ok()) {
            let rel_s = rel.to_string_lossy();
            if let Some(entry) = index
                .entries
                .iter()
                .find(|e| storage::fold_rel(&e.rel_path) == storage::fold_rel(&rel_s))
            {
                loved.insert(
                    track_key(&entry.artist, &entry.title),
                    TrackMeta {
                        artist: entry.artist.clone(),
                        title: entry.title.clone(),
                        when: 0,
                    },
                );
            }
        }
    }
    loved
}

/// `path` with each `..` taken with the folder before it.
#[cfg(any(windows, test))]
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}

fn write_musicbee_playlist(
    path: &Path,
    entries: &[&Entry],
    library: &Library,
    dry_run: bool,
) -> std::io::Result<()> {
    if dry_run {
        return Ok(());
    }
    let _span = crate::trace::span("likes.write_musicbee_playlist");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // the library folders as seen from the playlist's, worked out once: asking
    // about each track is slow when the library is on a network share
    let seen = |folder: &String| {
        let seen = path.parent().and_then(|p| seen_from(p, Path::new(folder)));
        seen.unwrap_or_else(|| PathBuf::from(folder))
    };
    let bases: Vec<PathBuf> = library.folders().iter().map(seen).collect();
    let mut lines = vec!["#EXTM3U".to_string()];
    for entry in entries {
        let Some(base) = bases.get(entry.folder) else {
            continue;
        };
        let track = base.join(&entry.rel_path);
        lines.push(track.to_string_lossy().replace('/', "\\"));
    }
    // replaced, not written over: on a network share the end of a longer list
    // stayed behind a shorter one
    crate::util::atomic::write(path, (lines.join("\n") + "\n").as_bytes())
}

/// The way from folder `dir` to `library`, when one of them holds the other. A
/// list written so also works where the share has another name.
fn seen_from(dir: &Path, library: &Path) -> Option<PathBuf> {
    let dir = dir.canonicalize().ok()?;
    let library = library.canonicalize().ok()?;
    if let Ok(up) = dir.strip_prefix(&library) {
        return Some(up.components().map(|_| "..").collect());
    }
    library.strip_prefix(&dir).ok().map(Path::to_path_buf)
}

// ── engine ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct SourceView {
    pub name: String,
    pub available: bool,
    pub tracks: BTreeMap<String, TrackMeta>,
    pub note: String,
    pub additive_only: bool,
    /// A Zune: the handle of each liked-key track on it now. Only a key whose
    /// track has the handle it had when it was last seen hearted
    /// (`State::zune_handles`) can count as un-hearted: a track deleted or
    /// sent again (a new object, no rating) is not one you took the heart off.
    pub handles: Option<BTreeMap<String, u32>>,
    /// An iPod: the files of every song on it, liked or not. A Walkman: those of
    /// the songs that were liked on it and are not now. A song only counts as
    /// unliked there when a file that was liked (`State::liked_files`) is still
    /// on it: you did not unlike a file a sync took off, or another copy it put
    /// in its place.
    pub files: Option<SongFiles>,
    /// The player could not be read, so nothing is known of its likes and nothing
    /// may be written over them.
    pub unread: bool,
    /// The lists of likes that were read over Wi-Fi, by their volume. One that is
    /// another by the time of writing was changed on the Walkman meanwhile.
    pub lists: BTreeMap<String, String>,
    /// The list was the one last written (`State::stock_playlist_paths`), so the
    /// snapshot was taken for what is on it.
    pub matched_last_write: bool,
}

impl SourceView {
    pub fn count(&self) -> usize {
        self.tracks.len()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SinkPlan {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub enabled: bool,
    pub note: String,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub desired: BTreeMap<String, TrackMeta>,
    pub views: BTreeMap<String, SourceView>,
    pub sinks: BTreeMap<String, SinkPlan>,
    pub matched: BTreeMap<String, Entry>,
    pub unmatched: Vec<String>,
    pub playlist: BTreeMap<String, Vec<String>>,
    pub off_device: Vec<String>,
    pub first_run: bool,
    pub notes: Vec<String>,
    pub conflicts: Vec<String>,
}

impl Plan {
    pub fn label(&self, key: &str) -> String {
        if let Some(meta) = self.desired.get(key) {
            return format!("{} — {}", meta.artist, meta.title);
        }
        let (a, t) = split_key(key);
        format!("{a} — {t}")
    }

    /// The likes whose songs are in a list of these paths.
    fn listed_from(&self, rel_paths: &[String]) -> BTreeMap<String, TrackMeta> {
        let paths: HashSet<&String> = rel_paths.iter().collect();
        let here = |key: &String| {
            let entry = self.matched.get(key);
            entry.is_some_and(|e| paths.contains(&e.rel_path))
        };
        let likes = self.desired.iter().filter(|(key, _)| here(key));
        likes.map(|(k, m)| (k.clone(), m.clone())).collect()
    }
}

impl Plan {
    /// One library track per album with a like to write, in plan order: the
    /// device's new likes, else every sink's (for the likes ferry's covers).
    pub fn liked_albums(&self, max: usize) -> Vec<String> {
        let device: Vec<&String> = self
            .sinks
            .get("device")
            .map(|s| s.add.iter().collect())
            .unwrap_or_default();
        let keys: Vec<&String> = if device.is_empty() {
            self.sinks.values().flat_map(|s| s.add.iter()).collect()
        } else {
            device
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for key in keys {
            let Some(entry) = self.matched.get(key) else {
                continue;
            };
            let rel = entry.rel_path.replace('\\', "/");
            let album = rel
                .rsplit_once('/')
                .map(|(dir, _)| dir)
                .unwrap_or("")
                .to_string();
            if seen.insert(album) {
                out.push(rel);
                if out.len() >= max {
                    break;
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct ApplyResult {
    pub loved: u32,
    pub unloved: u32,
    /// Likes ListenBrainz has no recording for: found now, or waiting since
    /// an earlier try (`State::unmatched`).
    pub unmatched: u32,
    /// Likes not sent to ListenBrainz for want of an artist.
    pub no_artist: u32,
    pub listenbrainz_failed: Vec<(String, String)>,
    pub logs: Vec<String>,
}

impl ApplyResult {
    pub fn log(&mut self, m: impl Into<String>) {
        self.logs.push(m.into());
    }
}

/// The files on a Walkman of the songs that were liked on it at the last likes
/// sync and are not in `liked` now.
fn no_longer_liked(
    config: &LikesConfig,
    vols: &[DeviceVolume],
    index: &LibraryIndex,
    state: &State,
    liked: &BTreeMap<String, TrackMeta>,
) -> SongFiles {
    let before = state.snapshot(&config.device_snapshot_key()).keys;
    let gone = before.iter().filter(|(key, _)| !liked.contains_key(*key));
    walkman_files(
        vols,
        gone.filter_map(|(key, m)| Some((key, index.resolve(&m.artist, &m.title)?))),
    )
}

pub fn gather(
    config: &LikesConfig,
    index: &LibraryIndex,
    state: &State,
) -> BTreeMap<String, SourceView> {
    let _span = crate::trace::span("likes.gather");
    let mut views: BTreeMap<String, SourceView> = SOURCES
        .iter()
        .map(|n| {
            (
                (*n).to_string(),
                SourceView {
                    name: (*n).to_string(),
                    ..SourceView::default()
                },
            )
        })
        .collect();

    let vols = config_volumes(config);
    if config.is_zune() {
        let view = views.get_mut("device").unwrap();
        match crate::zune::stats::read_tracks(&config.zune_root) {
            Ok(tracks) => {
                view.available = true;
                let keys = zune_keys(&tracks, &state.liked);
                view.handles = Some(keys.iter().map(|(h, (k, _, _))| (k.clone(), *h)).collect());
                view.tracks = keys
                    .into_values()
                    .filter(|(_, _, rating)| *rating == crate::zune::stats::HEART)
                    .map(|(k, m, _)| (k, m))
                    .collect();
                view.note = "hearts".into();
            }
            Err(e) => view.note = e.to_string(),
        }
    } else if !vols.is_empty() && config.device_import {
        let view = views.get_mut("device").unwrap();
        view.available = true;
        let loved = read_all_loved(&vols);
        let no_list = loved.is_none();
        view.tracks = loved.unwrap_or_default();
        view.files = Some(no_longer_liked(config, &vols, index, state, &view.tracks));
        if vols.iter().any(|v| v.import_is_foreign()) {
            view.additive_only = true;
            view.note = "foreign liked import — additive only".into();
        } else if vols.iter().any(|v| v.import_pending()) {
            view.additive_only = true;
            view.note = "import still pending on the device".into();
        } else if no_list {
            view.additive_only = true;
            view.note = "no list of likes to read on the device".into();
        } else {
            view.note = crate::util::format::plural(vols.len(), "volume");
        }
    } else if !vols.is_empty() && config.is_stock() {
        let view = views.get_mut("device").unwrap();
        match read_stock_now(config, &vols, index, state) {
            Err(e) => {
                view.unread = true;
                view.note = e.to_string();
            }
            Ok(None) => view.note = "no Liked Songs.m3u".into(),
            Ok(Some(read)) => {
                view.available = true;
                view.additive_only = config.has_other_card() || read.unknown_folder;
                view.files = Some(no_longer_liked(config, &vols, index, state, &read.tracks));
                view.tracks = read.tracks;
                view.lists = read.lists;
                view.matched_last_write = read.matched_last_write;
                view.note = if read.unknown_folder {
                    "Liked Songs.m3u has unknown folders — additive only".into()
                } else if read.matched_last_write {
                    "playlist matches last write".into()
                } else {
                    "Liked Songs.m3u".into()
                };
            }
        }
    } else if !vols.is_empty() && config.is_ipod() {
        let view = views.get_mut("device").unwrap();
        match crate::ipod::ratings::read(Path::new(&vols[0].root), config.ipod_otg_likes) {
            Ok(tracks) => {
                let five_star: HashSet<u32> = tracks
                    .iter()
                    .filter(|t| t.rating >= crate::ipod::ratings::LIKED)
                    .map(|t| t.row.id)
                    .collect();
                view.available = true;
                let keys = ipod_keys(&tracks, &state.liked);
                view.files = Some(song_files(&tracks, &keys, |_| true));
                view.tracks = keys
                    .into_iter()
                    .filter(|(id, _)| five_star.contains(id))
                    .map(|(_, km)| km)
                    .collect();
                view.note = "5-star ratings".into();
            }
            Err(e) => view.note = e.to_string(),
        }
    } else if !vols.is_empty() {
        views.get_mut("device").unwrap().note = "playlist only".into();
    } else {
        views.get_mut("device").unwrap().note = "no Walkman volume found".into();
    }

    let view = views.get_mut("listenbrainz").unwrap();
    view.note = if config.listenbrainz_enabled {
        "no token — set it in Settings".into()
    } else {
        "disabled in settings".into()
    };

    let view = views.get_mut("musicbee").unwrap();
    #[cfg(windows)]
    {
        let playlist_path = if config.musicbee_loved_playlist.is_empty() {
            find_loved_playlist(&config.playlist_dir)
        } else {
            config.musicbee_loved_playlist.clone()
        };
        if !playlist_path.is_empty() && Path::new(&playlist_path).is_file() {
            view.tracks = read_loved_playlist(&playlist_path, &config.library(), index);
            view.available = true;
            view.note = Path::new(&playlist_path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
        } else {
            view.note = "no loved playlist".into();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = index;
        view.note = "MusicBee is Windows-only".into();
    }
    views
}

pub fn build_plan(
    config: &LikesConfig,
    index: &LibraryIndex,
    views: BTreeMap<String, SourceView>,
    state: &State,
) -> Plan {
    let _span = crate::trace::span("likes.build_plan");
    let mut plan = Plan {
        views,
        first_run: state.first_run(),
        ..Plan::default()
    };
    let mut added_by: HashMap<String, HashSet<String>> = HashMap::new();
    let mut removed_by: HashMap<String, HashSet<String>> = HashMap::new();
    for (name, view) in &plan.views {
        if !view.available {
            continue;
        }
        let snap_name = if name == "device" {
            config.device_snapshot_key()
        } else {
            name.clone()
        };
        let previous = state.snapshot(&snap_name);
        let seen_before = !previous.keys.is_empty() || state.snapshots.contains_key(&snap_name);
        for key in view.tracks.keys() {
            if !seen_before || !previous.keys.contains_key(key) {
                added_by
                    .entry(key.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }
        // a Zune: only a heart taken off the same object it was on
        let same_object = |key: &str| match &view.handles {
            None => true,
            Some(now) => state
                .zune_handles
                .get(&snap_name)
                .and_then(|then| then.get(key))
                .is_some_and(|h| now.get(key) == Some(h)),
        };
        // an iPod or a Walkman: only a file that was liked, and is still there
        let same_file = |key: &str| match &view.files {
            None => true,
            Some(now) => state
                .liked_files
                .get(&snap_name)
                .and_then(|then| then.get(key))
                .zip(now.get(key))
                .is_some_and(|(then, now)| then.iter().any(|f| now.contains(f))),
        };
        if seen_before && !view.additive_only {
            for key in previous.keys.keys() {
                if !view.tracks.contains_key(key) && same_object(key) && same_file(key) {
                    removed_by
                        .entry(key.clone())
                        .or_default()
                        .insert(name.clone());
                }
            }
        }
    }
    let mut desired = state.liked.clone();
    if desired.is_empty() {
        for name in SOURCES {
            if let Some(view) = plan.views.get(name) {
                if view.available {
                    for (key, meta) in &view.tracks {
                        desired.entry(key.clone()).or_insert_with(|| meta.clone());
                    }
                }
            }
        }
    }
    let mut conflicts = Vec::new();
    let all_keys: HashSet<String> = added_by.keys().chain(removed_by.keys()).cloned().collect();
    for key in all_keys {
        let adders = added_by.get(&key).cloned().unwrap_or_default();
        let mut removers = removed_by.get(&key).cloned().unwrap_or_default();
        if !adders.is_empty() && !removers.is_empty() {
            conflicts.push(key.clone());
            if config.conflict != "latest" {
                removers.clear();
            }
        }
        if !adders.is_empty() && removers.is_empty() {
            let meta = meta_for(&key, &plan.views, &adders);
            desired.entry(key).or_insert(meta);
        } else if !removers.is_empty() {
            desired.remove(&key);
        }
    }
    plan.desired = desired;
    plan.conflicts = conflicts;
    for name in SOURCES {
        let view = plan.views.get(name).cloned().unwrap_or_default();
        let mut sink = SinkPlan {
            enabled: view.available,
            note: view.note.clone(),
            ..SinkPlan::default()
        };
        if view.available {
            sink.add = plan
                .desired
                .keys()
                .filter(|k| !view.tracks.contains_key(*k))
                .cloned()
                .collect();
            sink.remove = view
                .tracks
                .keys()
                .filter(|k| !plan.desired.contains_key(*k))
                .cloned()
                .collect();
        }
        plan.sinks.insert(name.to_string(), sink);
    }
    if !config.listenbrainz_enabled {
        if let Some(s) = plan.sinks.get_mut("listenbrainz") {
            s.enabled = false;
        }
    }
    if !config.musicbee_export_playlist {
        if let Some(s) = plan.sinks.get_mut("musicbee") {
            s.enabled = false;
        }
    }
    let vols = config_volumes(config);
    for volume in &vols {
        plan.playlist.insert(volume.root.clone(), Vec::new());
    }
    let songs_on: Vec<SongsOn> = vols.iter().map(|v| SongsOn::of(v.music_dir())).collect();
    let desired_keys: Vec<String> = plan.desired.keys().cloned().collect();
    for key in desired_keys {
        let meta = plan.desired[&key].clone();
        match index.resolve(&meta.artist, &meta.title) {
            None => plan.unmatched.push(key),
            Some(entry) => {
                let entry = entry.clone();
                let mut placed = false;
                for (volume, songs) in vols.iter().zip(&songs_on) {
                    let on_device = volume.device_rel(&entry.rel_path);
                    if songs.has(&on_device) {
                        plan.playlist
                            .entry(volume.root.clone())
                            .or_default()
                            .push(on_device);
                        placed = true;
                        break;
                    }
                }
                if !vols.is_empty() && !placed {
                    plan.off_device.push(key.clone());
                    // liked songs always on: the sync that follows copies it
                    if config.is_ipod() && config.always_liked {
                        plan.playlist
                            .entry(vols[0].root.clone())
                            .or_default()
                            .push(vols[0].device_rel(&entry.rel_path));
                    }
                }
                plan.matched.insert(key, entry);
            }
        }
    }
    if plan.first_run {
        plan.notes
            .push("First run: nothing is removed anywhere — the three lists are merged.".into());
    }
    plan
}

fn meta_for(
    key: &str,
    views: &BTreeMap<String, SourceView>,
    sources: &HashSet<String>,
) -> TrackMeta {
    for name in ["device", "musicbee", "listenbrainz"] {
        if sources.contains(name) {
            if let Some(meta) = views.get(name).and_then(|v| v.tracks.get(key)) {
                return meta.clone();
            }
        }
    }
    let (artist, title) = split_key(key);
    TrackMeta {
        artist,
        title,
        when: 0,
    }
}

pub fn apply_plan(
    config: &LikesConfig,
    plan: &Plan,
    state: &mut State,
    listenbrainz: Option<&mut ListenBrainz>,
    dry_run: bool,
) -> ApplyResult {
    let mut result = ApplyResult::default();
    let sink = plan.sinks.get("listenbrainz").cloned().unwrap_or_default();
    let lb_view = plan.views.get("listenbrainz").cloned().unwrap_or_default();
    // What ListenBrainz holds after this run. Saved as its snapshot so a track it
    // could not match is retried next time instead of read as an un-love.
    let mut lb_now = lb_view.tracks.clone();
    let now = clock::secs();
    // a like that is no longer wanted needs no retry
    state.unmatched.retain(|k, _| plan.desired.contains_key(k));
    let mut no_match_now: Vec<String> = Vec::new();
    if sink.enabled {
        if let Some(lb) = listenbrainz {
            for key in &sink.add {
                let meta = &plan.desired[key];
                if meta.artist.trim().is_empty() {
                    // ListenBrainz needs an artist to find the recording
                    result.no_artist += 1;
                    continue;
                }
                if state
                    .unmatched
                    .get(key)
                    .is_some_and(|&at| now - at < RETRY_UNMATCHED_SECS)
                {
                    result.unmatched += 1;
                    continue;
                }
                if dry_run {
                    result.loved += 1;
                    continue;
                }
                match lb.love(&meta.artist, &meta.title) {
                    Ok(()) => {
                        result.loved += 1;
                        lb_now.insert(key.clone(), meta.clone());
                        state.unmatched.remove(key);
                    }
                    Err(err) if err.no_match() => {
                        result.unmatched += 1;
                        state.unmatched.insert(key.clone(), now);
                        no_match_now.push(key.clone());
                    }
                    Err(err) => result
                        .listenbrainz_failed
                        .push((key.clone(), err.to_string())),
                }
            }
            for key in &sink.remove {
                let meta = lb_view.tracks.get(key).cloned().unwrap_or_default();
                if dry_run {
                    result.unloved += 1;
                    continue;
                }
                match lb.unlove(&meta.artist, &meta.title) {
                    Ok(()) => {
                        result.unloved += 1;
                        lb_now.remove(key);
                    }
                    Err(err) => result
                        .listenbrainz_failed
                        .push((key.clone(), err.to_string())),
                }
            }
            result.log(format!(
                "ListenBrainz: {} loved, {} unloved, {} failed",
                result.loved,
                result.unloved,
                result.listenbrainz_failed.len()
            ));
            for (key, err) in result.listenbrainz_failed.clone().iter().take(20) {
                result.log(format!("  ! {} — {err}", plan.label(key)));
            }
            if result.no_artist > 0 {
                result.log(format!(
                    "ListenBrainz: {} like(s) have no artist, so were not sent (a full index reads their tags)",
                    result.no_artist
                ));
            }
            if result.unmatched > 0 {
                let next = state
                    .unmatched
                    .values()
                    .map(|at| at + RETRY_UNMATCHED_SECS)
                    .min()
                    .unwrap_or(now + RETRY_UNMATCHED_SECS);
                let days = ((next - now).max(0) + 86_399) / 86_400;
                result.log(format!(
                    "ListenBrainz: {} like(s) have no MusicBrainz match; tried again in {days} day(s)",
                    result.unmatched
                ));
                for key in no_match_now.iter().take(10) {
                    result.log(format!("  ? {}", plan.label(key)));
                }
            }
        }
    }
    let (vols, targets): (Vec<DeviceVolume>, Vec<Target>) =
        checked_volumes(config).into_iter().unzip();
    if !config.is_zune() {
        let guard = config.guard();
        let saved = volumes_of(&config.internal_root, &config.sd_root, config.kind());
        for why in saved.iter().filter_map(|v| guard.refusal(&v.music_dir())) {
            result.log(format!("Device: {why}"));
        }
    }
    let tracks: Vec<TrackMeta> = plan.desired.values().cloned().collect();
    let device_sink = plan.sinks.get("device").cloned().unwrap_or_default();
    let device_needs = !device_sink.add.is_empty() || !device_sink.remove.is_empty();
    let dest_root = dest_volume_root(config, &vols, plan);
    let unread = plan.views.get("device").filter(|v| v.unread);
    if let Some(view) = unread {
        result.log(format!(
            "Device: its likes are left as they are: {}",
            view.note
        ));
    }
    // what a stock Walkman's list has on it now, when this wrote or removed it
    let mut on_list: Option<BTreeMap<String, TrackMeta>> = None;
    let mut written = Vec::new();
    for (position, (volume, on)) in vols.iter().zip(&targets).enumerate() {
        if config.device_import && position == 0 {
            if volume.import_is_foreign() {
                result.log("Device: leaving foreign liked import in place");
            } else if device_needs {
                write_import(on, volume, &tracks, dry_run);
                result.log(format!(
                    "Device: wrote {} track(s) to {}",
                    tracks.len(),
                    DEVICE_IMPORT_TSV
                ));
            } else if volume.import_pending() && !dry_run {
                let _ = on.remove(&volume.import_path());
                result.log("Device: dropped a redundant import");
            }
        }
        if config.device_playlist && unread.is_none() {
            let is_dest = dest_root
                .as_ref()
                .map(|r| storage::fold_path(r) == storage::fold_path(&volume.root))
                .unwrap_or(false);
            let rel_paths = plan.playlist.get(&volume.root).cloned().unwrap_or_default();
            let shown = match player::is_address(&volume.root) {
                true => volume.liked_playlist_name().to_string(),
                false => volume.playlist_path(),
            };
            if !dry_run {
                match is_as_read(volume, plan.views.get("device")) {
                    Ok(true) => {}
                    Ok(false) => {
                        result.log(format!(
                            "Device: {shown} was changed on the Walkman meanwhile, so it is left as it is. Sync the likes again"
                        ));
                        continue;
                    }
                    Err(e) => {
                        result.log(format!("Device: {shown} is left as it is: {e}"));
                        continue;
                    }
                }
            }
            if is_dest && !rel_paths.is_empty() {
                if !dry_run {
                    match write_device_playlist(on, volume, &rel_paths) {
                        Ok(paths) if volume.stock => {
                            let key = stock_playlist_key(&config.memory(), &volume.label);
                            state.stock_playlist_paths.insert(key.clone(), paths);
                            written.push(key);
                            on_list = Some(plan.listed_from(&rel_paths));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            result.log(format!("Device: {shown} not written: {e}"));
                            continue;
                        }
                    }
                }
                result.log(format!("Device: {shown} — {} track(s)", rel_paths.len()));
            } else if is_dest && rel_paths.is_empty() {
                if remove_playlist(on, volume, dry_run) {
                    on_list = Some(BTreeMap::new());
                    if !dry_run {
                        let key = stock_playlist_key(&config.memory(), &volume.label);
                        state.stock_playlist_paths.remove(&key);
                    }
                    result.log("Device: removed empty Liked Songs playlist");
                }
            } else if !is_dest && remove_playlist(on, volume, dry_run) {
                result.log("Device: removed Liked Songs from unused volume");
            }
        }
    }
    let device_available = plan
        .views
        .get("device")
        .map(|v| v.available)
        .unwrap_or(false);
    let ipod_five_star = if config.is_zune() && device_available {
        write_zune_hearts(config, plan, dry_run, &mut result)
    } else if let Some(on) = targets
        .first()
        .filter(|_| config.is_ipod() && device_available)
    {
        write_ipod_ratings(on, config.ipod_otg_likes, plan, dry_run, &mut result).map(
            |(songs, files)| {
                state
                    .liked_files
                    .insert(config.device_snapshot_key(), files);
                songs
            },
        )
    } else {
        None
    };
    if config.musicbee_export_playlist && !config.playlist_dir.is_empty() {
        let target = Path::new(&config.playlist_dir).join(LIKED_PLAYLIST);
        let entries: Vec<&Entry> = plan
            .desired
            .keys()
            .filter_map(|k| plan.matched.get(k))
            .collect();
        let to = target.display();
        result.log(
            match write_musicbee_playlist(&target, &entries, &config.library(), dry_run) {
                Ok(()) => format!("MusicBee: {to} — {} track(s)", entries.len()),
                Err(e) => format!("MusicBee: {to} not written: {e}"),
            },
        );
    }
    if !dry_run {
        state.liked = plan.desired.clone();
        state.last_sync = clock::now().as_secs_f64();
        if lb_view.available {
            state.set_snapshot("listenbrainz", lb_now);
        }
        // The snapshot is of a list that differs from the last one written here.
        // If that one is put back, it must be read, not taken for the snapshot.
        if device_available && !plan.views["device"].matched_last_write {
            for volume in &vols {
                let key = stock_playlist_key(&config.memory(), &volume.label);
                if !written.contains(&key) {
                    state.stock_playlist_paths.remove(&key);
                }
            }
        }
        if device_available || on_list.is_some() {
            let keys = if config.device_import {
                plan.desired.clone()
            } else if let Some(five_star) = ipod_five_star {
                five_star
            } else if let Some(on_list) = on_list.filter(|_| config.is_stock()) {
                on_list
            } else {
                plan.views["device"].tracks.clone()
            };
            if let Some(handles) = &plan.views["device"].handles {
                let saved = keys
                    .keys()
                    .filter_map(|k| handles.get(k).map(|h| (k.clone(), *h)))
                    .collect();
                state
                    .zune_handles
                    .insert(config.device_snapshot_key(), saved);
            }
            if config.device_import || config.is_stock() {
                let liked = match config.is_stock() {
                    true => &keys,
                    false => &plan.views["device"].tracks,
                };
                let songs = liked.keys().filter_map(|k| plan.matched.get_key_value(k));
                let files = walkman_files(&vols, songs);
                state
                    .liked_files
                    .insert(config.device_snapshot_key(), files);
            }
            state.set_snapshot(&config.device_snapshot_key(), keys);
        }
        if plan
            .views
            .get("musicbee")
            .map(|v| v.available)
            .unwrap_or(false)
            || config.musicbee_export_playlist
        {
            let keys = if config.musicbee_export_playlist {
                plan.desired.clone()
            } else {
                plan.views["musicbee"].tracks.clone()
            };
            state.set_snapshot("musicbee", keys);
        }
        let _ = state.save();
    }
    result
}

fn dest_volume_root(config: &LikesConfig, vols: &[DeviceVolume], plan: &Plan) -> Option<String> {
    if vols.is_empty() {
        return None;
    }
    match config.dest.as_str() {
        "sd" => Some(vols.get(1).unwrap_or(&vols[0]).root.clone()),
        "internal" => Some(vols[0].root.clone()),
        _ => vols
            .iter()
            .find(|v| plan.playlist.get(&v.root).is_some_and(|p| !p.is_empty()))
            .map(|v| v.root.clone())
            .or_else(|| Some(vols[0].root.clone())),
    }
}

// ── session ────────────────────────────────────────────────────

/// The loved tracks, asked of ListenBrainz on a thread of their own. That takes
/// seconds (they come in pages), while the player is read or songs are copied.
///
/// They may be as old as the sync is long. One loved or unloved meanwhile is
/// left for the next sync, which sees it as a change.
pub struct AskedLoves(JoinHandle<(ListenBrainz, Loves)>);

type Loves = Result<BTreeMap<String, TrackMeta>, LbError>;

impl AskedLoves {
    /// Asks with the saved token. None when there is none, or ListenBrainz is
    /// switched off.
    pub fn ask() -> Option<Self> {
        crate::credentials::load_dotenv();
        if !LikesConfig::load().listenbrainz_enabled {
            return None;
        }
        ListenBrainz::new(&Credentials::load()).map(Self::ask_with)
    }

    fn ask_with(mut client: ListenBrainz) -> Self {
        Self(std::thread::spawn(move || {
            let _span = crate::trace::span("likes.listenbrainz_loved");
            let loved = client.loved_tracks();
            (client, loved)
        }))
    }

    /// Waits for the answer. The client knows the loved tracks' ids now.
    fn answer(self) -> (Option<ListenBrainz>, SourceView) {
        let mut view = SourceView {
            name: "listenbrainz".into(),
            ..SourceView::default()
        };
        let Ok((client, loved)) = self.0.join() else {
            view.note = "asking for the loved tracks failed".into();
            return (None, view);
        };
        match loved {
            Ok(tracks) => {
                view.tracks = tracks;
                view.available = true;
                view.note = format!("as {}", client.username);
            }
            Err(err) => view.note = err.to_string(),
        }
        (Some(client), view)
    }
}

pub struct Session {
    pub config: LikesConfig,
    pub state: State,
    pub index: Option<Arc<LibraryIndex>>,
    pub listenbrainz: Option<ListenBrainz>,
    /// Asked before the session began.
    asked: Option<AskedLoves>,
    pub plan: Option<Plan>,
}

impl Session {
    pub fn new() -> Self {
        Self::with(LikesConfig::load)
    }

    fn with(config: impl FnOnce() -> LikesConfig) -> Self {
        let _span = crate::trace::span("likes.session_new");
        crate::credentials::load_dotenv();
        let config = config();
        let mut state = State::load(&paths::likes_state_path());
        if state.migrate_legacy_device_snapshot(&config.device_id) {
            let _ = state.save();
        }
        let listenbrainz = ListenBrainz::new(&Credentials::load());
        Self {
            config,
            state,
            index: None,
            listenbrainz,
            asked: None,
            plan: None,
        }
    }

    /// For the active player, with the loved tracks that were asked for earlier.
    pub fn with_loves(config: &AppConfig, asked: Option<AskedLoves>) -> Self {
        Self {
            asked,
            ..Self::with(|| LikesConfig::for_player(config))
        }
    }

    /// Goes on with the player as it is reached now: a Walkman that was on Wi-Fi
    /// may be plugged in meanwhile, or the other way round.
    pub fn follow(&mut self, config: &AppConfig) {
        let player = config.settings.active_profile();
        let paired = player.is_some_and(|p| !p.wifi_serial.is_empty());
        if !self.config.is_over_wifi() && !paired {
            return;
        }
        let now = LikesConfig::for_player(config);
        let at = |c: &LikesConfig| (c.internal_root.clone(), c.sd_root.clone(), c.dest.clone());
        if at(&now) != at(&self.config) {
            self.plan = None;
        }
        self.config = now;
    }

    pub fn refresh(&mut self, status: &mut dyn FnMut(&str)) -> Plan {
        let _span = crate::trace::span("likes.session_refresh");
        status("Indexing library for likes");
        if self.index.is_none() {
            self.index = Some(LibraryIndex::from_catalog(&self.config.library()));
        }
        status("Reading likes from device, ListenBrainz and MusicBee");
        let asked = self.asked.take().or_else(|| {
            let wanted = self.config.listenbrainz_enabled;
            let client = self.listenbrainz.take_if(|_| wanted)?;
            Some(AskedLoves::ask_with(client))
        });
        let mut views = gather(&self.config, self.index.as_ref().unwrap(), &self.state);
        if let Some(asked) = asked {
            let (client, view) = asked.answer();
            self.listenbrainz = client.or_else(|| ListenBrainz::new(&Credentials::load()));
            views.insert("listenbrainz".into(), view);
        }
        let plan = build_plan(
            &self.config,
            self.index.as_ref().unwrap(),
            views,
            &self.state,
        );
        self.plan = Some(plan.clone());
        plan
    }

    pub fn apply(&mut self, dry_run: bool, status: &mut dyn FnMut(&str)) -> ApplyResult {
        let _span = crate::trace::span("likes.session_apply");
        if self.plan.is_none() {
            self.refresh(status);
        }
        let plan = self.plan.clone().unwrap();
        apply_plan(
            &self.config,
            &plan,
            &mut self.state,
            self.listenbrainz.as_mut(),
            dry_run,
        )
    }

    /// Pick up credentials saved in Settings since the session started.
    pub fn reload_credentials(&mut self) {
        self.listenbrainz = ListenBrainz::new(&Credentials::load());
        self.plan = None;
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

// ── scrobbles ──────────────────────────────────────────────────

/// `media_player` for the listens in one log. On an iPod, RepriseOS and Rockbox
/// append to the same `/.scrobbler.log` and only the first writer's header is
/// kept, so the label names whichever firmware created the file.
pub fn log_media_player(header: &[String], ipod: bool) -> String {
    if log_client(header).is_some_and(|c| c.contains("Zune")) {
        return "Zune".into();
    }
    if !ipod {
        return listenbrainz::DEFAULT_MEDIA_PLAYER.into();
    }
    let client = log_client(header).unwrap_or("").to_ascii_lowercase();
    if client.starts_with("repriseos") {
        "iPod (RepriseOS)".into()
    } else if client.starts_with("rockwheel") {
        "iPod (RockWheel)".into()
    } else if client.starts_with("rockbox") {
        "iPod (Rockbox)".into()
    } else {
        "iPod".into()
    }
}

fn to_listen(entry: &ScrobbleEntry, media_player: &str) -> Listen {
    Listen {
        artist: entry.artist.clone(),
        track: entry.track.clone(),
        release: entry.album.clone(),
        listened_at: entry.timestamp,
        track_number: entry.track_number.clone(),
        duration_secs: entry.duration_secs,
        recording_mbid: entry.mbid.clone(),
        media_player: media_player.to_string(),
    }
}

/// Send listened (`L`) rows in batches. Returns how many were accepted and the
/// first error; rows after a failed batch are not sent.
pub fn submit_scrobbles(
    entries: &[ScrobbleEntry],
    media_player: &str,
    send: &mut dyn FnMut(&[Listen]) -> Result<usize, LbError>,
) -> (HashSet<usize>, Option<LbError>) {
    let mut sent = HashSet::new();
    let ready: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| is_uploadable_scrobble(e) && e.timestamp >= listenbrainz::MIN_LISTENED_AT)
        .map(|(i, _)| i)
        .collect();
    for chunk in ready.chunks(listenbrainz::LISTEN_BATCH) {
        let batch: Vec<Listen> = chunk
            .iter()
            .map(|&i| to_listen(&entries[i], media_player))
            .collect();
        match send(&batch) {
            Ok(_) => sent.extend(chunk.iter().copied()),
            Err(err) => return (sent, Some(err)),
        }
    }
    (sent, None)
}

#[derive(Clone, Debug)]
pub struct ScrobbleFile {
    pub path: String,
    pub pending: usize,
}

pub fn missing_scrobble_message(config: &AppConfig) -> &'static str {
    if config.is_zune() {
        "No Zune plays waiting. A sync reads the Zune's play counts and queues new plays here."
    } else if config.is_ipod() {
        "No .scrobbler.log on the iPod. In RepriseOS install the Playback Log extension (Settings > Playback Log > Format: Scrobbler); in Rockbox turn on Settings > Playback Settings > Last.fm Log."
    } else if config.is_stock() {
        "Stock firmware does not record plays. A .scrobbler.log at the internal volume root is uploaded."
    } else {
        "No scrobble log on the Walkman."
    }
}

pub fn list_scrobble_files(config: &AppConfig) -> Vec<ScrobbleFile> {
    let _span = crate::trace::span("sync.list_scrobble_files");
    let mut files = Vec::new();
    // a Zune's plays wait on this computer (`zune::stats`)
    if let Some(serial) = crate::zune::device::serial_of(&config.internal_drive()) {
        let path = crate::zune::stats::log_path(serial)
            .to_string_lossy()
            .into_owned();
        if let Ok(text) = storage::read_text(&path) {
            let pending = count_uploadable_scrobbles(&text);
            files.push(ScrobbleFile { path, pending });
        }
        return files;
    }
    for root in [config.internal_drive(), config.sd_drive()] {
        if root.is_empty() {
            continue;
        }
        let vol = volume::volume_root(&root);
        for name in [".scrobbler.log", "scrobble.logs"] {
            let path = storage::join(&vol, &[name]);
            if storage::exists(&path) {
                let pending = storage::read_text(&path)
                    .map(|t| count_uploadable_scrobbles(&t))
                    .unwrap_or(0);
                files.push(ScrobbleFile { path, pending });
            }
        }
    }
    files
}

pub fn upload_scrobbles(config: &AppConfig, dry_run: bool) -> SyncResult {
    let mut result = SyncResult::default();
    let Some(mut lb) = ListenBrainz::new(&config.credentials) else {
        result.log("ListenBrainz token is not set — add it in Settings.");
        return result;
    };
    let files = list_scrobble_files(config);
    if files.is_empty() {
        result.log(missing_scrobble_message(config));
        return result;
    }
    for file in files {
        // a Zune's log waits on this computer
        let check = || match config.is_zune() {
            true => Ok(None),
            false => config.checked(&file.path).map(Some),
        };
        let Ok(text) = storage::read_text(&file.path) else {
            continue;
        };
        let (header, entries) = parse_scrobbler_log(&text);
        let pending = entries.iter().filter(|e| is_uploadable_scrobble(e)).count();
        let too_old = entries
            .iter()
            .filter(|e| is_uploadable_scrobble(e) && e.timestamp < listenbrainz::MIN_LISTENED_AT)
            .count();
        result.log(format!("{}: {pending} pending", file.path));
        if pending > 0 && log_time_zone_unknown(&header) {
            result.log(
                "  log time zone is UNKNOWN: times are sent as UTC, so plays may be off by your UTC offset",
            );
        }
        if too_old > 0 {
            result.log(format!(
                "  {too_old} play(s) dated before 2002 kept in the log — check the Walkman clock"
            ));
        }
        if dry_run || pending == 0 {
            continue;
        }
        // before the plays are sent: a log that cannot be cleared would send
        // them again
        if let Err(why) = check() {
            result.log(format!("  not uploaded: {why}"));
            continue;
        }
        let player = log_media_player(&header, config.is_ipod());
        let (sent, err) =
            submit_scrobbles(&entries, &player, &mut |batch| lb.submit_listens(batch));
        result.log(format!("  uploaded {} to ListenBrainz", sent.len()));
        if let Some(err) = err {
            result.log(format!(
                "  scrobble failed: {err} — the rest stay in the log"
            ));
        }
        if sent.is_empty() {
            continue;
        }
        // again, as sending took a while
        let on = match check() {
            Ok(on) => on,
            Err(why) => {
                result.log(format!("  the plays sent are still in the log: {why}"));
                continue;
            }
        };
        if let Some(on) = on.as_ref().filter(|_| config.is_ipod()) {
            // the merge of the iPod's Play Counts checks these so a play is sent once
            let mut done: Vec<&ScrobbleEntry> = sent.iter().map(|&i| &entries[i]).collect();
            done.sort_by_key(|e| e.timestamp);
            let done: Vec<ScrobbleEntry> = done.into_iter().cloned().collect();
            if let Err(e) = crate::ipod::scrobble::record_sent(on, &done) {
                result.log(format!(
                    "  could not record the sent plays on the iPod: {e}"
                ));
            }
        }
        let remaining: Vec<_> = entries
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !sent.contains(i))
            .map(|(_, e)| e)
            .collect();
        let left = scrobble_log_body(&header, &remaining);
        let _ = match &on {
            Some(on) => on.write_text(&file.path, &left),
            None => fs::write(&file.path, left),
        };
    }
    result
}

#[cfg(test)]
mod stock_tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn index_with(rel: &str, artist: &str, title: &str) -> LibraryIndex {
        let mut index = LibraryIndex::default();
        index.add(Entry {
            folder: 0,
            rel_path: rel.to_string(),
            artist: artist.to_string(),
            title: title.to_string(),
            album: String::new(),
            track_no: 1,
        });
        index
    }

    fn stock_config(root: &str) -> LikesConfig {
        LikesConfig {
            internal_root: root.to_string(),
            device_kind: Some(PlayerKind::Stock),
            device_import: false,
            device_id: "wm1a".into(),
            device_playlist: true,
            dest: "internal".into(),
            listenbrainz_enabled: false,
            musicbee_export_playlist: false,
            ..LikesConfig::default()
        }
    }

    fn meta(artist: &str, title: &str) -> (String, TrackMeta) {
        (
            track_key(artist, title),
            TrackMeta {
                artist: artist.to_string(),
                title: title.to_string(),
                when: 0,
            },
        )
    }

    #[test]
    fn missing_m3u_does_not_unlike() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_string_lossy().into_owned();
        fs::create_dir_all(Path::new(&root).join("MUSIC")).unwrap();
        let config = stock_config(&root);
        let index = index_with("Artist/01.flac", "Queen", "Night");
        let (key, track) = meta("Queen", "Night");
        let mut state = State::default();
        state.liked.insert(key.clone(), track.clone());
        state.set_snapshot(&config.device_snapshot_key(), state.liked.clone());
        let views = gather(&config, &index, &state);
        assert!(!views["device"].available);
        let plan = build_plan(&config, &index, views, &state);
        assert!(plan.desired.contains_key(&key));
    }

    #[test]
    fn matching_last_write_is_not_a_device_diff() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let music = root.join("MUSIC");
        fs::create_dir_all(&music).unwrap();
        fs::write(music.join("Liked Songs.m3u"), "#EXTM3U\nArtist/01.flac\n").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let config = stock_config(&root_s);
        let index = index_with("Artist/01.flac", "Queen", "Night");
        let (key, track) = meta("Queen", "Night");
        let mut state = State::default();
        state.liked.insert(key.clone(), track.clone());
        state.set_snapshot(&config.device_snapshot_key(), state.liked.clone());
        state.stock_playlist_paths.insert(
            stock_playlist_key(&config.device_id, "internal"),
            vec!["Artist/01.flac".into()],
        );
        let views = gather(&config, &index, &state);
        assert!(views["device"].available);
        assert_eq!(views["device"].note, "playlist matches last write");
        let plan = build_plan(&config, &index, views, &state);
        let sink = &plan.sinks["device"];
        assert!(sink.add.is_empty(), "{:?}", sink.add);
        assert!(sink.remove.is_empty(), "{:?}", sink.remove);
        assert!(plan.desired.contains_key(&key));
    }

    #[test]
    fn changed_m3u_removes_a_track() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let music = root.join("MUSIC");
        fs::create_dir_all(&music).unwrap();
        fs::write(music.join("Liked Songs.m3u"), "#EXTM3U\nArtist/01.flac\n").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let config = stock_config(&root_s);
        let mut index = index_with("Artist/01.flac", "Queen", "Night");
        index.add(Entry {
            folder: 0,
            rel_path: "Artist/02.flac".into(),
            artist: "Queen".into(),
            title: "Day".into(),
            album: String::new(),
            track_no: 2,
        });
        let (keep, keep_meta) = meta("Queen", "Night");
        let (drop, drop_meta) = meta("Queen", "Day");
        let mut liked = std::collections::BTreeMap::new();
        liked.insert(keep.clone(), keep_meta);
        liked.insert(drop.clone(), drop_meta);
        let mut state = State {
            liked: liked.clone(),
            ..State::default()
        };
        state.set_snapshot(&config.device_snapshot_key(), liked);
        state.stock_playlist_paths.insert(
            stock_playlist_key(&config.device_id, "internal"),
            vec!["Artist/01.flac".into(), "Artist/02.flac".into()],
        );
        fs::create_dir_all(music.join("Artist")).unwrap();
        for name in ["01.flac", "02.flac"] {
            fs::write(music.join("Artist").join(name), name).unwrap();
        }
        let vols = config_volumes(&config);
        let on_it = |key: &String| {
            index
                .entries
                .iter()
                .find(|e| track_key(&e.artist, &e.title) == *key)
        };
        let files = walkman_files(
            &vols,
            state.liked.keys().filter_map(|k| Some((k, on_it(k)?))),
        );
        assert_eq!(files.len(), 2);
        state
            .liked_files
            .insert(config.device_snapshot_key(), files);
        let views = gather(&config, &index, &state);
        assert_eq!(views["device"].note, "Liked Songs.m3u");
        let plan = build_plan(&config, &index, views, &state);
        assert!(plan.desired.contains_key(&keep));
        assert!(!plan.desired.contains_key(&drop));
    }

    /// A Cinder Walkman with `songs` (`Artist/<title>.flac`) and these in Cinder's
    /// own list of likes.
    fn cinder(root: &Path, songs: &[&str], loved: &[&str]) {
        let _ = fs::remove_dir_all(root.join("MUSIC"));
        fs::create_dir_all(root.join("MUSIC/Artist")).unwrap();
        for title in songs {
            fs::write(root.join(format!("MUSIC/Artist/{title}.flac")), title).unwrap();
        }
        let rows: String = loved.iter().map(|t| format!("Queen\t{t}\n")).collect();
        fs::write(root.join(DEVICE_LOVED_TSV), rows).unwrap();
        // Cinder took the import at its start
        let _ = fs::remove_file(root.join(DEVICE_IMPORT_TSV));
    }

    fn cinder_config(root: &Path) -> LikesConfig {
        LikesConfig {
            device_kind: Some(PlayerKind::Cinder),
            device_import: true,
            ..stock_config(&root.to_string_lossy())
        }
    }

    fn queen(titles: &[&str]) -> LibraryIndex {
        let mut index = LibraryIndex::default();
        for title in titles {
            index.add(Entry {
                folder: 0,
                rel_path: format!("Artist/{title}.flac"),
                artist: "Queen".into(),
                title: (*title).to_string(),
                album: String::new(),
                track_no: 1,
            });
        }
        index
    }

    /// A likes sync of a player with these songs in the library, and the titles
    /// that are liked after it.
    fn liked_after(config: &LikesConfig, index: &LibraryIndex, state: &mut State) -> Vec<String> {
        // saved and read back, as between two runs of the app
        *state = State::load(&state.path);
        let views = gather(config, index, state);
        let plan = build_plan(config, index, views, state);
        apply_plan(config, &plan, state, None, false);
        state.liked.values().map(|m| m.title.clone()).collect()
    }

    fn state_with(root: &Path, liked: &[&str]) -> State {
        let state = State {
            path: root.join("state.json"),
            liked: liked.iter().map(|title| meta("Queen", title)).collect(),
            ..State::default()
        };
        state.save().unwrap();
        state
    }

    /// Cinder's import keeps only the songs it finds, so its own list then lacks
    /// the likes that are not on the Walkman. Those were not unliked. Nor was a
    /// song that a sync took off, or swapped for another copy.
    #[test]
    fn only_a_song_still_on_a_walkman_can_be_unliked_there() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = cinder_config(root);
        let all = ["Elsewhere", "Here", "Swapped", "Taken"];
        let index = queen(&all);
        let mut state = state_with(root, &all);
        let mut sync = || liked_after(&config, &index, &mut state);

        cinder(root, &["Here", "Swapped", "Taken"], &[]);
        assert_eq!(sync(), all);
        let import = fs::read_to_string(root.join(DEVICE_IMPORT_TSV)).unwrap();
        assert!(all.iter().all(|t| import.contains(t)), "{import}");
        cinder(
            root,
            &["Here", "Swapped", "Taken"],
            &["Here", "Swapped", "Taken"],
        );
        assert_eq!(sync(), all);

        // a sync took one off and put another copy of one there
        cinder(root, &["Here", "Swapped"], &["Here"]);
        fs::write(root.join("MUSIC/Artist/Swapped.flac"), "another copy").unwrap();
        assert_eq!(sync(), all);

        // the heart taken off a song that is there
        cinder(root, &["Here", "Swapped"], &["Swapped"]);
        fs::write(root.join("MUSIC/Artist/Swapped.flac"), "another copy").unwrap();
        assert_eq!(sync(), ["Elsewhere", "Swapped", "Taken"]);
        cinder(root, &["Here", "Swapped"], &[]);
        fs::write(root.join("MUSIC/Artist/Swapped.flac"), "another copy").unwrap();
        assert_eq!(sync(), ["Elsewhere", "Taken"]);
    }

    /// Without Cinder's list there is nothing to read an unlike from. An empty
    /// one says that everything was unliked.
    #[test]
    fn a_walkman_without_a_list_of_likes_unlikes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = cinder_config(root);
        let index = queen(&["Night"]);
        let mut state = state_with(root, &["Night"]);
        cinder(root, &["Night"], &["Night"]);
        assert_eq!(liked_after(&config, &index, &mut state), ["Night"]);
        let before = fs::read(&state.path).unwrap();
        fs::remove_file(root.join(DEVICE_LOVED_TSV)).unwrap();
        assert_eq!(liked_after(&config, &index, &mut state), ["Night"]);

        fs::write(&state.path, before).unwrap();
        cinder(root, &["Night"], &[]);
        assert!(liked_after(&config, &index, &mut state).is_empty());
    }

    /// Editing a stock Walkman's list unlikes what was taken out of it, and not a
    /// song that a sync had taken off.
    #[test]
    fn a_song_off_a_stock_walkman_stays_liked_when_its_list_is_edited() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = stock_config(&root.to_string_lossy());
        let all = ["Day", "Night", "Taken"];
        let index = queen(&all);
        let mut state = state_with(root, &all);
        let mut sync = || liked_after(&config, &index, &mut state);
        cinder(root, &all, &[]);
        assert_eq!(sync(), all);
        assert_eq!(sync(), all);
        fs::remove_file(root.join("MUSIC/Artist/Taken.flac")).unwrap();
        assert_eq!(sync(), all);
        let list = root.join("MUSIC/Liked Songs.m3u");
        assert_eq!(
            fs::read_to_string(&list).unwrap(),
            "#EXTM3U\nArtist/Day.flac\nArtist/Night.flac\n"
        );
        fs::write(&list, "#EXTM3U\nArtist/Day.flac\n").unwrap();
        assert_eq!(sync(), ["Day", "Taken"]);
    }

    /// ListenBrainz may name the artists of a song in another way than its file.
    #[test]
    fn a_like_with_another_name_than_its_file_stays_one_like() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = stock_config(&root.to_string_lossy());
        let index = queen(&["Day", "Night"]);
        cinder(root, &["Day", "Night"], &[]);
        let mut state = state_with(root, &["Day"]);
        let (key, named) = meta("The Queen", "Night");
        assert_ne!(key, track_key("Queen", "Night"));
        assert!(index.resolve(&named.artist, &named.title).is_some());
        state.liked.insert(key.clone(), named);
        state.save().unwrap();
        for _ in 0..3 {
            assert_eq!(liked_after(&config, &index, &mut state).len(), 2);
        }
        // one is taken off: the other is still that like
        let list = root.join("MUSIC/Liked Songs.m3u");
        fs::write(&list, "#EXTM3U\nArtist/Night.flac\n").unwrap();
        assert_eq!(liked_after(&config, &index, &mut state), ["Night"]);
        assert!(state.liked.contains_key(&key));
    }

    /// A synced fixture iPod whose three tracks are tagged Queen / Song 0..2 with
    /// these ratings.
    fn rated_ipod(root: &Path, ratings: [u32; 3]) {
        use crate::ipod::{cache::Cache, sync_db, tests, Options, CACHE_PATH};
        tests::fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("iPod_Control/Music/A")).unwrap();
        for n in 0..3u32 {
            fs::write(
                root.join(format!("iPod_Control/Music/A/0{n}.wav")),
                tests::wav(44_100, 16, 100 + n),
            )
            .unwrap();
        }
        let opts = Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        };
        assert!(sync_db(&Target::ipod(root), &opts, &mut |_, _, _| {}).ok);
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        for (i, mut row) in cache.rows().unwrap().into_values().enumerate() {
            let tg = row.tags.get_or_insert_with(Default::default);
            tg.artist = "Queen".into();
            tg.title = format!("Song {i}");
            row.rating = ratings[i];
            cache.put(&row).unwrap();
        }
        cache.close(&Target::ipod(root)).unwrap();
    }

    fn ipod_ratings(root: &Path) -> Vec<u32> {
        let opts = crate::ipod::Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        };
        assert!(crate::ipod::sync_db(&Target::ipod(root), &opts, &mut |_, _, _| {}).ok);
        let cache = crate::ipod::cache::Cache::open(&root.join(crate::ipod::CACHE_PATH)).unwrap();
        cache
            .rows()
            .unwrap()
            .into_values()
            .map(|r| r.rating)
            .collect()
    }

    #[test]
    fn ipod_five_stars_are_likes_both_ways() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Song 0: 5 stars given on the iPod; Song 1: 2 stars; Song 2: unrated
        rated_ipod(root, [100, 40, 0]);
        let root_s = root.to_string_lossy().into_owned();
        let config = LikesConfig {
            device_kind: Some(PlayerKind::Ipod),
            ..stock_config(&root_s)
        };
        let index = LibraryIndex::default();
        let mut state = State {
            path: root.join("state.json"),
            ..State::default()
        };
        let lb = |tracks: &[&str]| SourceView {
            name: "listenbrainz".into(),
            available: true,
            tracks: tracks.iter().map(|t| meta("Queen", t)).collect(),
            ..SourceView::default()
        };

        // first run: Song 1 is loved on ListenBrainz
        let mut views = gather(&config, &index, &state);
        assert_eq!(views["device"].note, "5-star ratings");
        assert_eq!(
            views["device"].tracks.keys().cloned().collect::<Vec<_>>(),
            vec![meta("Queen", "Song 0").0]
        );
        views.insert("listenbrainz".into(), lb(&["Song 1"]));
        let plan = build_plan(&config, &index, views, &state);
        let applied = apply_plan(&config, &plan, &mut state, None, false);
        assert!(
            applied
                .logs
                .iter()
                .any(|l| l.contains("1 track(s) set to 5 stars")),
            "{:?}",
            applied.logs
        );
        assert_eq!(
            ipod_ratings(root),
            vec![100, 100, 0],
            "liked elsewhere: 2 stars raised to 5"
        );

        // Song 1 unloved on ListenBrainz: back to 2 stars. Song 0 unloved too, but
        // its 5 stars were given on the iPod and stay.
        let mut views = gather(&config, &index, &state);
        views.insert("listenbrainz".into(), lb(&[]));
        state.set_snapshot(
            "listenbrainz",
            [meta("Queen", "Song 0"), meta("Queen", "Song 1")].into(),
        );
        let plan = build_plan(&config, &index, views, &state);
        assert!(!plan.desired.contains_key(&meta("Queen", "Song 1").0));
        let applied = apply_plan(&config, &plan, &mut state, None, false);
        assert!(
            applied.logs.iter().any(|l| l.contains("1 put back")),
            "{:?}",
            applied.logs
        );
        assert!(
            applied
                .logs
                .iter()
                .any(|l| l.contains("1 track(s) unliked elsewhere keep")),
            "{:?}",
            applied.logs
        );
        assert_eq!(ipod_ratings(root), vec![100, 40, 0]);
    }

    #[test]
    fn queued_like_survives_a_pending_play_counts_rating() {
        use crate::ipod::{chunk::ITunesDb, ratings};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        rated_ipod(root, [0, 60, 0]);
        // the device's Play Counts still says Song 1 is at 3 stars
        let db =
            ITunesDb::from_bytes(&fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap())
                .unwrap();
        let n = db.tracks().len();
        let (hlen, elen) = (0x60usize, 0x1Cusize);
        let mut pc = vec![0u8; hlen + n * elen];
        pc[..4].copy_from_slice(b"mhdp");
        pc[4..8].copy_from_slice(&(hlen as u32).to_le_bytes());
        pc[8..12].copy_from_slice(&(elen as u32).to_le_bytes());
        pc[12..16].copy_from_slice(&(n as u32).to_le_bytes());
        for i in 0..n {
            pc[hlen + i * elen + 12..hlen + i * elen + 16].copy_from_slice(&60u32.to_le_bytes());
        }
        fs::write(root.join("iPod_Control/iTunes/Play Counts"), &pc).unwrap();
        let tracks = ratings::read(root, false).unwrap();
        assert!(
            tracks.iter().all(|t| t.rating == 60),
            "pending Play Counts ratings are read"
        );
        let song1: HashSet<u32> = tracks
            .iter()
            .filter(|t| t.row.tags.as_ref().unwrap().title == "Song 1")
            .map(|t| t.row.id)
            .collect();
        let w = ratings::queue_likes(&Target::ipod(root), &song1, false).unwrap();
        assert_eq!(w.liked, 1);
        assert_eq!(
            ipod_ratings(root),
            vec![60, 100, 60],
            "the queued 5 stars win over Play Counts"
        );
    }

    #[test]
    fn a_liked_track_taken_off_an_ipod_stays_liked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Song 0 is still liked, Song 1 had its stars lowered
        rated_ipod(root, [100, 40, 0]);
        let config = LikesConfig {
            device_kind: Some(PlayerKind::Ipod),
            ..stock_config(&root.to_string_lossy())
        };
        let index = LibraryIndex::default();
        let mut state = State::default();
        for title in ["Song 0", "Song 1", "Gone"] {
            let (key, m) = meta("Queen", title);
            state.liked.insert(key, m);
        }
        // all three were liked on the iPod; a sync has since removed Gone
        state.set_snapshot(&config.device_snapshot_key(), state.liked.clone());
        let files = gather(&config, &index, &state)["device"].files.clone();
        state
            .liked_files
            .insert(config.device_snapshot_key(), files.unwrap());
        let views = gather(&config, &index, &state);
        let plan = build_plan(&config, &index, views, &state);
        let liked = |title: &str| plan.desired.contains_key(&meta("Queen", title).0);
        assert!(liked("Song 0"));
        assert!(!liked("Song 1"), "unliked on the iPod");
        assert!(liked("Gone"), "taken off, not unliked");
    }

    /// A RockWheel iPod holding these songs: (path, title, rating 0..=10).
    fn rockwheel_ipod(root: &Path, songs: &[(&str, &str, u32)]) {
        let songs: Vec<_> = songs
            .iter()
            .map(|(path, title, rating)| (*path, "Queen", *title, *rating))
            .collect();
        crate::ipod::tagcache::tests::fixture(root, &songs);
        fs::write(
            root.join(".rockbox/rockbox-info.txt"),
            "Target: ipodvideo\nDistribution: RockWheel\n",
        )
        .unwrap();
    }

    /// A sync that puts another copy of a liked song on the iPod brings a file with
    /// no stars. That is not you taking the stars off.
    #[test]
    fn a_liked_song_whose_file_was_replaced_stays_liked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = LikesConfig {
            device_kind: Some(PlayerKind::Ipod),
            ..stock_config(&root.to_string_lossy())
        };
        let index = LibraryIndex::default();
        let mut state = State {
            path: root.join("state.json"),
            ..State::default()
        };
        for title in ["Swapped", "Lowered", "Kept"] {
            let (key, m) = meta("Queen", title);
            state.liked.insert(key, m);
        }
        rockwheel_ipod(
            root,
            &[
                ("Music/Q/Swapped.m4a", "Swapped", 0),
                ("Music/Q/Lowered.m4a", "Lowered", 0),
                ("Music/Q/Kept.m4a", "Kept", 0),
            ],
        );
        let sync = |state: &mut State| {
            let views = gather(&config, &index, state);
            let plan = build_plan(&config, &index, views, state);
            apply_plan(&config, &plan, state, None, false);
        };
        // the likes are new to this iPod: all three get 5 stars
        sync(&mut state);
        assert_eq!(state.liked.len(), 3);

        // the iPod reads its music again: one song is another file now, one had
        // its stars taken off
        rockwheel_ipod(
            root,
            &[
                ("Music/Q/Swapped (1).m4a", "Swapped", 0),
                ("Music/Q/Lowered.m4a", "Lowered", 0),
                ("Music/Q/Kept.m4a", "Kept", 10),
            ],
        );
        // saved and read back, as between two runs of the app
        let mut state = State::load(&state.path);
        sync(&mut state);
        let liked = |state: &State, title: &str| state.liked.contains_key(&meta("Queen", title).0);
        assert!(liked(&state, "Swapped"), "another file, not an unlike");
        assert!(!liked(&state, "Lowered"), "its stars were taken off");
        assert!(liked(&state, "Kept"));

        // the new file has its 5 stars now, so taking them off counts
        rockwheel_ipod(
            root,
            &[
                ("Music/Q/Swapped (1).m4a", "Swapped", 0),
                ("Music/Q/Kept.m4a", "Kept", 10),
            ],
        );
        sync(&mut state);
        assert!(!liked(&state, "Swapped"));
        assert!(liked(&state, "Kept"));
    }

    /// Likes saved by an older version do not say which files had the stars.
    #[test]
    fn nothing_is_unliked_before_the_files_with_stars_are_known() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        rockwheel_ipod(root, &[("Music/Q/New copy.m4a", "Night", 0)]);
        let config = LikesConfig {
            device_kind: Some(PlayerKind::Ipod),
            ..stock_config(&root.to_string_lossy())
        };
        let index = LibraryIndex::default();
        let mut state = State::default();
        let (key, m) = meta("Queen", "Night");
        state.liked.insert(key.clone(), m);
        state.set_snapshot(&config.device_snapshot_key(), state.liked.clone());
        let views = gather(&config, &index, &state);
        assert!(build_plan(&config, &index, views, &state)
            .desired
            .contains_key(&key));
    }

    /// The list in a folder beside the music, as `_Playlists` is: its songs are
    /// written from there (`..`), so another computer finds them too, and nothing
    /// of a longer list stays behind it.
    /// Each song is named in the folder it is in, and known again by it.
    #[test]
    fn liked_songs_of_two_folders_go_to_the_playlist_and_back() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p).to_string_lossy().into_owned();
        for dir in ["one", "two", "lists"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        let library = Library::new([at("one"), at("two")]);
        let entry = |artist: &str, folder| Entry {
            rel_path: format!("{artist}/Album/1.flac"),
            artist: artist.into(),
            title: "Song".into(),
            album: "Album".into(),
            track_no: 1,
            folder,
        };
        let (a, b) = (entry("A", 0), entry("B", 1));
        let list = tmp.path().join("lists").join(LIKED_PLAYLIST);
        write_musicbee_playlist(&list, &[&a, &b], &library, false).unwrap();
        let text = std::fs::read_to_string(&list).unwrap().replace('\\', "/");
        assert!(text.contains("one/A/Album/1.flac"), "{text}");
        assert!(text.contains("two/B/Album/1.flac"), "{text}");
        let index = LibraryIndex::from_entries(vec![a, b]);
        let loved = read_loved_playlist(&list.to_string_lossy(), &library, &index);
        assert_eq!(loved.len(), 2);
    }

    #[test]
    fn the_liked_list_reaches_music_beside_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("Music");
        fs::create_dir_all(library.join("Artist")).unwrap();
        fs::create_dir_all(library.join("_Playlists/Mine")).unwrap();
        let source = library.to_string_lossy().into_owned();
        let index = index_with("Artist/01.flac", "Queen", "Night");
        let entry = Entry {
            folder: 0,
            rel_path: "Artist/01.flac".into(),
            artist: "Queen".into(),
            title: "Night".into(),
            album: String::new(),
            track_no: 1,
        };
        for (list, want) in [
            ("Liked.m3u8", "Artist\\01.flac"),
            ("_Playlists/Liked.m3u8", "..\\Artist\\01.flac"),
            ("_Playlists/Mine/Liked.m3u8", "..\\..\\Artist\\01.flac"),
        ] {
            let list = library.join(list);
            fs::write(&list, "x".repeat(9000)).unwrap();
            write_musicbee_playlist(&list, &[&entry], &Library::one(&source), false).unwrap();
            assert_eq!(
                fs::read_to_string(&list).unwrap(),
                format!("#EXTM3U\n{want}\n")
            );
            let read = read_loved_playlist(&list.to_string_lossy(), &Library::one(&source), &index);
            assert!(read.contains_key(&meta("Queen", "Night").0), "{want}");
        }
    }

    #[test]
    fn ipod_liked_songs_live_in_ipod_control_and_list_what_is_on_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let music = root.join("iPod_Control").join("Music");
        let on_ipod = crate::ipod::short_path("Artist/01.flac");
        fs::create_dir_all(music.join(&on_ipod).parent().unwrap()).unwrap();
        fs::write(music.join(&on_ipod), b"x").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let mut config = LikesConfig {
            device_kind: Some(PlayerKind::Ipod),
            ..stock_config(&root_s)
        };
        let vols = config_volumes(&config);
        assert_eq!(
            Path::new(&vols[0].playlist_path()),
            music.join(LIKED_PLAYLIST)
        );

        let mut index = index_with("Artist/01.flac", "Queen", "Night");
        index.add(Entry {
            folder: 0,
            rel_path: "Artist/02.flac".into(),
            artist: "Queen".into(),
            title: "Day".into(),
            album: String::new(),
            track_no: 2,
        });
        let mut state = State::default();
        for (artist, title) in [("Queen", "Night"), ("Queen", "Day")] {
            let (key, m) = meta(artist, title);
            state.liked.insert(key, m);
        }
        let views = gather(&config, &index, &state);
        let plan = build_plan(&config, &index, views.clone(), &state);
        // 02 is not on the iPod, and nothing puts it there
        assert_eq!(plan.playlist[&root_s], std::slice::from_ref(&on_ipod));
        assert_eq!(plan.off_device.len(), 1);

        // liked songs always on: listed too, the sync that follows copies it
        config.always_liked = true;
        let plan = build_plan(&config, &index, views, &state);
        let mut listed = plan.playlist[&root_s].clone();
        listed.sort();
        let mut want = vec![on_ipod.clone(), crate::ipod::short_path("Artist/02.flac")];
        want.sort();
        assert_eq!(listed, want);
        assert_eq!(plan.off_device.len(), 1);
    }

    /// A player's volume that is the library's counts as unplugged.
    #[test]
    fn likes_never_go_into_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("MUSIC")).unwrap();
        let root = tmp.path().to_string_lossy().into_owned();
        let mut config = stock_config(&root);
        assert_eq!(config_volumes(&config).len(), 1);
        config.source_dir = root;
        assert!(config_volumes(&config).is_empty());
        let mut state = State {
            path: tmp.path().join("state.json"),
            ..State::default()
        };
        let done = apply_plan(&config, &Plan::default(), &mut state, None, true);
        assert!(
            done.logs[0].contains("inside your music library"),
            "{:?}",
            done.logs
        );
    }

    #[test]
    fn stock_write_is_m3u_and_skips_cinder_import() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("MUSIC").join("Liked Songs.m3u8"), "old").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let config = stock_config(&root_s);
        let mut state = State {
            path: root.join("state.json"),
            ..State::default()
        };
        let mut plan = Plan::default();
        plan.playlist
            .insert(root_s.clone(), vec!["Artist/01.flac".into()]);
        plan.views.insert(
            "device".into(),
            SourceView {
                name: "device".into(),
                available: true,
                ..SourceView::default()
            },
        );
        apply_plan(&config, &plan, &mut state, None, false);
        let body = fs::read_to_string(root.join("MUSIC").join("Liked Songs.m3u")).unwrap();
        assert!(body.contains("Artist/01.flac"), "{body}");
        assert!(!root.join("MUSIC").join("Liked Songs.m3u8").exists());
        assert!(!root.join(DEVICE_IMPORT_TSV).exists());
        let stored = state
            .stock_playlist_paths
            .get(&stock_playlist_key("wm1a", "internal"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(stored, vec!["Artist/01.flac".to_string()]);
    }

    #[test]
    fn scrobble_log_uploads_listens_and_keeps_skips() {
        let text = "\
#AUDIOSCROBBLER/1.1
#TZ/UTC
Queen\tOpera\tNight\t1\t200\tL\t1700000000
\tOpera\tBlank Artist\t1\t200\tL\t1700000001
Queen\tOpera\t\t1\t200\tL\t1700000002
Queen\tOpera\tZero\t1\t200\tL\t0
Queen\tOpera\tSkipped\t1\t200\tS\t1700000003
";
        assert_eq!(count_uploadable_scrobbles(text), 1);
        let (header, entries) = parse_scrobbler_log(text);
        let uploadable: Vec<_> = entries
            .iter()
            .filter(|entry| is_uploadable_scrobble(entry))
            .collect();
        assert_eq!(uploadable.len(), 1);
        assert_eq!(uploadable[0].track, "Night");
        let remaining: Vec<_> = entries
            .into_iter()
            .filter(|entry| !is_uploadable_scrobble(entry))
            .collect();
        let body = scrobble_log_body(&header, &remaining);
        assert!(body.starts_with("#AUDIOSCROBBLER/1.1\n"), "{body}");
        assert!(body.contains("Skipped"), "{body}");
        assert!(body.contains("\tS\t"), "{body}");
        assert!(!body.contains("Night"), "{body}");
    }

    #[test]
    fn repriseos_log_parses_labels_and_round_trips() {
        let text = "\
#AUDIOSCROBBLER/1.1
#TZ/UTC
#CLIENT/RepriseOS
Queen\tOpera\tNight\t1\t200\tL\t1700000000
Queen\tOpera\tSkip\t2\t200\tS\t1700000300
";
        let (header, entries) = parse_scrobbler_log(text);
        assert_eq!(log_client(&header), Some("RepriseOS"));
        assert!(!log_time_zone_unknown(&header));
        assert_eq!(log_media_player(&header, true), "iPod (RepriseOS)");
        assert_eq!(log_media_player(&header, false), "Sony Walkman");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].duration_secs, 200);
        assert_eq!(entries[0].timestamp, 1_700_000_000);
        assert!(entries[0].mbid.is_empty());
        let mut seen = Vec::new();
        let (sent, err) = submit_scrobbles(&entries, "iPod (RepriseOS)", &mut |batch| {
            seen.extend(batch.iter().map(|l| l.media_player.clone()));
            Ok(batch.len())
        });
        assert!(err.is_none());
        assert_eq!(sent.len(), 1);
        assert_eq!(seen, vec!["iPod (RepriseOS)".to_string()]);
        let kept: Vec<_> = entries
            .into_iter()
            .filter(|e| !is_uploadable_scrobble(e))
            .collect();
        assert_eq!(
            scrobble_log_body(&header, &kept),
            "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/RepriseOS\nQueen\tOpera\tSkip\t2\t200\tS\t1700000300\n"
        );
    }

    #[test]
    fn rockbox_and_unknown_clients_on_an_ipod() {
        let rockbox = vec![
            "#TZ/UNKNOWN".to_string(),
            "#CLIENT/Rockbox ipod6g $Revision$".to_string(),
        ];
        assert!(log_time_zone_unknown(&rockbox));
        assert_eq!(log_media_player(&rockbox, true), "iPod (Rockbox)");
        assert_eq!(log_media_player(&[], true), "iPod");
        let rockwheel = vec!["#TZ/UTC".to_string(), "#CLIENT/RockWheel 3.0.0".to_string()];
        assert_eq!(log_media_player(&rockwheel, true), "iPod (RockWheel)");
        assert_eq!(log_client(&["#CLIENT/ ".to_string()]), None);
    }

    #[test]
    fn scrobble_submit_batches_and_stops_at_first_failure() {
        let mut text = String::from("#AUDIOSCROBBLER/1.1\n");
        for i in 0..250 {
            text.push_str(&format!(
                "A\tAlb\tT{i}\t{}\t180\tL\t{}\n",
                i % 12 + 1,
                1_700_000_000 + i
            ));
        }
        text.push_str("A\tAlb\tOld\t1\t180\tL\t86400\n");
        text.push_str("A\tAlb\tSkip\t1\t180\tS\t1700009999\n");
        let (_, entries) = parse_scrobbler_log(&text);
        let mut calls = 0;
        let (sent, err) = submit_scrobbles(&entries, "", &mut |batch| {
            calls += 1;
            assert!(batch.len() <= crate::listenbrainz::LISTEN_BATCH);
            assert_eq!(batch[0].duration_secs, 180);
            if calls == 2 {
                Err(LbError("boom".into()))
            } else {
                Ok(batch.len())
            }
        });
        assert_eq!(calls, 2);
        assert_eq!(sent.len(), 100);
        assert!(err.is_some());

        let (sent, err) = submit_scrobbles(&entries, "", &mut |batch| Ok(batch.len()));
        assert!(err.is_none());
        assert_eq!(sent.len(), 250, "pre-2002 and skipped rows are not sent");
    }

    #[test]
    fn scrobble_log_round_trips_track_number_duration_and_mbid() {
        let text = "#AUDIOSCROBBLER/1.1\nA\tB\tC\t3\t215\tL\t1700000000\ta1b2c3d4-0000-1111-2222-333344445555\n";
        let (header, entries) = parse_scrobbler_log(text);
        assert_eq!(scrobble_log_body(&header, &entries), text);
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    #[test]
    fn shared_index_is_reused_until_the_library_changes() {
        let cache = IndexCache::new();
        let key = |source: &str, generation: u64| IndexKey {
            library: Library::one(source),
            generation,
            changed_at: 1.0,
            file_count: 10,
        };
        let mut builds = 0;
        let mut build = || {
            builds += 1;
            LibraryIndex::default()
        };
        let a = cache.get(key("/lib", 1), &mut build);
        let b = cache.get(key("/lib", 1), &mut build);
        assert!(Arc::ptr_eq(&a, &b));
        // a write to the library's rows
        let c = cache.get(key("/lib", 2), &mut build);
        assert!(!Arc::ptr_eq(&b, &c));
        // another library
        cache.get(key("/other", 2), &mut build);
        // another process re-indexed it (same generation here)
        let mut moved = key("/other", 2);
        moved.file_count = 11;
        cache.get(moved, &mut build);
        assert_eq!(builds, 4);
    }

    #[test]
    fn liked_albums_takes_one_track_per_album_device_first() {
        let entry = |rel: &str| Entry {
            folder: 0,
            rel_path: rel.into(),
            artist: String::new(),
            title: String::new(),
            album: String::new(),
            track_no: 0,
        };
        let mut plan = Plan::default();
        for (key, rel) in [
            ("a", "Aurora Vale/Night Ferry/01.mp3"),
            ("b", "Aurora Vale/Night Ferry/02.mp3"),
            ("c", "Static Gardens/Overgrown/03.mp3"),
            ("d", "Mira Okonkwo/Field Notes/01.mp3"),
        ] {
            plan.matched.insert(key.into(), entry(rel));
        }
        plan.sinks.insert(
            "device".into(),
            SinkPlan {
                add: vec!["a".into(), "b".into(), "c".into(), "zz".into()],
                ..SinkPlan::default()
            },
        );
        plan.sinks.insert(
            "listenbrainz".into(),
            SinkPlan {
                add: vec!["d".into()],
                ..SinkPlan::default()
            },
        );
        assert_eq!(
            plan.liked_albums(10),
            vec![
                "Aurora Vale/Night Ferry/01.mp3",
                "Static Gardens/Overgrown/03.mp3"
            ]
        );
        assert_eq!(plan.liked_albums(1).len(), 1);
        plan.sinks.remove("device");
        assert_eq!(
            plan.liked_albums(10),
            vec!["Mira Okonkwo/Field Notes/01.mp3"]
        );
    }
}

#[cfg(test)]
mod zune_tests {
    use super::*;
    use crate::zune::stats::{BROKEN_HEART, HEART};
    use crate::zune::track::DeviceTrack;

    fn t(handle: u32, artist: &str, title: &str, rating: u8) -> DeviceTrack {
        DeviceTrack {
            handle,
            artist: artist.into(),
            title: title.into(),
            rating,
            ..DeviceTrack::default()
        }
    }

    fn meta(artist: &str, title: &str) -> TrackMeta {
        TrackMeta {
            artist: artist.into(),
            title: title.into(),
            when: 0,
        }
    }

    #[test]
    fn likes_become_hearts_and_broken_hearts_stay() {
        let tracks = [
            t(1, "Oasis", "Wonderwall", 0), // liked: gets a heart
            t(2, "Oasis", "Don’t Look Back in Anger", HEART), // liked, hearted already
            t(3, "Madvillain", "The Illest Villains", BROKEN_HEART), // liked elsewhere: kept
            t(4, "Oasis", "Hello", HEART),  // no longer liked: heart off
            t(5, "Oasis", "Roll With It", 0), // nothing to do
        ];
        let mut podcast = t(6, "Show", "Episode", 0);
        podcast.podcast = true;
        let desired: BTreeMap<String, TrackMeta> = [
            meta("Oasis", "Wonderwall"),
            meta("Oasis", "Don't Look Back in Anger"),
            meta("Madvillain", "The Illest Villains"),
            meta("Show", "Episode"),
        ]
        .into_iter()
        .map(|m| (track_key(&m.artist, &m.title), m))
        .collect();
        let mut all = tracks.to_vec();
        all.push(podcast);
        let keys = zune_keys(&all, &desired);
        assert!(!keys.contains_key(&6), "podcasts are left out");
        let (changes, kept_broken) = zune_heart_changes(&keys, &desired);
        assert_eq!(changes, [(1, HEART), (4, 0)]);
        assert_eq!(kept_broken, 1);
    }

    #[test]
    fn a_zune_hearts_view_reads_as_likes() {
        let tracks = [
            t(1, "Oasis", "Wonderwall", HEART),
            t(2, "Oasis", "Hello", BROKEN_HEART),
        ];
        let keys = zune_keys(&tracks, &BTreeMap::new());
        let liked: Vec<String> = keys
            .into_values()
            .filter(|(_, _, r)| *r == HEART)
            .map(|(_, m, _)| m.title)
            .collect();
        assert_eq!(liked, ["Wonderwall"]);
    }

    #[test]
    fn replayed_hearts_read_as_likes_and_follow_them() {
        let tracks = crate::zune::track::classic_tracks();
        let keys = zune_keys(&tracks, &BTreeMap::new());
        assert_eq!(keys.len(), 9, "the podcast is left out");
        let mut hearted: Vec<&str> = keys
            .values()
            .filter(|(_, _, r)| *r == HEART)
            .map(|(_, m, _)| m.title.as_str())
            .collect();
        hearted.sort();
        assert_eq!(hearted, ["Title 11", "Title 22"]);

        // liked elsewhere now: one other track, and neither hearted one
        let desired: BTreeMap<String, TrackMeta> = [meta("Artist 9", "Title 7")]
            .into_iter()
            .map(|m| (track_key(&m.artist, &m.title), m))
            .collect();
        let keys = zune_keys(&tracks, &desired);
        let (changes, kept_broken) = zune_heart_changes(&keys, &desired);
        assert_eq!(
            changes,
            [(0x0100_010e, HEART), (0x0100_0148, 0), (0x0100_0240, 0)]
        );
        assert_eq!(kept_broken, 0);
    }

    #[test]
    fn zune_plays_upload_as_the_zune() {
        let (header, _) = parse_scrobbler_log(crate::zune::stats::LOG_HEADER);
        assert_eq!(log_media_player(&header, false), "Zune");
    }
}

#[cfg(test)]
mod unmatched_tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;

    /// A ListenBrainz on localhost that knows no recording: `{}` to every
    /// request. Returns its address and how many requests it has had.
    fn no_match_server() -> (String, Arc<AtomicUsize>) {
        server("{}")
    }

    /// Reads all of it: a client whose words are left unread sees a broken
    /// connection, and asks again.
    fn read_request(conn: &mut std::net::TcpStream) {
        let mut lines = BufReader::new(conn);
        let (mut line, mut length) = (String::new(), 0);
        while lines.read_line(&mut line).is_ok_and(|n| n > 0) && !line.trim().is_empty() {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            line.clear();
        }
        let _ = lines.read_exact(&mut vec![0; length]);
    }

    /// One that gives this answer to every request.
    fn server(answer: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                read_request(&mut conn);
                counted.fetch_add(1, Ordering::SeqCst);
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        (addr, hits)
    }

    fn love_plan(keys: &[(&str, &str)]) -> Plan {
        let desired: BTreeMap<String, TrackMeta> = keys
            .iter()
            .map(|(a, t)| {
                (
                    track_key(a, t),
                    TrackMeta {
                        artist: a.to_string(),
                        title: t.to_string(),
                        when: 0,
                    },
                )
            })
            .collect();
        let mut plan = Plan {
            desired: desired.clone(),
            ..Plan::default()
        };
        plan.views.insert(
            "listenbrainz".into(),
            SourceView {
                name: "listenbrainz".into(),
                available: true,
                ..SourceView::default()
            },
        );
        plan.sinks.insert(
            "listenbrainz".into(),
            SinkPlan {
                add: desired.keys().cloned().collect(),
                enabled: true,
                ..SinkPlan::default()
            },
        );
        plan
    }

    /// The answer to a question asked before the session is used, and
    /// ListenBrainz is not asked twice. Without one, the session asks.
    #[test]
    fn loves_asked_for_ahead_are_the_ones_used() {
        let tmp = tempfile::tempdir().unwrap();
        let (api, hits) = server(
            r#"{"total_count": 1, "feedback": [{"score": 1, "recording_mbid": "m-1",
                "track_metadata": {"artist_name": "CHEWIE", "track_name": "Language"}}]}"#,
        );
        let client = || {
            ListenBrainz::new(&Credentials {
                listenbrainz_token: "t".into(),
                listenbrainz_user: "u".into(),
                listenbrainz_url: api.clone(),
                ..Credentials::default()
            })
        };
        let session = |on: bool, asked: Option<AskedLoves>| Session {
            config: LikesConfig {
                listenbrainz_enabled: on,
                device_playlist: false,
                device_import: false,
                internal_root: tmp.path().to_string_lossy().into_owned(),
                ..LikesConfig::default()
            },
            state: State {
                path: tmp.path().join("state.json"),
                ..State::default()
            },
            index: Some(Arc::new(LibraryIndex::default())),
            listenbrainz: client(),
            asked,
            plan: None,
        };
        let key = track_key("CHEWIE", "Language");
        let asked_so_far = || hits.load(Ordering::SeqCst);

        let mut s = session(true, client().map(AskedLoves::ask_with));
        for asked in [1, 2] {
            let view = &s.refresh(&mut |_| {}).views["listenbrainz"];
            assert!(view.available && view.tracks.contains_key(&key));
            assert_eq!(view.note, "as u");
            // the second refresh is a new question
            assert_eq!(asked_so_far(), asked);
        }
        // the client came back, and knows the song: no lookup before this
        let mut lb = s.listenbrainz.take().unwrap();
        lb.unlove("CHEWIE", "Language").unwrap();
        assert_eq!(asked_so_far(), 3);

        let mut off = session(false, None);
        let view = &off.refresh(&mut |_| {}).views["listenbrainz"];
        assert_eq!(view.note, "disabled in settings");
        assert!(off.listenbrainz.is_some());
        assert_eq!(asked_so_far(), 3);
    }

    #[test]
    fn likes_without_a_musicbrainz_match_wait_a_month() {
        let tmp = tempfile::tempdir().unwrap();
        let (api, hits) = no_match_server();
        let creds = Credentials {
            listenbrainz_token: "t".into(),
            listenbrainz_user: "u".into(),
            listenbrainz_url: api,
            ..Credentials::default()
        };
        let config = LikesConfig {
            listenbrainz_enabled: true,
            musicbee_export_playlist: false,
            device_playlist: false,
            device_import: false,
            internal_root: tmp.path().to_string_lossy().into_owned(),
            ..LikesConfig::default()
        };
        let mut state = State {
            path: tmp.path().join("state.json"),
            ..State::default()
        };
        let plan = love_plan(&[("CHEWIE", "Crosshairs"), ("CHEWIE", "Language")]);

        let mut lb = ListenBrainz::new(&creds).unwrap();
        let first = apply_plan(&config, &plan, &mut state, Some(&mut lb), false);
        assert_eq!((first.loved, first.unmatched), (0, 2), "{:?}", first.logs);
        assert!(
            first.listenbrainz_failed.is_empty(),
            "not counted as failures"
        );
        assert!(
            first.logs.iter().any(
                |l| l.contains("2 like(s) have no MusicBrainz match; tried again in 30 day(s)")
            ),
            "{:?}",
            first.logs
        );
        assert_eq!(state.unmatched.len(), 2);
        let asked = hits.load(Ordering::SeqCst);
        assert_eq!(asked, 2, "one lookup each");

        // the next sync asks nothing
        let mut lb = ListenBrainz::new(&creds).unwrap();
        let again = apply_plan(&config, &plan, &mut state, Some(&mut lb), false);
        assert_eq!(again.unmatched, 2);
        assert_eq!(hits.load(Ordering::SeqCst), asked);

        // a month later they are tried again
        for at in state.unmatched.values_mut() {
            *at -= RETRY_UNMATCHED_SECS;
        }
        let mut lb = ListenBrainz::new(&creds).unwrap();
        apply_plan(&config, &plan, &mut state, Some(&mut lb), false);
        assert_eq!(hits.load(Ordering::SeqCst), asked + 2);

        // one no longer liked is forgotten
        let fewer = love_plan(&[("CHEWIE", "Language")]);
        let mut lb = ListenBrainz::new(&creds).unwrap();
        apply_plan(&config, &fewer, &mut state, Some(&mut lb), false);
        assert_eq!(
            state.unmatched.keys().cloned().collect::<Vec<_>>(),
            [track_key("CHEWIE", "Language")]
        );
    }

    #[test]
    fn a_like_with_no_artist_is_not_sent() {
        let tmp = tempfile::tempdir().unwrap();
        let (api, hits) = no_match_server();
        let creds = Credentials {
            listenbrainz_token: "t".into(),
            listenbrainz_user: "u".into(),
            listenbrainz_url: api,
            ..Credentials::default()
        };
        let config = LikesConfig {
            listenbrainz_enabled: true,
            musicbee_export_playlist: false,
            device_playlist: false,
            device_import: false,
            internal_root: tmp.path().to_string_lossy().into_owned(),
            ..LikesConfig::default()
        };
        let mut state = State {
            path: tmp.path().join("state.json"),
            ..State::default()
        };
        let plan = love_plan(&[("", "100 Years")]);
        let mut lb = ListenBrainz::new(&creds).unwrap();
        let r = apply_plan(&config, &plan, &mut state, Some(&mut lb), false);
        assert_eq!((r.no_artist, r.listenbrainz_failed.len()), (1, 0));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(
            r.logs
                .iter()
                .any(|l| l.contains("1 like(s) have no artist")),
            "{:?}",
            r.logs
        );
    }

    #[test]
    fn likes_with_a_track_number_on_the_artist_are_dropped_when_their_twin_is_liked() {
        let m = |a: &str, t: &str| {
            (
                track_key(a, t),
                TrackMeta {
                    artist: a.into(),
                    title: t.into(),
                    when: 0,
                },
            )
        };
        let mut state = State {
            liked: [
                m("01 Courtney Barnett", "Elevator Operator"),
                m("Courtney Barnett", "Elevator Operator"),
                m("02 Courtney Barnett", "Pedestrian At Best"), // no twin: kept
                m("311", "Down"),                               // a band, not a number
                m("10cc", "I'm Not in Love"),
                m("", "Elevator Operator"), // its twin has the artist: dropped
                m("", "Lonely Title"),      // no twin: kept
            ]
            .into(),
            ..State::default()
        };
        state.set_snapshot("musicbee", state.liked.clone());
        assert_eq!(drop_numbered_twins(&mut state), 2);
        assert!(!state
            .liked
            .contains_key(&track_key("01 Courtney Barnett", "Elevator Operator")));
        assert!(!state
            .liked
            .contains_key(&track_key("", "Elevator Operator")));
        assert!(state.liked.contains_key(&track_key("", "Lonely Title")));
        assert_eq!(state.liked.len(), 5);
        assert_eq!(state.snapshot("musicbee").keys.len(), 5);
        assert_eq!(without_track_number(&track_key("311", "Down")), None);
        assert_eq!(without_track_number(&track_key("10cc", "x")), None);
    }
}

#[cfg(test)]
mod real_state {
    /// Reads your likes state (`paths::likes_state_path`) and says what loading
    /// it drops; saves nothing. Set SONY_SYNC_ROOT to your data folder.
    #[test]
    #[ignore = "reads your likes state in SONY_SYNC_ROOT"]
    fn loading_your_state_drops_the_numbered_twins() {
        let path = crate::paths::likes_state_path();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let before = raw["liked"].as_object().unwrap().len();
        let state = super::State::load(&path);
        println!(
            "{}: {before} liked, {} after loading",
            path.display(),
            state.liked.len()
        );
    }
}

#[cfg(test)]
mod zune_hearts_follow_objects {
    use super::*;

    fn m(t: &str) -> (String, TrackMeta) {
        (
            track_key("Alkaline Trio", t),
            TrackMeta {
                artist: "Alkaline Trio".into(),
                title: t.into(),
                when: 0,
            },
        )
    }

    #[test]
    fn only_a_heart_taken_off_the_same_track_object_is_an_unlike() {
        let config = LikesConfig {
            device_kind: Some(PlayerKind::Zune),
            device_id: "zune-hd".into(),
            listenbrainz_enabled: false,
            musicbee_export_playlist: false,
            ..LikesConfig::default()
        };
        let liked: BTreeMap<String, TrackMeta> =
            [m("Private Eye"), m("Radio"), m("Crawl"), m("Armageddon")].into();
        let mut state = State {
            liked: liked.clone(),
            ..State::default()
        };
        state.set_snapshot("device:zune-hd", liked.clone());
        state.zune_handles.insert(
            "device:zune-hd".into(),
            [
                (m("Private Eye").0, 1),
                (m("Radio").0, 2),
                (m("Crawl").0, 3),
                (m("Armageddon").0, 4),
            ]
            .into(),
        );
        // now: Private Eye still hearted; Radio on the same object, heart taken
        // off; Crawl sent again (a new object, no rating); Armageddon not on it
        let view = SourceView {
            name: "device".into(),
            available: true,
            tracks: [m("Private Eye")].into(),
            handles: Some(
                [
                    (m("Private Eye").0, 1),
                    (m("Radio").0, 2),
                    (m("Crawl").0, 30),
                ]
                .into(),
            ),
            ..SourceView::default()
        };
        let views: BTreeMap<String, SourceView> = SOURCES
            .iter()
            .map(|n| {
                (
                    n.to_string(),
                    SourceView {
                        name: n.to_string(),
                        ..SourceView::default()
                    },
                )
            })
            .chain([("device".to_string(), view)])
            .collect();
        let plan = build_plan(&config, &LibraryIndex::default(), views, &state);
        let mut kept: Vec<&str> = plan.desired.values().map(|t| t.title.as_str()).collect();
        kept.sort();
        assert_eq!(
            kept,
            ["Armageddon", "Crawl", "Private Eye"],
            "only Radio was un-hearted"
        );
    }
}

#[cfg(test)]
mod musicbee_playlist_tests {
    use super::*;

    #[test]
    fn tracks_are_relative_to_the_playlist_when_the_library_is_beside_or_below_it() {
        let tmp = tempfile::tempdir().unwrap();
        let music = tmp.path().join("Music");
        let other = tmp.path().join("Playlists");
        fs::create_dir_all(&music).unwrap();
        // no such file: the paths come from the catalog alone
        let entry = Entry {
            folder: 0,
            rel_path: "AFI/Sing the Sorrow/01 Miseria Cantare.flac".into(),
            artist: "AFI".into(),
            title: "Miseria Cantare".into(),
            album: "Sing the Sorrow".into(),
            track_no: 1,
        };
        let source = music.to_string_lossy().into_owned();
        let track = "AFI\\Sing the Sorrow\\01 Miseria Cantare.flac";
        let line = |list: PathBuf| {
            write_musicbee_playlist(&list, &[&entry], &Library::one(&source), false).unwrap();
            fs::read_to_string(list)
                .unwrap()
                .lines()
                .nth(1)
                .unwrap()
                .to_string()
        };
        assert_eq!(line(music.join("Liked.m3u8")), track);
        assert_eq!(
            line(tmp.path().join("Liked.m3u8")),
            format!("Music\\{track}")
        );
        let far = line(other.join("Liked.m3u8"));
        assert_eq!(far, format!("{}\\{track}", source.replace('/', "\\")));
    }
}
