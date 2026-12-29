//! What is on a player, what goes on it, and the copies that takes.
//! Working it out is in the parent module.

use std::collections::{HashMap, HashSet};

use super::result::SyncResult;
use crate::catalog;
use crate::storage;

#[derive(Clone, Debug, Default)]
pub struct FileEntry {
    pub rel_path: String,
    pub size: u64,
    pub mtime: f64,
    pub content_key: String,
    /// Which of the library's folders it is in (`library::Library`).
    pub folder: usize,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceScan {
    pub root: String,
    pub files: HashMap<String, (u64, f64)>,
    pub content_keys: HashMap<String, String>,
    pub artist_files: HashMap<String, Vec<String>>,
    pub playlists: HashSet<String>,
    /// Walkman: the pictures and `.nfo` files on it (folded rels) and
    /// their sizes. Not in `files`, which is music only.
    pub companions: HashMap<String, u64>,
}

impl DeviceScan {
    /// The bytes a sync may replace: the music, and what goes with it.
    pub fn total_size(&self) -> u64 {
        let music: u64 = self.files.values().map(|(s, _)| *s).sum();
        music + self.companions.values().sum::<u64>()
    }
    pub fn lookup(&self, rel: &str) -> Option<(u64, f64)> {
        let folded = storage::fold_rel(rel);
        self.files
            .get(&folded)
            .copied()
            .or_else(|| self.files.get(rel).copied())
            .or_else(|| self.companions.get(&folded).map(|size| (*size, 0.0)))
    }
    pub fn rel_for_key(&self, key: &str) -> Option<String> {
        self.content_keys
            .iter()
            .find(|(_, v)| *v == key)
            .map(|(k, _)| k.clone())
    }
}

#[derive(Clone, Debug, Default)]
pub struct LibraryPlan {
    pub assignments: HashMap<String, String>,
    pub source_files: HashMap<String, Vec<FileEntry>>,
    pub source_artists: HashSet<String>,
    pub playlist: HashMap<String, Vec<String>>,
    pub playlist_drive: HashMap<String, String>,
    pub desired_files: HashSet<String>,
    /// iPod: library files outside the assigned folders that a playlist on
    /// the device needs.
    pub extra_files: Vec<FileEntry>,
    /// Walkman: the pictures and `.nfo` files in the folders of the
    /// planned songs, and in the folders those are in.
    pub companions: Vec<FileEntry>,
    /// iPod: every track a device playlist references (folded rel paths).
    pub playlist_refs: HashSet<String>,
    /// iPod: files are stored under short `Fnn/NAME` paths, not library paths.
    pub short_names: bool,
    /// Why each file chosen by a selection is on the player (folded rel ->
    /// the rule), for Preview. Empty for a whole-library sync.
    pub why: HashMap<String, String>,
    /// Walkman: the Navidrome playlists chosen for it (from the playlist
    /// cache), tracks as library paths. None when nothing is cached: the
    /// Navidrome playlists already on the player are kept as they are.
    pub remote_playlists: Option<Vec<RemotePlaylist>>,
    /// The library playlist folder was read for this plan, so `playlist` is
    /// every library playlist chosen for the player. False when it could not
    /// be read: the playlists already on the player are kept as they are.
    pub library_playlists_read: bool,
    /// iPod: library files moved or renamed since they were copied (folded
    /// library rel -> the device rel the copy is still under), so the copy is
    /// renamed into place instead of deleted and copied again.
    pub moves: HashMap<String, String>,
    /// Zune: files on it (folded rels) to send again, unchanged, as the
    /// player's format for lossless music was changed (`zune_reconvert`).
    pub reconvert: HashSet<String>,
    /// Over Wi-Fi: bytes left out as they do not fit in what is free now.
    pub no_room: u64,
}

/// A Navidrome playlist written to a Walkman because its selection chose it.
#[derive(Clone, Debug, Default)]
pub struct RemotePlaylist {
    pub name: String,
    pub id: String,
    /// `<name>.m3u8` (Cinder, Android); a stock Walkman names its own.
    pub file_name: String,
    pub tracks: Vec<String>,
}

impl LibraryPlan {
    /// Where a library file goes on the player, relative to its music folder.
    pub fn device_rel(&self, rel: &str) -> String {
        if self.short_names {
            crate::ipod::short_path(rel)
        } else {
            rel.to_string()
        }
    }

    /// The playlists for a Zune, file name → tracks: the library's and the
    /// Navidrome ones chosen for it. And whether that is every one chosen:
    /// false when a source could not be read, so the ones on it stay.
    pub fn zune_playlists(&self) -> (HashMap<String, Vec<String>>, bool) {
        let mut all = self.playlist.clone();
        for r in self.remote_playlists.iter().flatten() {
            all.insert(r.file_name.clone(), r.tracks.clone());
        }
        let read = self.library_playlists_read && self.remote_playlists.is_some();
        (all, read)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyOp {
    #[default]
    Add,
    Replace,
    Adopt,
}

impl CopyOp {
    pub fn mark(self) -> &'static str {
        match self {
            CopyOp::Add => "+",
            CopyOp::Replace | CopyOp::Adopt => "~",
        }
    }

    pub(super) fn transfer_rank(self) -> u8 {
        match self {
            CopyOp::Adopt => 0,
            CopyOp::Replace => 1,
            CopyOp::Add => 2,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CopyJob {
    pub src: String,
    pub dst: String,
    /// Path on the player, relative to its music folder.
    pub rel_path: String,
    /// Library path, when the player stores it under another name (iPod).
    pub source_rel: String,
    pub transfer_bytes: u64,
    pub source_mtime: f64,
    pub content_key: String,
    pub adopt_from: String,
    pub op: CopyOp,
}

impl CopyJob {
    pub fn progress_label(&self) -> String {
        format!("{} {}", self.op.mark(), self.library_rel())
    }
    /// A picture or an `.nfo` file, not music.
    pub fn is_companion(&self) -> bool {
        let rel = self.library_rel();
        storage::is_companion(rel.rsplit(['/', '\\']).next().unwrap_or(rel))
    }
    /// The library path (what the user recognises).
    pub fn library_rel(&self) -> &str {
        if self.source_rel.is_empty() {
            &self.rel_path
        } else {
            &self.source_rel
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub plan: Option<LibraryPlan>,
    pub result: SyncResult,
    pub device_scans: HashMap<String, DeviceScan>,
    pub dest_walked: bool,
    /// The library was walked for this report (not only read from the catalog).
    pub library_walked: bool,
    pub source_total_bytes: u64,
    pub catalog_coverage: HashMap<String, Option<catalog::VolumeInfo>>,
    pub stale_files: Vec<String>,
    /// Files on the player (folded) that the library's index does not have,
    /// from folders this computer cannot tell apart: they may still be in the
    /// library, so they are not in `stale_files` ([`storage::CaseTwins`]).
    pub kept_twins: HashSet<String>,
    /// What to say about those folders; empty when there are none.
    pub twin_warnings: Vec<String>,
    /// Songs that two of the library's folders have at the same path; the
    /// first folder's are used.
    pub doubles: Vec<String>,
    /// Why there is no plan; empty when there is one.
    pub blocked: String,
    /// iPod: the name each `Fnn/` file on the player goes by in the library
    /// (folded device rel -> library rel), so Preview groups by album. Files
    /// this app put there whose library file is gone are named from their
    /// tags. Empty on other players.
    pub device_names: HashMap<String, String>,
}
