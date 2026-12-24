//! Library plan, copy jobs, skip-if-present, cleanup.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::catalog::{self, Catalog, FileRow, RefreshOpts};
use crate::credentials::Credentials;
use crate::manifest::Manifest;
use crate::storage;
use crate::target::{self, Guard};
use crate::util::{atomic, clock, format, ProgressFn};
use crate::walkman::{self, DetectedDevice, SyncSettings};

pub mod confirmed;
#[cfg(test)]
mod today_tests;

const MANAGED_PLAYLISTS: &[&str] = &["liked songs.m3u8", "liked songs.m3u"];

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub settings: SyncSettings,
    /// ListenBrainz + AudioMuse accounts, saved per computer user (Settings).
    pub credentials: Credentials,
    pub new_walkman: String,
    /// Players found by the last detection (Devices screen).
    pub detected: Vec<DetectedDevice>,
}

impl AppConfig {
    pub fn load() -> Self {
        let mut cfg = Self::load_without_detect();
        cfg.refresh_drives();
        cfg
    }

    /// Read settings and `.env` without touching USB/ADB. The TUI uses this so the
    /// first frame can paint before drive detection and the library walk.
    pub fn load_without_detect() -> Self {
        crate::paths::load_dotenv();
        let settings = SyncSettings::load();
        Self {
            settings,
            credentials: Credentials::load(),
            new_walkman: String::new(),
            detected: Vec::new(),
        }
    }

    pub fn source_dir(&self) -> String {
        walkman::resolve_library_path(&self.settings.source_dir)
    }
    pub fn playlist_dir(&self) -> String {
        walkman::resolve_library_path(&self.settings.playlist_dir)
    }
    pub fn internal_drive(&self) -> String {
        self.settings.internal_drive()
    }
    pub fn sd_drive(&self) -> String {
        self.settings.sd_drive()
    }
    pub fn dest_drive(&self) -> String {
        walkman::pick_dest(
            &self.settings.dest(),
            &self.internal_drive(),
            &self.sd_drive(),
        )
    }
    /// What this player's folders are checked against before a write.
    pub fn guard(&self) -> Guard {
        self.guard_for(self.settings.active_profile())
    }
    fn guard_for(&self, profile: Option<&walkman::DeviceProfile>) -> Guard {
        Guard {
            library: vec![self.source_dir(), self.playlist_dir()],
            allow_same_volume: profile.is_some_and(|p| p.allow_same_volume),
        }
    }
    /// Why nothing may be written to the folder music goes to; `None` when it
    /// may. Every step that changes the player asks again, just before.
    pub fn target_refusal(&self) -> Option<String> {
        let dest = self.dest_drive();
        if dest.is_empty() {
            // paths on it would be ones in the folder the app was started from
            return Some(self.no_target().into());
        }
        self.refusal_for(&dest)
    }
    /// What to do about a player without a folder to sync to.
    fn no_target(&self) -> &'static str {
        if self.dest_choice() == walkman::DEST_SD {
            "Music goes to this player's SD card, and none was found. Put the card in, or change Settings > Player > Copy music to."
        } else {
            "No player to sync to was found. Plug it in, or set Settings > Player > Music folder on it."
        }
    }
    pub fn refusal_for(&self, path: &str) -> Option<String> {
        self.guard().refusal(path).map(|r| r.to_string())
    }
    /// Where a sync writes, in full: `/Volumes/WALKMAN/MUSIC on volume WALKMAN`.
    pub fn target_line(&self) -> String {
        let dest = self.dest_drive();
        match storage::label(&dest) {
            _ if dest.is_empty() => "no player".into(),
            label if label.is_empty() => dest,
            label => format!("{dest} on volume {label}"),
        }
    }
    /// No sync has written there yet, as far as its files tell.
    pub fn target_is_new(&self) -> bool {
        let dest = self.dest_drive();
        !dest.is_empty()
            && matches!(
                storage::scheme(&dest),
                storage::Scheme::Fs | storage::Scheme::Adb
            )
            && !storage::exists(&Manifest::path_for(&dest))
    }
    pub fn other_drive(&self) -> String {
        let dest = self.dest_drive();
        if storage::fold_path(&dest) == storage::fold_path(&self.internal_drive()) {
            self.sd_drive()
        } else {
            self.internal_drive()
        }
    }
    pub fn is_android(&self) -> bool {
        self.settings.device_kind() == walkman::KIND_ANDROID
    }
    pub fn is_cinder(&self) -> bool {
        self.settings.device_kind() == walkman::KIND_CINDER
    }
    pub fn is_stock(&self) -> bool {
        self.settings.device_kind() == walkman::KIND_STOCK
    }
    pub fn is_ipod(&self) -> bool {
        self.settings.device_kind() == walkman::KIND_IPOD
    }
    /// Zune: lossless music goes on as WMA Lossless (else AAC 256k).
    pub fn zune_lossless(&self) -> bool {
        self.is_zune()
            && self
                .settings
                .active_profile()
                .is_some_and(|p| p.zune_lossless)
    }
    pub fn is_zune(&self) -> bool {
        self.settings.device_kind() == walkman::KIND_ZUNE
    }
    /// The active iPod's firmware sub-type (None when it is not an iPod).
    pub fn ipod_firmware(&self) -> Option<crate::ipod::Firmware> {
        self.settings.ipod_firmware()
    }
    /// iPod whose music goes under short `Fnn/NAME` paths (in `iPod_Control`).
    pub fn ipod_short_names(&self) -> bool {
        self.is_ipod() && crate::ipod::uses_short_names(&self.internal_drive())
    }
    pub fn dest_is_connected(&self) -> bool {
        let d = self.dest_drive();
        !d.is_empty() && storage::isdir(&d)
    }
    pub fn dest_is_internal(&self) -> bool {
        storage::fold_path(&self.dest_drive()) == storage::fold_path(&self.internal_drive())
    }
    pub fn device_name(&self) -> String {
        self.settings.device_name()
    }
    pub fn persist(&self) -> std::io::Result<()> {
        self.settings.save()
    }

    pub fn dest_choice(&self) -> String {
        self.settings.dest()
    }
    pub fn set_dest(&mut self, dest: &str) {
        self.settings.active_profile_mut().dest = dest.to_string();
    }
    pub fn set_device_kind(&mut self, kind: &str) {
        self.settings.active_profile_mut().device_kind = kind.to_string();
    }
    pub fn set_device_name(&mut self, name: &str) {
        self.settings.active_profile_mut().name = name.to_string();
    }
    pub fn set_internal_drive(&mut self, path: &str) {
        self.settings.active_profile_mut().internal_drive = path.to_string();
        self.settings.auto_detect_drives = false;
    }
    pub fn set_sd_drive(&mut self, path: &str) {
        self.settings.active_profile_mut().sd_drive = path.to_string();
        self.settings.auto_detect_drives = false;
    }
    pub fn set_internal_max_gb(&mut self, value: f64) {
        self.settings.active_profile_mut().internal_max_gb = value;
    }
    pub fn set_sd_max_gb(&mut self, value: f64) {
        self.settings.active_profile_mut().sd_max_gb = value;
    }
    /// First run only: copy a Walkman's `listen_sources.conf` into the computer's
    /// credentials file. After that the device is never read for credentials.
    pub fn import_device_credentials(&mut self) {
        if crate::credentials::import_first_run(&self.internal_drive(), &self.sd_drive()) {
            self.credentials = Credentials::load();
        }
    }

    /// Every player plugged in now. One marked volume (or none) is found the
    /// same way as before multi-device support; two or more are listed each.
    pub fn detect_devices(&self) -> Vec<DetectedDevice> {
        let _look = walkman::OneLook::start();
        self.look_for_devices().0
    }

    /// [`Self::detect_devices`], and the volumes that may be the SD card.
    fn look_for_devices(&self) -> (Vec<DetectedDevice>, Vec<String>) {
        let volumes = walkman::without_refused(walkman::mounted_volumes(), &self.guard());
        let (mut found, unsure) = self.detect_volume_devices(&volumes);
        found.extend(detect_zunes());
        (found, unsure)
    }

    fn detect_volume_devices(
        &self,
        volumes: &[walkman::VolumeCandidate],
    ) -> (Vec<DetectedDevice>, Vec<String>) {
        if walkman::marked_volumes(volumes) >= 2 {
            let found = walkman::detect_marked_devices(volumes, &self.settings);
            return (found, Vec::new());
        }
        // An iPod keeps its music in `Music/`, like an Android Walkman.
        let android = self.is_android() || self.is_ipod();
        let look = |android| {
            let found = walkman::detect_walkman_paths(volumes, &self.settings, android);
            ((found.internal, found.sd), found.unsure)
        };
        let (mut paths, unsure) = look(android);
        if paths.0.is_empty() && paths.1.is_empty() {
            paths = storage::detect_android_mounts();
        }
        if android
            && walkman::infer_device_kind(&paths.0, &paths.1) == walkman::KIND_CINDER
            && !storage::is_remote(&paths.0)
            && !storage::is_remote(&paths.1)
        {
            let (cinder_paths, _) = look(false);
            if !cinder_paths.0.is_empty() || !cinder_paths.1.is_empty() {
                paths = cinder_paths;
            }
        }
        if paths.0.is_empty() && paths.1.is_empty() {
            return (Vec::new(), unsure);
        }
        let kind = walkman::infer_device_kind(&paths.0, &paths.1);
        (vec![DetectedDevice::new(&paths.0, &paths.1, &kind)], unsure)
    }

    /// Re-detect players and bind one: the active player if it is plugged in,
    /// otherwise the first one found.
    pub fn refresh_drives(&mut self) -> bool {
        if !self.settings.auto_detect_drives {
            let dropped = self.drop_refused_drives();
            if dropped {
                let _ = self.persist();
            }
            return dropped;
        }
        let _look = walkman::OneLook::start();
        let (detected, unsure) = self.look_for_devices();
        self.detected = detected;
        self.settings.notices.clear();
        if !unsure.is_empty() {
            self.settings.notices.push(format!(
                "Any of these could be the SD card, so none is used: {}. Type the right one in Settings > Player > Music folder on its SD card",
                unsure.join(", ")
            ));
        }
        let dropped = self.drop_refused_drives();
        let active = self.settings.active_profile().cloned();
        let pick = self
            .detected
            .iter()
            .find(|d| {
                active
                    .as_ref()
                    .map(|p| p.matches(&d.internal_serial, &d.sd_serial))
                    .unwrap_or(false)
            })
            .or_else(|| self.detected.first())
            .cloned();
        match pick {
            Some(device) => self.bind(&device) || dropped,
            None => {
                if dropped {
                    let _ = self.persist();
                }
                dropped
            }
        }
    }

    /// Forgets saved player folders that can never be right, such as one in
    /// the library, and says so in `settings.notices`. A folder of a player
    /// plugged in now stays: it is found there each time, and the sync says
    /// why it will not write to it.
    fn drop_refused_drives(&mut self) -> bool {
        let mut dropped = false;
        for (key, profile) in self.settings.devices.clone() {
            let guard = self.guard_for(Some(&profile));
            let refused = |path: &str| {
                let found = |d: &DetectedDevice| d.internal == path || d.sd == path;
                guard
                    .refusal(path)
                    .filter(|r| r.is_final() && !self.detected.iter().any(found))
            };
            let internal = refused(&profile.internal_drive);
            let sd = refused(&profile.sd_drive);
            let Some(saved) = self.settings.devices.get_mut(&key) else {
                continue;
            };
            for why in [&internal, &sd].into_iter().flatten() {
                dropped = true;
                self.settings.notices.push(format!(
                    "Saved folder of {} forgotten. {why}",
                    if profile.name.is_empty() {
                        &key
                    } else {
                        &profile.name
                    }
                ));
            }
            if internal.is_some() {
                saved.internal_drive.clear();
            }
            if sd.is_some() {
                saved.sd_drive.clear();
                // else the share would be known as this player's card
                saved.sd_serial.clear();
            }
        }
        dropped
    }

    /// Make `device` the active player (the Devices screen calls this).
    pub fn select_device(&mut self, device: &DetectedDevice) -> bool {
        self.bind(device)
    }

    /// Make a saved, unplugged player active so its settings can be edited.
    pub fn select_saved(&mut self, key: &str) -> bool {
        if !self.settings.devices.contains_key(key) {
            return false;
        }
        self.settings.active_device = key.to_string();
        let _ = self.persist();
        true
    }

    fn bind(&mut self, device: &DetectedDevice) -> bool {
        let (created, changed) = walkman::bind_live_device(
            &mut self.settings,
            &device.internal,
            &device.sd,
            &device.kind,
        );
        if created {
            self.new_walkman = self.device_name();
        }
        self.import_device_credentials();
        let _ = self.persist();
        created || changed
    }

    pub fn dest_budget_bytes(&self, held: u64) -> u64 {
        self.budget_bytes(self.dest_is_internal(), held, || {
            Some(storage::disk_usage(&self.dest_drive())?.1)
        })
    }

    /// How much music may be on the drive: the player's own limit, or what is
    /// free with the `held` bytes a sync may replace. 0 when neither is known.
    /// `free` is asked only without a limit, as that can mean opening a Zune.
    pub fn budget_bytes(
        &self,
        internal: bool,
        held: u64,
        free: impl FnOnce() -> Option<u64>,
    ) -> u64 {
        let limit = self
            .settings
            .active_profile()
            .map_or(0.0, |p| match internal {
                true => p.internal_max_gb,
                false => p.sd_max_gb,
            });
        if limit > 0.0 {
            return (limit * 1024.0 * 1024.0 * 1024.0) as u64;
        }
        free().map_or(0, |free| walkman::budget_from_free(free, held))
    }

    /// Size of the random album sample, in bytes (0 = whole library).
    pub fn sample_bytes(&self) -> u64 {
        let gb = self
            .settings
            .active_profile()
            .map(|p| p.sample_gb)
            .unwrap_or(0.0);
        if gb > 0.0 {
            (gb * 1024.0 * 1024.0 * 1024.0) as u64
        } else {
            0
        }
    }
    /// Seed of the sample: the profile's, else one derived from the player id,
    /// so every sync of this player picks the same albums.
    pub fn sample_seed(&self) -> u64 {
        match self.settings.active_profile().map(|p| p.sample_seed) {
            Some(seed) if seed != 0 => seed,
            _ => fnv64(0, self.settings.active_device.as_bytes()),
        }
    }
    /// Where a library file goes on the player, relative to its music folder:
    /// an iPod stores it under a short `Fnn/NAME` path.
    pub fn device_rel(&self, rel: &str) -> String {
        if self.ipod_short_names() {
            crate::ipod::short_path(rel)
        } else {
            rel.to_string()
        }
    }
    pub fn keep_existing(&self) -> bool {
        self.settings
            .active_profile()
            .is_some_and(|p| p.keep_existing)
    }

    /// What goes on the active player (the whole library by default).
    pub fn selection(&self) -> crate::selection::Selection {
        self.settings
            .active_profile()
            .map(|p| p.selection.clone())
            .unwrap_or_default()
    }

    pub fn excluded_albums(&self) -> Vec<String> {
        self.settings
            .excluded_albums
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileEntry {
    pub rel_path: String,
    pub size: u64,
    pub mtime: f64,
    pub content_key: String,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceScan {
    pub root: String,
    pub files: HashMap<String, (u64, f64)>,
    pub content_keys: HashMap<String, String>,
    pub artist_files: HashMap<String, Vec<String>>,
    pub playlists: HashSet<String>,
}

impl DeviceScan {
    pub fn total_size(&self) -> u64 {
        self.files.values().map(|(s, _)| *s).sum()
    }
    pub fn lookup(&self, rel: &str) -> Option<(u64, f64)> {
        self.files
            .get(&storage::fold_rel(rel))
            .copied()
            .or_else(|| self.files.get(rel).copied())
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

/// On a Cinder or Android Walkman: the chosen Navidrome playlist files this
/// app wrote, under the volume root, so one no longer chosen is removed.
pub const CHOSEN_PLAYLISTS: &str = ".walkman-sync/chosen_playlists.json";

/// On a Cinder or Android Walkman: the library playlist files this app wrote,
/// under the volume root, so one no longer chosen (or now empty) is removed.
pub const LIBRARY_PLAYLISTS: &str = ".walkman-sync/library_playlists.json";

impl LibraryPlan {
    /// Where a library file goes on the player, relative to its music folder.
    pub fn device_rel(&self, rel: &str) -> String {
        if self.short_names {
            crate::ipod::short_path(rel)
        } else {
            rel.to_string()
        }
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

    fn transfer_rank(self) -> u8 {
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
    /// The library path (what the user recognises).
    pub fn library_rel(&self) -> &str {
        if self.source_rel.is_empty() {
            &self.rel_path
        } else {
            &self.source_rel
        }
    }
}

/// Lines about files that a log keeps: the latest ones.
const LOG_CAP: usize = 400;

/// Files that a sync preview lists of its removals, and of its copies.
const PREVIEW_CAP: usize = 80;

#[derive(Clone, Debug, Default)]
pub struct SyncResult {
    pub logs: Vec<String>,
    pub copied: u32,
    pub skipped: u32,
    pub failed: u32,
    pub artists_internal: u32,
    pub artists_sd: u32,
    pub artists_skipped: u32,
    /// Lines about files that gave way to later ones.
    omitted: u32,
}

/// A line about one file ("+ a.flac", "- b.mp3", "~ c", "! d: why"). Only the
/// last [`LOG_CAP`] of these are kept, and the others are counted; any other
/// line (a summary, a step's result) is always kept.
pub fn is_file_line(m: &str) -> bool {
    ["+ ", "- ", "~ ", "! "].iter().any(|p| m.starts_with(p))
}

impl SyncResult {
    pub fn log(&mut self, m: impl Into<String>) {
        let m = m.into();
        let of_file = is_file_line(&m);
        self.logs.push(m);
        if of_file && self.logs.iter().filter(|l| is_file_line(l)).count() > LOG_CAP {
            self.omit_oldest();
        }
    }

    /// The log of a later step, after this one.
    fn append_log(&mut self, later: SyncResult) {
        let left_out = later.omitted_line();
        for line in later.logs {
            if left_out.as_ref() != Some(&line) {
                self.log(line);
            }
        }
        if later.omitted > 0 {
            // it kept LOG_CAP files of its own, so its first one is the oldest
            let at = self.take_omitted_line();
            self.omitted = self.omitted.saturating_add(later.omitted);
            let at = at.or_else(|| self.logs.iter().position(|l| is_file_line(l)));
            self.put_omitted_line(at.unwrap_or(self.logs.len()));
        }
    }

    /// Counts the oldest file instead of listing it: one that failed only when
    /// all have, as why it did is said nowhere else.
    fn omit_oldest(&mut self) {
        self.take_omitted_line();
        let done = |l: &String| is_file_line(l) && !l.starts_with("! ");
        let oldest = self.logs.iter().position(done);
        if let Some(at) = oldest.or_else(|| self.logs.iter().position(|l| is_file_line(l))) {
            self.logs.remove(at);
            self.omitted = self.omitted.saturating_add(1);
            self.put_omitted_line(at);
        }
    }

    /// "… and N more", which stands where the files left out were.
    fn omitted_line(&self) -> Option<String> {
        (self.omitted > 0).then(|| format!("… and {} more", self.omitted))
    }

    /// Takes that line out, and gives where it was.
    fn take_omitted_line(&mut self) -> Option<usize> {
        let line = self.omitted_line()?;
        let at = self.logs.iter().position(|l| *l == line)?;
        self.logs.remove(at);
        Some(at)
    }

    fn put_omitted_line(&mut self, at: usize) {
        if let Some(line) = self.omitted_line() {
            self.logs.insert(at, line);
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
    /// Why there is no plan; empty when there is one.
    pub blocked: String,
    /// iPod: the name each `Fnn/` file on the player goes by in the library
    /// (folded device rel -> library rel), so Preview groups by album. Files
    /// this app put there whose library file is gone are named from their
    /// tags. Empty on other players.
    pub device_names: HashMap<String, String>,
}

pub fn device_scan_from_catalog(cat: &Catalog, kind: &str, root: &str) -> DeviceScan {
    let _span = crate::trace::span("sync.device_scan_from_catalog");
    let mut scan = DeviceScan {
        root: root.to_string(),
        ..DeviceScan::default()
    };
    if root.is_empty() {
        return scan;
    }
    for row in cat.files_for(kind, Some(root)) {
        let name = Path::new(&row.rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let parts: Vec<_> = Path::new(&row.rel).components().collect();
        if parts.len() == 1 {
            if storage::is_playlist(name) && !MANAGED_PLAYLISTS.contains(&lower.as_str()) {
                scan.playlists.insert(
                    Path::new(&row.rel)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            continue;
        }
        if !storage::is_audio(name) {
            continue;
        }
        let folded = storage::fold_rel(&row.rel);
        scan.files.insert(folded.clone(), (row.size, row.mtime));
        if !row.content_key.is_empty() {
            scan.content_keys.insert(folded, row.content_key.clone());
        }
        if let Some(folder) = Path::new(&row.rel).components().next() {
            scan.artist_files
                .entry(folder.as_os_str().to_string_lossy().into_owned())
                .or_default()
                .push(row.rel);
        }
    }
    scan
}

pub fn source_files_from_catalog(
    cat: &Catalog,
    source_dir: &str,
    folders: &HashSet<String>,
) -> HashMap<String, Vec<FileEntry>> {
    let _span = crate::trace::span("sync.source_files_from_catalog");
    let mut grouped: HashMap<String, Vec<FileEntry>> =
        folders.iter().map(|f| (f.clone(), Vec::new())).collect();
    // of folders whose names differ only in case, always the same one
    let mut fold_map: HashMap<String, String> = HashMap::new();
    for folder in folders {
        fold_map
            .entry(storage::fold_rel(folder))
            .and_modify(|held| {
                if folder < held {
                    *held = folder.clone();
                }
            })
            .or_insert_with(|| folder.clone());
    }
    for row in cat.files_for(catalog::KIND_SOURCE, Some(source_dir)) {
        let name = Path::new(&row.rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !storage::is_audio(name) {
            continue;
        }
        let Some(first) = Path::new(&row.rel).components().next() else {
            continue;
        };
        let folder_name = first.as_os_str().to_string_lossy();
        let Some(folder) = fold_map.get(&storage::fold_rel(&folder_name)) else {
            continue;
        };
        grouped.entry(folder.clone()).or_default().push(FileEntry {
            rel_path: row.rel,
            size: row.size,
            mtime: row.mtime,
            content_key: row.content_key,
        });
    }
    grouped
}

pub fn resolve_source_folders(source_dir: &str) -> HashSet<String> {
    let mut folders = HashSet::new();
    let Ok(read) = fs::read_dir(source_dir) else {
        return folders;
    };
    for entry in read.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = entry.file_name().to_string_lossy().into_owned();
            // a copy a sync made; only a folder of that name is looked into,
            // as each look is a request to a share
            if storage::is_ignored_dir(&name)
                || (name.eq_ignore_ascii_case("music") && target::is_synced_copy(&entry.path()))
            {
                continue;
            }
            folders.insert(name);
        }
    }
    folders
}

/// Why nothing may be planned from the library now; `None` when it can be
/// read. A plan made anyway would remove the player's music.
pub fn library_problem(config: &AppConfig) -> Option<String> {
    if !config.settings.problem.is_empty() {
        return Some(config.settings.problem.clone());
    }
    let src = config.source_dir();
    if src.is_empty() {
        return Some("No library folder yet: set Music folder in Settings ▸ Library.".into());
    }
    if !Path::new(&src).is_dir() {
        return Some(format!(
            "The library folder is not there: {src}. Is the drive connected?"
        ));
    }
    if resolve_source_folders(&src).is_empty() {
        return Some(no_music(&src));
    }
    let lists = config.playlist_dir();
    if config.selection().needs_library_playlists() && library_playlist_files(&lists).is_empty() {
        return Some(format!(
            "Playlists are chosen for this player, but the playlist folder has none: {}. Is the drive connected?",
            if lists.is_empty() { "not set" } else { &lists }
        ));
    }
    None
}

fn no_music(src: &str) -> String {
    format!("The library folder has no music folders in it: {src}. Is the drive connected?")
}

/// The files this report would remove that `confirmed` (the folded paths the
/// user was shown) does not have. Files the system makes, such as `._` ones,
/// don't count: new ones turn up at any time.
pub fn unconfirmed_removals(report: &ScanReport, confirmed: &HashSet<String>) -> Vec<String> {
    report
        .stale_files
        .iter()
        .filter(|rel| {
            let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
            !storage::is_ignored_name(name) && !confirmed.contains(&storage::fold_rel(rel))
        })
        .cloned()
        .collect()
}

/// What to say about library folders this computer cannot tell apart.
fn case_twin_warnings(cat: &Catalog, src: &str) -> Vec<String> {
    let twins = cat.case_twins(src);
    if twins.is_empty() {
        return Vec::new();
    }
    let mut songs = vec![0usize; twins.len()];
    for row in cat.files_for(catalog::KIND_SOURCE, Some(src)) {
        let folded = storage::fold_rel(&row.rel);
        if let Some(i) = twins.iter().position(|t| t.holds(&folded)) {
            songs[i] += 1;
        }
    }
    let mut lines = vec![
        "Warning: these library folders have names that differ only in capitals. This computer opens only one of each, and which one changes:".to_string(),
    ];
    for (twin, songs) in twins.iter().zip(songs) {
        lines.push(format!("  {twin} ({songs} song(s) indexed)"));
    }
    lines.push(
        "  They are not read. Songs indexed from them before are kept, but may fail to copy; new ones are not found. Rename or merge them on the server, then index the library again."
            .into(),
    );
    lines
}

/// Take out of `stale` the files that may still be in the library, in one of
/// two folders this computer cannot tell apart: the index not having them says
/// nothing. `names` has the library path of files with short names (iPod).
fn keep_case_twins(
    twins: &[storage::CaseTwins],
    config: &AppConfig,
    library: &HashSet<String>,
    names: &HashMap<String, String>,
    stale: &mut Vec<String>,
) -> HashSet<String> {
    let mut kept = HashSet::new();
    if twins.is_empty() {
        return kept;
    }
    let selection = config.selection();
    let excluded = config.excluded_albums();
    let wanted: Vec<&storage::CaseTwins> = twins
        .iter()
        .filter(|t| selection.may_choose_in(t))
        .filter(|t| !excluded.iter().any(|e| t.holds(&storage::fold_rel(e))))
        .collect();
    stale.retain(|rel| {
        let device = storage::fold_rel(rel);
        let song = names.get(&device).map(|name| storage::fold_rel(name));
        let song = song.unwrap_or_else(|| device.clone());
        let keep = !library.contains(&song) && wanted.iter().any(|t| t.holds(&song));
        if keep {
            kept.insert(device);
        }
        !keep
    });
    kept
}

/// Re-index the library. `full` reads every file; otherwise files are read only
/// in folders whose modified time changed since the last walk.
pub fn index_library(config: &AppConfig, full: bool, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    let src = config.source_dir();
    if let Some(why) = library_problem(config) {
        result.log(why);
        return result;
    }
    let mut cat = Catalog::open(None).expect("catalog");
    let stats = cat.refresh_source(
        &src,
        RefreshOpts {
            walk: true,
            enrich: true,
            fast: !full,
        },
        Some(&mut |folder, i, t| {
            progress(&format!("library: {folder}"), i as u64, t as u64);
        }),
    );
    if stats.nothing_found {
        result.log(no_music(&src));
        result.log("What was indexed before is kept.");
        for line in case_twin_warnings(&cat, &src) {
            result.log(line);
        }
        return result;
    }
    for line in target::synced_copy_warnings(&src) {
        result.log(line);
    }
    for line in case_twin_warnings(&cat, &src) {
        result.log(line);
    }
    result.log(format!(
        "Library index{}: +{} updated {} unchanged {} removed {} keyed {}",
        if full { " (full)" } else { "" },
        stats.added,
        stats.updated,
        stats.unchanged,
        stats.removed,
        stats.keyed
    ));
    result
}

pub fn index_walkman(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    let mut cat = Catalog::open(None).expect("catalog");
    if config.is_zune() {
        let root = config.internal_drive();
        if !storage::isdir(&root) {
            result.log("Zune not connected — plug it in and try again.");
        } else {
            index_zune(&mut cat, &root, &mut result, progress);
        }
        return result;
    }
    let mut mounted = false;
    for (label, root, kind) in [("sd", config.sd_drive(), catalog::KIND_SD)] {
        if root.is_empty() {
            result.log(format!("{label}: unplugged"));
            continue;
        }
        if let Some(why) = config.refusal_for(&root) {
            result.log(format!("{label}: {why}"));
            continue;
        }
        let (ok, reason) = cat.confirm_live(kind, &root);
        if !ok {
            result.log(format!("{label}: {reason}"));
            continue;
        }
        mounted = true;
        let stats = cat.refresh_dest(
            &root,
            kind,
            RefreshOpts {
                walk: true,
                enrich: true,
                fast: false,
            },
            Some(&mut |folder, i, t| {
                progress(&format!("{label}: {folder}"), i as u64, t as u64);
            }),
        );
        result.log(format!(
            "{label} index: +{} updated {} unchanged {} removed {} keyed {}",
            stats.added, stats.updated, stats.unchanged, stats.removed, stats.keyed
        ));
    }
    if !mounted {
        result.log("Walkman not connected — plug it in and try again.");
    }
    result
}

/// What [`build_scan_report`] walks before planning from the catalog.
#[derive(Clone, Copy, Debug)]
pub struct ScanOpts {
    /// Walk the library (fast: only folders that changed). Without it the
    /// library walk happens only when the catalog has no library yet.
    pub library: bool,
    /// Walk the player even when the catalog already has it.
    pub dest: bool,
}

impl ScanOpts {
    /// Open from the catalog: what the app does on launch.
    pub const CATALOG: Self = Self {
        library: false,
        dest: false,
    };
    /// Before copying: the plan must match the disk.
    pub const BEFORE_SYNC: Self = Self {
        library: true,
        dest: true,
    };
}

/// Lists the active Zune into the catalog when `walk` asks for it or the
/// catalog has never seen it. True when it was listed now.
fn scan_zune(
    cat: &mut Catalog,
    config: &AppConfig,
    walk: bool,
    result: &mut SyncResult,
    progress: ProgressFn,
) -> bool {
    let root = config.internal_drive();
    if !storage::isdir(&root) {
        result.log("Zune: not plugged in — showing what the catalog knows");
        return false;
    }
    if !walk && cat.volume_for_root(catalog::KIND_INTERNAL, &root).is_some() {
        progress("Zune: using catalog", 0, 0);
        return false;
    }
    index_zune(cat, &root, result, progress)
}

fn index_zune(
    cat: &mut Catalog,
    root: &str,
    result: &mut SyncResult,
    progress: ProgressFn,
) -> bool {
    let _span = crate::trace::span("sync.index_zune");
    progress("Indexing the Zune...", 0, 0);
    match crate::zune::library::index(cat, root, &mut |step| {
        progress(&format!("Zune: {step}"), 0, 0)
    }) {
        Ok(stats) => {
            result.log(stats.summary());
            true
        }
        Err(e) => {
            result.log(format!("Zune: {e}"));
            false
        }
    }
}

/// Every Zune on USB, as players. Opening one to read its space is quick, and
/// skipped when the bus has none.
fn detect_zunes() -> Vec<DetectedDevice> {
    crate::zune::device::list()
        .iter()
        .map(|z| DetectedDevice::new(&z.uri(), "", walkman::KIND_ZUNE))
        .collect()
}

pub fn build_scan_report(config: &AppConfig, opts: ScanOpts, progress: ProgressFn) -> ScanReport {
    let _span = crate::trace::span("sync.build_scan_report");
    let dest_walk = opts.dest;
    let mut report = ScanReport::default();
    let mut cat = match Catalog::open(None) {
        Ok(c) => c,
        Err(e) => {
            report.result.log(format!("catalog: {e}"));
            return report;
        }
    };
    let src = config.source_dir();
    let library_known = cat
        .volume_for_root(catalog::KIND_SOURCE, &src)
        .is_some_and(|v| v.file_count > 0);
    if opts.library || !library_known {
        progress("Indexing library...", 0, 0);
        let _ = cat.refresh_source(
            &src,
            RefreshOpts {
                walk: true,
                enrich: false,
                fast: true,
            },
            Some(&mut |folder, i, t| {
                progress(&format!("library: {folder}"), i as u64, t as u64);
            }),
        );
        report.library_walked = true;
    } else {
        progress("library: using catalog", 0, 0);
    }
    report.twin_warnings = case_twin_warnings(&cat, &src);

    let mut dest_walked = false;
    let mut dest_refreshed = false;
    // A Zune has no files to walk: its tracks are listed over MTP instead.
    let player_roots = if config.is_zune() {
        if scan_zune(&mut cat, config, dest_walk, &mut report.result, progress) {
            dest_walked = true;
        }
        Vec::new()
    } else {
        vec![
            ("internal", config.internal_drive(), catalog::KIND_INTERNAL),
            ("sd", config.sd_drive(), catalog::KIND_SD),
        ]
    };
    for (label, root, kind) in player_roots {
        if root.is_empty() {
            continue;
        }
        if let Some(why) = config.refusal_for(&root) {
            report.result.log(format!("{label}: {why}"));
            continue;
        }
        let (ok, reason) = cat.confirm_live(kind, &root);
        if !ok {
            report.result.log(format!("{label}: {reason}"));
            continue;
        }
        let skip = !dest_walk && cat.should_skip_dest_walk(kind, &root);
        if skip {
            progress(&format!("{label}: using catalog"), 0, 0);
            continue;
        }
        progress(&format!("Indexing Walkman {label}..."), 0, 0);
        let _ = cat.refresh_dest(
            &root,
            kind,
            RefreshOpts {
                walk: true,
                enrich: false,
                fast: false,
            },
            Some(&mut |folder, i, t| {
                progress(&format!("{label}: {folder}"), i as u64, t as u64);
            }),
        );
        if storage::fold_path(&root) == storage::fold_path(&config.dest_drive()) {
            dest_walked = true;
            dest_refreshed = true;
        }
    }
    report.dest_walked = dest_walked || dest_walk;
    report.catalog_coverage = cat.coverage(&config.internal_drive(), &config.sd_drive());
    report.device_scans.insert(
        config.internal_drive(),
        device_scan_from_catalog(&cat, catalog::KIND_INTERNAL, &config.internal_drive()),
    );
    report.device_scans.insert(
        config.sd_drive(),
        device_scan_from_catalog(&cat, catalog::KIND_SD, &config.sd_drive()),
    );
    // a plan for a place that may not be written to would only mislead. One
    // for no player at all shows what is in the library
    if let Some(why) = config.refusal_for(&config.dest_drive()) {
        report.result.log(why.clone());
        report.blocked = why;
        return report;
    }
    progress("Planning from catalog...", 0, 0);
    report.plan = build_library_plan(
        config,
        &mut report.result,
        &report.device_scans,
        &cat,
        Some(progress),
    );
    if report.plan.is_none() {
        report.blocked = report.result.logs.last().cloned().unwrap_or_default();
    }
    if let Some(plan) = &report.plan {
        report.source_total_bytes = plan.source_files.values().flatten().map(|e| e.size).sum();
        let dest = config.dest_drive();
        if let Some(scan) = report.device_scans.get(&dest) {
            // iPod: a short-named file is this app's when the manifest records
            // copying it, or it is the short name of a library file
            let (manifest, short_names) = if config.ipod_short_names() {
                let shorts: HashMap<String, String> = cat
                    .files_for(catalog::KIND_SOURCE, Some(&src))
                    .into_iter()
                    .map(|r| (storage::fold_rel(&crate::ipod::short_path(&r.rel)), r.rel))
                    .collect();
                (Manifest::load(&dest), shorts)
            } else {
                (Manifest::default(), HashMap::new())
            };
            let owned = |folded: &str| {
                short_names.contains_key(folded) || manifest.lookup(folded).is_some()
            };
            collect_stale_files(plan, scan, &owned, &mut report.stale_files, progress);
            let library: HashMap<String, FileRow> = cat
                .files_for(catalog::KIND_SOURCE, Some(&src))
                .into_iter()
                .map(|r| (storage::fold_rel(&r.rel), r))
                .collect();
            let tags = if config.is_ipod() {
                name_orphans(
                    &dest,
                    &report.stale_files,
                    &short_names,
                    &mut report.device_names,
                )
            } else {
                HashMap::new()
            };
            let mut song_names = report.device_names.clone();
            song_names.extend(short_names.clone());
            report.kept_twins = keep_case_twins(
                &cat.case_twins(&src),
                config,
                &library.keys().cloned().collect(),
                &song_names,
                &mut report.stale_files,
            );
            if config.is_ipod() {
                let moves = match_moved_files(
                    config,
                    plan,
                    scan,
                    &report.stale_files,
                    &short_names,
                    &tags,
                    &library,
                    &manifest,
                );
                report.device_names.extend(short_names);
                if let Some(plan) = report.plan.as_mut() {
                    plan.moves = moves;
                }
            }
        }
        if dest_refreshed && !dest.is_empty() {
            let kept_albums: HashSet<String> =
                report.kept_twins.iter().map(|r| parent_folder(r)).collect();
            let already: HashSet<String> = report
                .stale_files
                .iter()
                .map(|s| storage::fold_rel(s))
                .collect();
            for rel in storage::walk_dest_unwanted(&dest) {
                // the cover art and such of an album that is kept
                let album = parent_folder(&rel);
                if !album.is_empty() && kept_albums.contains(&album) {
                    continue;
                }
                if already.contains(&storage::fold_rel(&rel)) {
                    continue;
                }
                report.stale_files.push(rel);
            }
        }
        if config.keep_existing() && !report.stale_files.is_empty() {
            report.result.log(format!(
                "Keeping {} file(s) not in the plan (keep_existing)",
                report.stale_files.len()
            ));
            report.stale_files.clear();
        }
    }
    report
}

/// The folder a file is in, folded; empty for one at the top.
fn parent_folder(rel: &str) -> String {
    let folded = storage::fold_rel(rel);
    folded
        .rsplit_once('/')
        .map(|(folder, _)| folder.to_string())
        .unwrap_or_default()
}

/// Library-style names for stale iPod `Fnn/` files that no library file
/// maps to (its library file was renamed or deleted): `Artist/Album/Title`
/// from the tags the iPod cache keeps, else under "Other files on the iPod".
/// Returns the cached tags of those files (folded device rel -> tags).
fn name_orphans(
    dest: &str,
    stale: &[String],
    library: &HashMap<String, String>,
    names: &mut HashMap<String, String>,
) -> HashMap<String, crate::ipod::tags::TagInfo> {
    let orphans: Vec<&String> = stale
        .iter()
        .filter(|r| {
            crate::ipod::is_short_layout(&r.replace('\\', "/"))
                && !library.contains_key(&storage::fold_rel(r))
        })
        .collect();
    if orphans.is_empty() {
        return HashMap::new();
    }
    let mut tagged: HashMap<String, crate::ipod::tags::TagInfo> = HashMap::new();
    if let Some((root, folder)) = ipod_layout(dest) {
        let path = root.join(crate::ipod::CACHE_PATH);
        // read only: the copy is dropped, never saved back
        if let Some(rows) = path
            .is_file()
            .then(|| crate::ipod::cache::Cache::open(&path).ok()?.rows().ok())
            .flatten()
        {
            let prefix = format!("{}/", storage::fold_rel(&folder));
            for row in rows.into_values() {
                let (Some(tags), Some(inner)) = (
                    row.tags,
                    storage::fold_rel(&row.path)
                        .strip_prefix(&prefix)
                        .map(str::to_string),
                ) else {
                    continue;
                };
                tagged.insert(inner, tags);
            }
        }
    }
    let clean = |s: &str| s.trim().replace(['/', '\\'], "-");
    for rel in orphans {
        let fold = storage::fold_rel(rel);
        let name = tagged
            .get(&fold)
            .and_then(|t| {
                let artist = if t.album_artist.trim().is_empty() {
                    &t.artist
                } else {
                    &t.album_artist
                };
                let (artist, album, title) = (clean(artist), clean(&t.album), clean(&t.title));
                (!artist.is_empty()).then(|| {
                    let album = if album.is_empty() {
                        "Unknown album".into()
                    } else {
                        album
                    };
                    let title = if title.is_empty() {
                        rel.rsplit(['/', '\\']).next().unwrap_or(rel).to_string()
                    } else {
                        title
                    };
                    format!("{artist}/{album}/{title}")
                })
            })
            .unwrap_or_else(|| format!("Other files on the iPod/{}", rel.replace('\\', "/")));
        names.insert(fold, name);
    }
    let wanted: HashSet<String> = names.keys().cloned().collect();
    tagged.retain(|k, _| wanted.contains(k));
    tagged
}

/// iPod: pair library files the plan wants but the player lacks with stale
/// files this app copied whose library file is gone: the same song moved or
/// renamed in the library. Copies are byte for byte, so a pair has the same
/// size and type and, where both are known, the same content key, or title
/// and album. Only one-to-one pairs count. Returns folded library rel ->
/// device rel.
#[allow(clippy::too_many_arguments)]
fn match_moved_files(
    config: &AppConfig,
    plan: &LibraryPlan,
    scan: &DeviceScan,
    stale: &[String],
    library_names: &HashMap<String, String>,
    orphan_tags: &HashMap<String, crate::ipod::tags::TagInfo>,
    library: &HashMap<String, FileRow>,
    manifest: &Manifest,
) -> HashMap<String, String> {
    let mut moves = HashMap::new();
    if config.keep_existing() {
        return moves;
    }
    let ext = |rel: &str| {
        rel.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let fold = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    // (size, type) -> orphans on the player
    let mut orphans: HashMap<(u64, String), Vec<&String>> = HashMap::new();
    for rel in stale {
        let key = storage::fold_rel(rel);
        if !crate::ipod::is_short_layout(&rel.replace('\\', "/"))
            || library_names.contains_key(&key)
        {
            continue;
        }
        if let Some((size, _)) = scan.lookup(rel) {
            orphans.entry((size, ext(rel))).or_default().push(rel);
        }
    }
    if orphans.is_empty() {
        return moves;
    }
    let dest = storage::fold_path(&config.dest_drive());
    let mut wanted: Vec<&FileEntry> = plan
        .assignments
        .iter()
        .filter(|(_, drive)| storage::fold_path(drive) == dest)
        .filter_map(|(folder, _)| plan.source_files.get(folder))
        .flatten()
        .chain(&plan.extra_files)
        .filter(|e| scan.lookup(&plan.device_rel(&e.rel_path)).is_none())
        .collect();
    wanted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let mut by_kind: HashMap<(u64, String), Vec<&FileEntry>> = HashMap::new();
    for e in wanted {
        by_kind
            .entry((e.size, ext(&e.rel_path)))
            .or_default()
            .push(e);
    }
    let same = |e: &FileEntry, rel: &str| -> Option<bool> {
        let held = manifest
            .lookup(rel)
            .map(|r| r.content_key.as_str())
            .unwrap_or("");
        let held = scan
            .content_keys
            .get(&storage::fold_rel(rel))
            .map(String::as_str)
            .unwrap_or(held);
        if !e.content_key.is_empty() && !held.is_empty() {
            return Some(e.content_key == held);
        }
        let row = library.get(&storage::fold_rel(&e.rel_path))?;
        let tags = orphan_tags.get(&storage::fold_rel(rel))?;
        let (title, album) = (fold(&row.title), fold(&row.album));
        if title.is_empty() {
            return None;
        }
        Some(title == fold(&tags.title) && album == fold(&tags.album))
    };
    for (kind, held) in &orphans {
        let Some(entries) = by_kind.get(kind) else {
            continue;
        };
        if held.len() == 1 && entries.len() == 1 {
            // the only song of this exact size and type on each side
            if same(entries[0], held[0]) != Some(false) {
                moves.insert(storage::fold_rel(&entries[0].rel_path), held[0].clone());
            }
            continue;
        }
        // several of one size: only a pair that is each other's sole match
        let pairs: Vec<(&FileEntry, &String)> = entries
            .iter()
            .flat_map(|e| held.iter().map(move |h| (*e, *h)))
            .filter(|(e, h)| same(e, h) == Some(true))
            .collect();
        for (e, h) in &pairs {
            let unique = pairs
                .iter()
                .filter(|(e2, h2)| std::ptr::eq(*e2, *e) || h2 == h)
                .count()
                == 1;
            if unique {
                moves.insert(storage::fold_rel(&e.rel_path), (*h).clone());
            }
        }
    }
    moves
}

/// `app_owned` says whether an iPod `Fnn/` file was copied there by this app
/// (others, such as Finder's, are never swept).
fn collect_stale_files(
    plan: &LibraryPlan,
    scan: &DeviceScan,
    app_owned: &dyn Fn(&str) -> bool,
    stale: &mut Vec<String>,
    progress: ProgressFn,
) {
    let desired_fold: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(&plan.device_rel(d)))
        .collect();
    let mut orig_by_fold: HashMap<String, String> = HashMap::new();
    for rels in scan.artist_files.values() {
        for rel in rels {
            orig_by_fold
                .entry(storage::fold_rel(rel))
                .or_insert_with(|| rel.clone());
        }
    }
    let total = scan.files.len() as u64;
    progress("Planning: stale files", 0, total.max(1));
    for (index, folded) in scan.files.keys().enumerate() {
        if index == 0 || (index + 1) % 1024 == 0 || index + 1 == scan.files.len() {
            progress("Planning: stale files", (index + 1) as u64, total.max(1));
        }
        // a playlist on the device still names it (iPod): keep it
        if desired_fold.contains(folded) || plan.playlist_refs.contains(folded) {
            continue;
        }
        // `Fnn/` songs may be Finder's: only sweep the ones this app copied
        if crate::ipod::is_short_layout(&folded.replace('\\', "/")) && !app_owned(folded) {
            continue;
        }
        let orig = orig_by_fold
            .get(folded)
            .cloned()
            .unwrap_or_else(|| folded.clone());
        let name = Path::new(&orig)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let nested = Path::new(&orig).components().count() > 1;
        if storage::is_playlist(name) && !nested {
            continue;
        }
        stale.push(orig);
    }
}

/// `connected` is `None` until the player was looked for.
pub fn catalog_index_line(
    report: &ScanReport,
    dest_is_internal: bool,
    connected: Option<bool>,
) -> String {
    let src = report
        .catalog_coverage
        .get(catalog::KIND_SOURCE)
        .and_then(|v| v.as_ref());
    let dest_kind = if dest_is_internal {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let dest = report
        .catalog_coverage
        .get(dest_kind)
        .and_then(|v| v.as_ref());
    let lib_age = format::ago_short(src.map(|s| s.scanned_at).unwrap_or(0.0));
    let wm_age = format::ago_short(dest.map(|s| s.scanned_at).unwrap_or(0.0));
    let lib_cov = src
        .map(|s| format!("{}/{}", s.key_count, s.file_count))
        .unwrap_or_else(|| "0/0".into());
    let wm_cov = dest
        .map(|s| format!("{}/{}", s.key_count, s.file_count))
        .unwrap_or_else(|| "0/0".into());
    let plugged = match connected {
        Some(true) => "connected",
        Some(false) => "unplugged",
        None => "…",
    };
    let mut hints = Vec::new();
    // Say so once the library index is a day old: it is no longer walked on launch.
    let now = clock::now().as_secs_f64();
    let lib_old = src.is_none_or(|s| now - s.scanned_at > 24.0 * 3600.0);
    if !report.library_walked && lib_old {
        hints.push("i to re-index library");
    }
    if !report.dest_walked {
        hints.push("w to re-index Walkman");
    }
    let stale = if hints.is_empty() {
        String::new()
    } else {
        format!(" — press {}", hints.join(", "))
    };
    format!(
        "Library index {lib_age} ({lib_cov} keys) · Walkman index {wm_age} ({wm_cov}) {plugged}{stale}"
    )
}

/// Zune: what a library file is converted to before it goes on, or None when
/// it goes as it is. An `.m4a` whose codec no Preview has read yet counts as
/// AAC.
fn zune_preset(
    cat: &Catalog,
    e: &FileEntry,
    lossless: bool,
) -> Option<crate::zune::convert::Preset> {
    let ext = crate::ipod::tags::ext_of(&e.rel_path);
    let converted = match ext.as_str() {
        ".mp3" | ".wma" => false,
        ".m4a" | ".mp4" => cat.codec(&e.content_key).as_deref() == Some("alac"),
        _ => true,
    };
    converted.then(|| crate::zune::convert::Preset::for_ext(&ext, lossless))
}

/// Zune: the size of a library file once converted with `preset`: the
/// converted file's own when it is in the cache, else one from its length
/// (read by a full index), else an estimate on the safe side.
fn zune_converted_size(
    cat: &Catalog,
    src_root: &str,
    e: &FileEntry,
    preset: crate::zune::convert::Preset,
) -> u64 {
    use crate::zune::convert::{self, Preset, DSD_SIZE_RATIO, SIZE_RATIO};
    let src = Path::new(src_root).join(&e.rel_path);
    let cached = convert::cache_path(&convert::cache_dir(), &e.content_key, &src, preset);
    if let Ok(m) = fs::metadata(&cached) {
        if m.len() > 0 {
            return m.len();
        }
    }
    let ext = crate::ipod::tags::ext_of(&e.rel_path);
    let length = cat.length_ms(&e.content_key);
    if preset == Preset::Lossless {
        return convert::lossless_size(&ext, e.size, length.unwrap_or(0));
    }
    if let Some(ms) = length {
        return convert::estimated_size(ms).min(e.size);
    }
    let ratio = if matches!(ext.as_str(), ".dsf" | ".dff") {
        DSD_SIZE_RATIO
    } else {
        SIZE_RATIO
    };
    (e.size as f64 * ratio) as u64
}

/// Zune: what a library file takes on the Zune, for the plan's budget. Nothing
/// when it is there already: the budget is the Zune's free space.
fn zune_cost(
    cat: &Catalog,
    src_root: &str,
    e: &FileEntry,
    on_zune: Option<&DeviceScan>,
    lossless: bool,
) -> u64 {
    let rel = storage::fold_rel(&e.rel_path);
    // on the Zune already costs nothing, unless it goes again, converted
    if on_zune.is_some_and(|s| {
        s.files.contains_key(&rel)
            && s.content_keys.get(&rel).map(String::as_str)
                != Some(crate::zune::library::UNCONVERTED)
    }) {
        return 0;
    }
    match zune_preset(cat, e, lossless) {
        Some(preset) => zune_converted_size(cat, src_root, e, preset),
        None => e.size,
    }
}

/// Zune: planned files Media Ferry put on it converted to the other format
/// than the player is set to now. Going to lossless, only as many as fit in
/// `room` beside the rest of the plan: the others keep their AAC copy, so the
/// setting never takes music off. Going to AAC, all of them.
fn zune_reconvert(
    config: &AppConfig,
    cat: &Catalog,
    src_root: &str,
    plan: &LibraryPlan,
    mut room: u64,
    result: &mut SyncResult,
) -> HashSet<String> {
    use crate::zune::convert::{estimated_size, Preset};
    let mut out = HashSet::new();
    let root = config.internal_drive();
    let Some(serial) = crate::zune::device::serial_of(&root) else {
        return out;
    };
    let sent: HashMap<String, u16> = cat
        .zune_objects(serial)
        .into_values()
        .filter(|o| !o.adopted && o.format != 0)
        .map(|o| (storage::fold_rel(&o.rel), o.format))
        .collect();
    let desired: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
    let mut files: Vec<(&FileEntry, String)> = plan
        .source_files
        .values()
        .flatten()
        .map(|e| (e, storage::fold_rel(&e.rel_path)))
        .filter(|(_, rel)| sent.contains_key(rel) && desired.contains(rel))
        .collect();
    files.sort_by(|a, b| a.1.cmp(&b.1));
    let lossless = config.zune_lossless();
    let mut kept = 0usize;
    for (e, rel) in files {
        let Some(preset) = zune_preset(cat, e, lossless) else {
            continue;
        };
        if sent[&rel] == preset.format() {
            continue;
        }
        if preset == Preset::Lossless {
            let now = cat.length_ms(&e.content_key).map_or(0, estimated_size);
            let more = zune_converted_size(cat, src_root, e, preset).saturating_sub(now);
            if more > room {
                kept += 1;
                continue;
            }
            room -= more;
        }
        out.insert(rel);
    }
    if !out.is_empty() {
        let to = Preset::for_ext("", lossless).label();
        result.log(format!(
            "Zune: {} tracks on it are sent again as {to}",
            out.len()
        ));
    }
    if kept > 0 {
        result.log(format!(
            "Zune: {kept} tracks stay as AAC — no room for them as WMA Lossless"
        ));
    }
    out
}

/// Zune: tracks that were on the Zune before Media Ferry and match a library
/// file stay on it, unless music is chosen for the player. They go in the plan
/// first; being on the Zune, they take none of the budget.
fn keep_zune_matched(
    config: &AppConfig,
    cat: &Catalog,
    source_files: &HashMap<String, Vec<FileEntry>>,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let root = config.internal_drive();
    let Some(serial) = crate::zune::device::serial_of(&root) else {
        return;
    };
    let matched: HashSet<String> = cat
        .zune_objects(serial)
        .into_values()
        .filter(|o| o.adopted)
        .map(|o| storage::fold_rel(&o.rel))
        .collect();
    if matched.is_empty() {
        return;
    }
    let mut count = 0usize;
    for files in source_files.values() {
        for e in files
            .iter()
            .filter(|e| matched.contains(&storage::fold_rel(&e.rel_path)))
        {
            if plan.desired_files.insert(e.rel_path.clone()) {
                count += 1;
            }
        }
    }
    if count > 0 {
        result.log(format!(
            "Zune: keeping {count} tracks that were on it already"
        ));
    }
}

pub fn build_library_plan(
    config: &AppConfig,
    result: &mut SyncResult,
    device_scans: &HashMap<String, DeviceScan>,
    cat: &Catalog,
    mut progress: Option<ProgressFn<'_>>,
) -> Option<LibraryPlan> {
    let _span = crate::trace::span("sync.build_library_plan");
    let src = config.source_dir();
    let playlists = config.playlist_dir();
    if let Some(why) = library_problem(config) {
        result.log(why);
        return None;
    }
    if let Some(cb) = progress.as_mut() {
        cb("Planning: listing albums…", 0, 0);
    }
    let mut source_artists = resolve_source_folders(&src);
    let excluded = config.excluded_albums();
    source_artists.retain(|f| {
        !excluded
            .iter()
            .any(|e| storage::fold_rel(e) == storage::fold_rel(f))
    });
    let mut source_files = source_files_from_catalog(cat, &src, &source_artists);
    if source_artists
        .iter()
        .any(|f| source_files.get(f).map(|v| v.is_empty()).unwrap_or(true))
        && source_files.values().all(|v| v.is_empty())
    {
        // empty catalog: walk folders
        let twins = cat.case_twins(&src);
        let known = |f: &&String| !twins.iter().any(|t| t.holds(&storage::fold_rel(f)));
        for folder in source_artists.iter().filter(known) {
            let tree = storage::walk_files(&storage::join(&src, &[folder]), false);
            source_files.insert(
                folder.clone(),
                tree.into_iter()
                    .map(|(rel, size, mtime)| FileEntry {
                        rel_path: storage::join(folder, &[&rel]),
                        size,
                        mtime,
                        content_key: String::new(),
                    })
                    .collect(),
            );
        }
    }
    source_artists.retain(|f| source_files.get(f).is_some_and(|v| !v.is_empty()));
    // whatever is chosen, a library without music would clear the player
    if source_artists.is_empty() {
        result.log(no_music(&src));
        return None;
    }
    let dest_drive = config.dest_drive();
    let dest_label = if config.dest_is_internal() {
        "Internal"
    } else {
        "SD Card"
    };
    // Zune: its free space is the budget, and what is on it costs nothing (it
    // stores converted files, whose sizes the catalog doesn't know)
    let held = if config.is_zune() {
        0
    } else {
        device_scans
            .get(&dest_drive)
            .map(|s| s.total_size())
            .unwrap_or(0)
    };
    // podcasts have their space first
    let budget = crate::podcast::sync::music_budget(config, config.dest_budget_bytes(held));
    let lossless = config.zune_lossless();
    result.log(format!(
        "Destination: {dest_label} ({dest_drive}), budget {}",
        format::human_size(budget)
    ));
    let mut used = 0u64;
    let mut plan = LibraryPlan {
        source_artists: source_artists.clone(),
        source_files: source_files.clone(),
        short_names: config.ipod_short_names(),
        ..LibraryPlan::default()
    };
    let mut folder_sizes: Vec<(String, u64)> = source_artists
        .iter()
        .map(|f| {
            (
                f.clone(),
                source_files
                    .get(f)
                    .map(|v| v.iter().map(|e| e.size).sum())
                    .unwrap_or(0),
            )
        })
        .collect();
    if config.is_zune() {
        let _span = crate::trace::span("sync.zune_cost_folders");
        let on_zune = device_scans.get(&dest_drive);
        for (folder, size) in folder_sizes.iter_mut() {
            *size = source_files
                .get(folder)
                .map(|v| {
                    v.iter()
                        .map(|e| zune_cost(cat, &src, e, on_zune, lossless))
                        .sum()
                })
                .unwrap_or(0);
        }
    }
    folder_sizes.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    let sample = config.sample_bytes();
    let selection = config.selection();
    let selecting = !selection.is_default();
    if selecting {
        if sample > 0 {
            result.log("sample_gb is not used while music is chosen for this player");
        }
        let on_zune = device_scans.get(&dest_drive);
        let zune = config.is_zune();
        let cost = |e: &FileEntry| {
            if zune {
                zune_cost(cat, &src, e, on_zune, lossless)
            } else {
                e.size
            }
        };
        add_selection(
            &selection,
            &source_files,
            &playlists,
            &src,
            config.is_ipod(),
            budget,
            &cost,
            &mut used,
            &mut plan,
            result,
        );
    } else if sample > 0 {
        let cap = if budget > 0 {
            sample.min(budget)
        } else {
            sample
        };
        add_album_sample(
            &source_files,
            cap,
            config.sample_seed(),
            &mut used,
            &mut plan,
            result,
        );
    }
    if config.is_zune() && !selecting {
        // on the Zune already, so they cost nothing (`zune_cost`)
        keep_zune_matched(config, cat, &source_files, &mut plan, result);
    }
    for (folder, size) in folder_sizes
        .into_iter()
        .filter(|_| sample == 0 && !selecting)
    {
        if used + size > budget && budget > 0 {
            result.artists_skipped += 1;
            result.log(format!(
                "Skipping {folder}: {} exceeds remaining {dest_label} capacity.",
                format::human_size(size)
            ));
            continue;
        }
        used += size;
        plan.assignments.insert(folder.clone(), dest_drive.clone());
        if config.dest_is_internal() {
            result.artists_internal += 1;
        } else {
            result.artists_sd += 1;
        }
        result.log(format!(
            "{folder} -> {dest_label} ({})",
            format::human_size(size)
        ));
        if let Some(files) = source_files.get(&folder) {
            for e in files {
                plan.desired_files.insert(e.rel_path.clone());
            }
        }
    }
    if config.is_zune() {
        let room = if budget > 0 {
            budget.saturating_sub(used)
        } else {
            u64::MAX
        };
        plan.reconvert = zune_reconvert(config, cat, &src, &plan, room, result);
    }
    if config.is_ipod() {
        add_playlist_tracks(
            &selection,
            cat,
            &src,
            &playlists,
            &dest_drive,
            budget,
            &mut used,
            &mut plan,
            result,
        );
    }
    let desired_fold: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
    if Path::new(&playlists).is_dir() {
        // an empty folder may be a drive that is not mounted: forget nothing
        plan.library_playlists_read = !library_playlist_files(&playlists).is_empty();
        let playlist_files: Vec<_> = fs::read_dir(&playlists)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let lower = name.to_string_lossy().to_ascii_lowercase();
                storage::is_playlist(&lower)
                    && !MANAGED_PLAYLISTS.contains(&lower.as_str())
                    && selection.wants_library_playlist(&name.to_string_lossy())
            })
            .collect();
        let total = playlist_files.len() as u64;
        if let Some(cb) = progress.as_mut() {
            cb("Planning: matching playlists", 0, total.max(1));
        }
        for (index, entry) in playlist_files.iter().enumerate() {
            if let Some(cb) = progress.as_mut() {
                if index == 0 || (index + 1) % 8 == 0 || index + 1 == playlist_files.len() {
                    cb(
                        "Planning: matching playlists",
                        (index + 1) as u64,
                        total.max(1),
                    );
                }
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let tracks = playlist_tracks(&entry.path(), &src);
            let kept: Vec<String> = tracks
                .into_iter()
                .filter(|t| desired_fold.contains(&storage::fold_rel(t)))
                .collect();
            if kept.is_empty() {
                continue;
            }
            plan.playlist.insert(name.clone(), kept);
            plan.playlist_drive.insert(name, dest_drive.clone());
        }
    }
    if !config.is_ipod() {
        add_remote_playlists(&selection, &src, &desired_fold, &mut plan, result);
    }
    Some(plan)
}

/// Walkman: the Navidrome playlists its selection chose, from the playlist
/// cache, with only the tracks this sync puts on the player.
fn add_remote_playlists(
    selection: &crate::selection::Selection,
    src: &str,
    desired_fold: &HashSet<String>,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    use crate::playlists::{Hidden, Origin, RemoteCache};
    let cache = RemoteCache::load_matched(src);
    let Some(cached) = cache.get(Origin::Navidrome) else {
        return;
    };
    // one per name, as Choose music shows them: the one with the most tracks
    // in the library (a name rule names every copy)
    let shown = crate::playlists::hidden(
        &cached
            .playlists
            .iter()
            .map(|p| {
                (
                    Origin::Navidrome,
                    p.name.as_str(),
                    p.tracks.len(),
                    p.missing.len(),
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut out = Vec::new();
    for (p, verdict) in cached.playlists.iter().zip(shown) {
        if !selection.includes_playlist("navidrome", &p.name, &p.id) {
            continue;
        }
        if verdict == Hidden::Duplicate {
            result.log(format!("Navidrome playlist “{}”: skipped, a copy with more tracks in the library has that name", p.name));
            continue;
        }
        let tracks: Vec<String> = p
            .tracks
            .iter()
            .filter(|t| desired_fold.contains(&storage::fold_rel(t)))
            .cloned()
            .collect();
        let stem = crate::playlists::file_stem(&p.name);
        if tracks.is_empty() {
            result.log(format!(
                "Navidrome playlist “{}”: none of its tracks are on this player",
                p.name
            ));
        } else {
            out.push(RemotePlaylist {
                name: p.name.clone(),
                id: p.id.clone(),
                file_name: format!("{stem}.m3u8"),
                tracks,
            });
        }
    }
    // a library and a Navidrome playlist with the same name (compared as the
    // iPod compares them): the one with more tracks on this player stays, the
    // library's on a tie, as on an iPod
    let mut library: Vec<String> = plan.playlist.keys().cloned().collect();
    library.sort();
    let stems: Vec<String> = library
        .iter()
        .map(|n| crate::playlists::strip_playlist_ext(n).to_string())
        .collect();
    let lists: Vec<(Origin, &str, usize, usize)> = library
        .iter()
        .zip(&stems)
        .map(|(n, stem)| (Origin::Library, stem.as_str(), plan.playlist[n].len(), 0))
        .chain(
            out.iter()
                .map(|r| (Origin::Navidrome, r.name.as_str(), r.tracks.len(), 0)),
        )
        .collect();
    let verdicts = crate::playlists::hidden(&lists);
    let (lib_verdicts, nav_verdicts) = verdicts.split_at(library.len());
    for (name, verdict) in library.iter().zip(lib_verdicts) {
        if *verdict == Hidden::Duplicate {
            result.log(format!("Library playlist “{name}”: skipped, a Navidrome playlist with that name has more tracks on this player"));
            plan.playlist.remove(name);
            plan.playlist_drive.remove(name);
        }
    }
    let mut verdicts = nav_verdicts.iter();
    out.retain(|r| {
        let lost = verdicts.next() == Some(&Hidden::Duplicate);
        if lost {
            result.log(format!("Navidrome playlist “{}”: skipped, a library playlist with that name has as many tracks or more", r.name));
        }
        !lost
    });
    if !out.is_empty() {
        result.log(format!(
            "Navidrome: {} playlist(s) chosen for this player (as of {})",
            out.len(),
            format::ago(cached.fetched_at as i64)
        ));
    }
    plan.remote_playlists = Some(out);
}

impl LibraryPlan {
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

fn fnv64(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // splitmix64 finalizer: spread nearby inputs
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// A random sample of whole albums (a file's folder) up to `cap` bytes. Albums
/// are ranked by a hash of the seed and their path, so the same seed picks the
/// same albums every sync, and a new album only takes the place it ranks into.
fn add_album_sample(
    source_files: &HashMap<String, Vec<FileEntry>>,
    cap: u64,
    seed: u64,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let mut albums: HashMap<String, Vec<&FileEntry>> = HashMap::new();
    for entry in source_files.values().flatten() {
        let rel = entry.rel_path.replace('\\', "/");
        let album = rel
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        albums
            .entry(storage::fold_rel(&album))
            .or_default()
            .push(entry);
    }
    let total: u64 = albums.values().flatten().map(|e| e.size).sum();
    let mut ranked: Vec<(u64, &String)> = albums
        .keys()
        .map(|k| (fnv64(seed, k.as_bytes()), k))
        .collect();
    ranked.sort();
    let (mut picked, mut bytes) = (0usize, 0u64);
    for (_, key) in ranked {
        let files = &albums[key];
        let size: u64 = files.iter().map(|e| e.size).sum();
        if bytes + size > cap {
            continue;
        }
        bytes += size;
        picked += 1;
        for e in files {
            plan.desired_files.insert(e.rel_path.clone());
            plan.extra_files.push((*e).clone());
        }
    }
    *used += bytes;
    result.log(format!(
        "Sample: {picked} of {} albums, {} of {} (seed {seed})",
        albums.len(),
        format::human_size(bytes),
        format::human_size(total)
    ));
}

/// The music chosen for this player (`selection` in its profile), most specific
/// choices first so a budget cuts whole-artist choices before single tracks.
#[allow(clippy::too_many_arguments)]
fn add_selection(
    sel: &crate::selection::Selection,
    source_files: &HashMap<String, Vec<FileEntry>>,
    playlist_dir: &str,
    src: &str,
    ipod: bool,
    budget: u64,
    // what a file takes on the player (a Zune's converted files are smaller)
    cost: &dyn Fn(&FileEntry) -> u64,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let _span = crate::trace::span("sync.add_selection");
    use crate::selection::{resolve, LibraryPlaylist, Reason};
    let library: Vec<FileEntry> = source_files.values().flatten().cloned().collect();
    let lists: Vec<LibraryPlaylist> = if Path::new(playlist_dir).is_dir() {
        library_playlist_files(playlist_dir)
            .into_iter()
            .map(|f| LibraryPlaylist {
                name: f
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                tracks: playlist_tracks(&f, src),
                ..LibraryPlaylist::default()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut lists = lists;
    lists.extend(crate::playlists::RemoteCache::load_matched(src).resolver_lists());
    let mut liked: HashSet<String> = HashSet::new();
    if sel.likes {
        let index = crate::likes::LibraryIndex::from_catalog(src);
        let state = crate::likes::State::load(&crate::paths::likes_state_path());
        let tracks = index.liked_tracks(&state);
        result.log(format!(
            "Liked songs: {} of {} found in the library",
            tracks.len(),
            state.liked.len()
        ));
        liked.extend(tracks.iter().map(|t| storage::fold_rel(t)));
        lists.push(LibraryPlaylist {
            origin: crate::selection::LIKES.into(),
            name: "Liked Songs".into(),
            tracks,
            ..LibraryPlaylist::default()
        });
    }
    let resolved = resolve(sel, &library, &lists);
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut cut: Vec<(String, usize)> = Vec::new();
    for (entry, reason) in resolved.files {
        let size = cost(&entry);
        if budget > 0 && *used + size > budget {
            let label = reason.describe();
            match cut.iter_mut().find(|(l, _)| *l == label) {
                Some((_, n)) => *n += 1,
                None => cut.push((label, 1)),
            }
            continue;
        }
        *used += size;
        bytes += size;
        files += 1;
        if reason != Reason::Library {
            plan.why
                .insert(storage::fold_rel(&entry.rel_path), reason.describe());
        }
        if ipod && liked.contains(&storage::fold_rel(&entry.rel_path)) {
            // the iPod's Liked Songs names it: a likes apply copies it at once
            let device = plan.device_rel(&entry.rel_path);
            plan.playlist_refs.insert(storage::fold_rel(&device));
        }
        plan.desired_files.insert(entry.rel_path.clone());
        plan.extra_files.push(entry);
    }
    result.log(format!(
        "Music on this player: {} — {files} file(s), {}",
        sel.summary(),
        format::human_size(bytes)
    ));
    for (rule, n) in &resolved.counts {
        if *n > 0 {
            result.log(format!("  + {}: {n} file(s)", rule.describe()));
        }
    }
    for rule in &resolved.unresolved {
        result.log(format!(
            "  ! {}: matches nothing in the library (moved or deleted?)",
            rule.describe()
        ));
    }
    for rule in &resolved.deferred {
        result.log(format!(
            "  ~ {}: nothing cached from that source yet — press p in Choose music{}",
            rule.describe(),
            if ipod {
                " (the iPod's playlist step still writes it when it reads the source)"
            } else {
                ""
            }
        ));
    }
    for (label, n) in &cut {
        result.artists_skipped += 1;
        result.log(format!("  over budget: {n} file(s) from {label} left out"));
    }
}

/// A playlist file name without its extension, case folded.
fn playlist_stem(name: &str) -> String {
    let lower = name.to_lowercase();
    lower
        .strip_suffix(".m3u8")
        .or_else(|| lower.strip_suffix(".m3u"))
        .unwrap_or(&lower)
        .to_string()
}

/// Library playlists (`playlist_dir`), excluding the ones the likes sync manages.
pub(crate) fn library_playlist_files(playlist_dir: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(playlist_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            storage::is_playlist(&lower) && !MANAGED_PLAYLISTS.contains(&lower.as_str())
        })
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

/// iPod: the library tracks that playlists will reference on the device (the
/// library playlists, `/Playlists`, and playlists in the music folder such as
/// AudioMuse mixes) join the plan even when their folder was excluded or did
/// not fit, so no playlist points at a missing file. Not Liked Songs: the likes
/// sync writes it unasked, so liked tracks go on only when something else
/// chooses them or the selection's `likes` is on (`add_selection`).
#[allow(clippy::too_many_arguments)]
fn add_playlist_tracks(
    selection: &crate::selection::Selection,
    cat: &Catalog,
    src: &str,
    playlist_dir: &str,
    dest: &str,
    budget: u64,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let mut refs: Vec<String> = Vec::new();
    // library playlists left out of this player's selection, by name: their
    // tracks are not pulled in, and their old copy on the iPod is removed
    let mut left_out: HashSet<String> = HashSet::new();
    if Path::new(playlist_dir).is_dir() {
        for file in library_playlist_files(playlist_dir) {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if selection.wants_library_playlist(&name) {
                refs.extend(playlist_tracks(&file, src));
            } else {
                left_out.insert(playlist_stem(&name));
            }
        }
    }
    if let Some((root, folder)) = ipod_layout(dest) {
        let skip = |file: &Path| {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            MANAGED_PLAYLISTS.contains(&name.to_lowercase().as_str())
                || left_out.contains(&playlist_stem(&name))
        };
        refs.extend(device_playlist_refs(&root, &folder, &skip));
    }
    if refs.is_empty() {
        return;
    }
    let twins = cat.case_twins(src);
    // library files by path, and by the short name they get on an iPod
    let all: Vec<FileEntry> = source_files_from_catalog(cat, src, &resolve_source_folders(src))
        .into_values()
        .flatten()
        .collect();
    let by_fold: HashMap<String, &FileEntry> = all
        .iter()
        .map(|e| (storage::fold_rel(&e.rel_path), e))
        .collect();
    let by_short: HashMap<String, &FileEntry> = if plan.short_names {
        all.iter()
            .map(|e| (storage::fold_rel(&plan.device_rel(&e.rel_path)), e))
            .collect()
    } else {
        HashMap::new()
    };
    let desired: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
    let mut seen = HashSet::new();
    let (mut added, mut absent, mut over) = (0usize, 0usize, 0usize);
    for r in &refs {
        let key = storage::fold_rel(r);
        let entry = by_fold
            .get(&key)
            .or_else(|| by_short.get(&key))
            .map(|e| (*e).clone())
            .or_else(|| {
                // whether the disk has it now is chance in one of two twins
                let known = !twins.iter().any(|t| t.holds(&key));
                known.then(|| source_entry(src, r)).flatten()
            });
        // the path a playlist will name on the device
        let device = match &entry {
            Some(e) => plan.device_rel(&e.rel_path),
            None if plan.short_names && !crate::ipod::is_short_layout(r) => {
                crate::ipod::short_path(r)
            }
            None => r.clone(),
        };
        plan.playlist_refs.insert(storage::fold_rel(&device));
        if !seen.insert(key) {
            continue;
        }
        let Some(entry) = entry else {
            absent += 1;
            continue;
        };
        if desired.contains(&storage::fold_rel(&entry.rel_path)) {
            continue;
        }
        if budget > 0 && *used + entry.size > budget {
            over += 1;
            continue;
        }
        *used += entry.size;
        plan.desired_files.insert(entry.rel_path.clone());
        plan.extra_files.push(entry);
        added += 1;
    }
    if added > 0 {
        result.log(format!(
            "Playlists: {added} track(s) from outside the synced folders"
        ));
    }
    if over > 0 {
        result.log(format!(
            "Playlists: {over} track(s) skipped, over the iPod's budget"
        ));
    }
    if absent > 0 {
        result.log(format!(
            "Playlists: {absent} track(s) are not in the library (kept as they are)"
        ));
    }
}

/// A library file found on disk (the catalog has not indexed it yet).
fn source_entry(src: &str, rel: &str) -> Option<FileEntry> {
    let path = Path::new(src).join(rel.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR));
    let name = path.file_name()?.to_str()?;
    if !storage::is_audio(name) {
        return None;
    }
    let md = fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let mtime = clock::modified(&md).as_secs_f64();
    Some(FileEntry {
        // as the catalog writes it
        rel_path: rel.replace('\\', "/"),
        size: md.len(),
        mtime,
        content_key: String::new(),
    })
}

/// iPod volume root and its music folder relative to it ("iPod_Control/Music"),
/// in the on-disk spelling: the iTunesDB and the playlists store exact paths.
pub fn ipod_layout(dest: &str) -> Option<(PathBuf, String)> {
    if dest.is_empty() || storage::is_remote(dest) {
        return None;
    }
    let root = PathBuf::from(walkman::volume_root(dest));
    if !crate::ipod::device::is_ipod_root(&root) {
        return None;
    }
    let rel = Path::new(dest)
        .strip_prefix(&root)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|_| PathBuf::from("Music"));
    let mut on_disk = root.clone();
    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy().into_owned();
        on_disk = walkman::child_named(&on_disk, &name).unwrap_or_else(|| on_disk.join(&name));
        parts.push(
            on_disk
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(name),
        );
    }
    let folder = if parts.is_empty() {
        "Music".to_string()
    } else {
        parts.join("/")
    };
    Some((root, folder))
}

/// [`ipod_layout`] of the active iPod, when it may be written to.
fn writable_ipod(config: &AppConfig) -> Option<(PathBuf, String)> {
    let layout = ipod_layout(&config.dest_drive())?;
    config.target_refusal().is_none().then_some(layout)
}

/// A playlist line on an iPod -> its path inside the music folder. `base` is
/// the playlist's own folder (relative to the root). Absolute lines may name
/// the music folder or the Rockbox-era `/Music`.
fn ipod_entry_rel(line: &str, folder: &str, base: &str) -> Option<String> {
    let entry = line
        .trim()
        .trim_start_matches('\u{feff}')
        .trim_matches('"')
        .replace('\\', "/");
    if entry.is_empty() || entry.starts_with('#') {
        return None;
    }
    let full = match entry.strip_prefix('/') {
        Some(abs) => crate::ipod::normpath(abs),
        None => crate::ipod::normpath(&format!("{base}/{entry}")),
    };
    for prefix in [folder, "Music"] {
        let n = prefix.len();
        if full.len() > n + 1
            && full.as_bytes()[n] == b'/'
            && full[..n].eq_ignore_ascii_case(prefix)
        {
            return Some(full[n + 1..].to_string());
        }
    }
    None
}

/// Tracks the playlists already on an iPod reference, relative to its music folder.
fn device_playlist_refs(root: &Path, folder: &str, skip: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let mut refs = Vec::new();
    for base in [crate::ipod::PLAYLISTS, folder] {
        for file in storage::playlist_files(&root.join(base)) {
            if skip(&file) {
                continue;
            }
            let raw = fs::read(&file).unwrap_or_default();
            for line in String::from_utf8_lossy(&raw).lines() {
                refs.extend(ipod_entry_rel(line, folder, base));
            }
        }
    }
    refs
}

/// Point playlist lines at where their file now is: `/Music/...` lines (from
/// Rockbox tools such as navibeat) and library paths moved to short `Fnn/`
/// names. `/Playlists` lines stay absolute; playlists inside the music folder
/// (Liked Songs) stay relative. Returns how many playlist files changed.
pub fn fix_ipod_playlist_paths(root: &Path, folder: &str) -> usize {
    let prefix = format!("/{folder}/");
    let music = root.join(folder);
    let mut changed = 0;
    for base in [crate::ipod::PLAYLISTS, folder] {
        let absolute = base == crate::ipod::PLAYLISTS;
        for file in storage::playlist_files(&root.join(base)) {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let mut dirty = false;
            let lines: Vec<String> = text
                .split('\n')
                .map(|line| {
                    let body = line.trim_end_matches('\r');
                    let Some(rel) = ipod_entry_rel(body, folder, base) else {
                        return line.to_string();
                    };
                    let target = if music.join(&rel).is_file() {
                        rel
                    } else if !crate::ipod::uses_short_names(folder) {
                        return line.to_string();
                    } else {
                        let short = crate::ipod::short_path(&rel);
                        if !music.join(&short).is_file() {
                            return line.to_string();
                        }
                        short
                    };
                    let fixed = if absolute {
                        format!("{prefix}{target}")
                    } else {
                        target
                    };
                    if fixed == body.trim_start_matches('\u{feff}') {
                        return line.to_string();
                    }
                    dirty = true;
                    let bom = if body.starts_with('\u{feff}') {
                        "\u{feff}"
                    } else {
                        ""
                    };
                    format!("{bom}{fixed}{}", &line[body.len()..])
                })
                .collect();
            if dirty {
                let written = atomic::write(&file, lines.join("\n").as_bytes());
                changed += usize::from(written.is_ok());
            }
        }
    }
    changed
}

/// A song that [`migrate_ipod_layout`] moved, by its paths in the music folder.
struct MovedSong {
    /// None when it came from another folder, which no plan looks in.
    old: Option<String>,
    new: String,
}

/// Bring a plan made before [`migrate_ipod_layout`] up to date with it. `scan`
/// is the player as the plan saw it. Returns what is to be removed, by the
/// names of now.
///
/// A song may have moved to where the plan puts one. That one is not removed,
/// and it is copied only if it is another song than the one now there.
fn follow_moved_songs(
    moved: &[MovedSong],
    dest: &str,
    scan: Option<&DeviceScan>,
    jobs: &mut Vec<CopyJob>,
    stale: &[String],
) -> Vec<String> {
    let new_of: HashMap<String, &str> = moved
        .iter()
        .filter_map(|m| Some((storage::fold_rel(m.old.as_ref()?), m.new.as_str())))
        .collect();
    let old_of: HashMap<String, Option<&String>> = moved
        .iter()
        .map(|m| (storage::fold_rel(&m.new), m.old.as_ref()))
        .collect();
    let planned: HashSet<String> = jobs
        .iter()
        .map(|j| storage::fold_rel(&j.rel_path))
        .collect();

    jobs.retain_mut(|job| {
        let from = dest_relative(&job.adopt_from, dest)
            .and_then(|rel| new_of.get(&storage::fold_rel(&rel)));
        if let Some(new) = from {
            if storage::fold_rel(new) == storage::fold_rel(&job.rel_path) {
                return false; // it is where the plan moves it to
            }
            if planned.contains(&storage::fold_rel(new)) {
                // another planned song is this same file, and keeps it
                job.adopt_from.clear();
                job.op = CopyOp::Add;
            } else {
                job.adopt_from = storage::join(dest, &[new]);
            }
        }
        let Some(old) = old_of.get(&storage::fold_rel(&job.rel_path)) else {
            return true;
        };
        let held = old
            .and_then(|old| scan?.content_keys.get(&storage::fold_rel(old)))
            .map_or("", String::as_str);
        let differs = !held.is_empty() && !job.content_key.is_empty() && held != job.content_key;
        differs
            || fs::metadata(&job.dst)
                .map(|m| m.len() != job.transfer_bytes)
                .unwrap_or(true)
    });

    stale
        .iter()
        .filter_map(|rel| match new_of.get(&storage::fold_rel(rel)) {
            Some(new) if planned.contains(&storage::fold_rel(new)) => None,
            Some(new) => Some(new.to_string()),
            None => Some(rel.clone()),
        })
        .collect()
}

/// iPod: put this app's music where the iPod's firmware lists it, and point
/// playlists at the moved files.
/// - In `iPod_Control/Music` (Apple, RepriseOS, Rockbox): long paths move to
///   short `Fnn/` names (RepriseOS skips long paths).
/// - On RockWheel (`/Music`): music an earlier sync left in
///   `iPod_Control/Music` moves out, back to the library's names, since
///   RockWheel lists that folder only from an iTunesDB.
///
/// Returns the songs that moved: a plan made before still has their old names
/// ([`follow_moved_songs`]).
fn migrate_ipod_layout(config: &AppConfig, dest: &str, result: &mut SyncResult) -> Vec<MovedSong> {
    let Some((root, folder)) = ipod_layout(dest) else {
        return Vec::new();
    };
    if let Some(why) = config.refusal_for(dest) {
        result.log(why);
        return Vec::new();
    }
    let mut logs = Vec::new();
    let moved: Vec<MovedSong> = if crate::ipod::uses_short_names(&folder) {
        let prefix = format!("{}/", folder.trim_matches('/'));
        let inner = |rel: &str| rel.strip_prefix(&prefix).map(str::to_string);
        crate::ipod::migrate_to_short_paths(&root, &folder, &mut logs)
            .into_iter()
            .filter_map(|(old, new)| {
                Some(MovedSong {
                    old: inner(&old),
                    new: inner(&new)?,
                })
            })
            .collect()
    } else {
        let library: Vec<String> = Catalog::open(None)
            .map(|cat| {
                cat.files_for(catalog::KIND_SOURCE, Some(&config.source_dir()))
                    .into_iter()
                    .map(|r| r.rel)
                    .collect()
            })
            .unwrap_or_default();
        crate::ipod::rockwheel::migrate_out_of_control(&root, &folder, &library, &mut logs)
            .into_iter()
            .map(|(_, new)| MovedSong { old: None, new })
            .collect()
    };
    for l in logs {
        result.log(l);
    }
    let fixed = fix_ipod_playlist_paths(&root, &folder);
    if fixed > 0 {
        result.log(format!(
            "Playlists: {fixed} file(s) now point at the moved music"
        ));
    }
    moved
}

/// iPod: delete macOS's `._*` files from the folders a sync writes.
fn clean_ipod_apple_double(config: &AppConfig, result: &mut SyncResult) {
    let Some((root, folder)) = writable_ipod(config) else {
        return;
    };
    let removed = crate::ipod::rockwheel::clean_apple_double(
        &root,
        &[folder.as_str(), crate::ipod::PLAYLISTS, ".walkman-sync"],
    );
    if removed > 0 {
        result.log(format!("iPod: removed {removed} macOS ._ file(s)"));
    }
}

/// Map a playlist line onto a source-relative path without touching the network.
/// Prefer paths that already look catalog-relative; otherwise strip the source prefix
/// as a string. Never `canonicalize` (UNC round-trips hang planning).
pub(crate) fn playlist_tracks(path: &Path, source_dir: &str) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    let src = PathBuf::from(source_dir);
    let playlist_dir = path.parent().unwrap_or(&src);
    for raw in text.lines() {
        let line = raw.trim().trim_matches('"');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let normalized = line.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR);
        let candidate = PathBuf::from(&normalized);
        if let Some(rel) = strip_source_prefix(&candidate, source_dir) {
            tracks.push(rel);
            continue;
        }
        if !candidate.is_absolute() {
            if let Some(rel) = strip_source_prefix(&src.join(&candidate), source_dir) {
                tracks.push(rel);
                continue;
            }
            let joined = playlist_dir.join(&candidate);
            if let Some(rel) = strip_source_prefix(&joined, source_dir) {
                tracks.push(rel);
                continue;
            }
        }
        tracks.push(normalized);
    }
    tracks
}

fn strip_source_prefix(path: &Path, source_dir: &str) -> Option<String> {
    let path = path.to_string_lossy();
    let folded = storage::fold_path(&path);
    let src = storage::fold_path(source_dir);
    let src = src.trim_end_matches(['\\', '/']);
    folded.strip_prefix(src)?;
    // folding keeps every length: the rest as it was written, for its case
    let rest = path.get(src.len()..)?;
    let rest = rest.trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        return None;
    }
    Some(rest.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))
}

pub fn build_copy_jobs(
    config: &AppConfig,
    plan: &LibraryPlan,
    device_scans: &HashMap<String, DeviceScan>,
) -> Vec<CopyJob> {
    let mut span = crate::trace::span("sync.build_copy_jobs");
    let jobs = build_copy_jobs_inner(config, plan, device_scans);
    span.rows(jobs.len());
    jobs
}

fn build_copy_jobs_inner(
    config: &AppConfig,
    plan: &LibraryPlan,
    device_scans: &HashMap<String, DeviceScan>,
) -> Vec<CopyJob> {
    let dest_drive = config.dest_drive();
    let other_drive = config.other_drive();
    let empty_scan = DeviceScan::default();
    let dest_scan = device_scans.get(&dest_drive).unwrap_or(&empty_scan);
    let other_scan = device_scans.get(&other_drive).unwrap_or(&empty_scan);
    let dest_manifest = Manifest::load(&dest_drive);
    let mut jobs = Vec::new();
    let src_root = config.source_dir();
    let mut entries: Vec<&FileEntry> = Vec::new();
    for (folder, assigned) in &plan.assignments {
        if storage::fold_path(assigned) != storage::fold_path(&dest_drive) {
            continue;
        }
        if let Some(files) = plan.source_files.get(folder) {
            entries.extend(files);
        }
    }
    entries.extend(&plan.extra_files);
    let mut taken: HashSet<String> = HashSet::new();
    {
        for entry in entries {
            let source_rel = &entry.rel_path;
            let device_rel = plan.device_rel(source_rel);
            if !taken.insert(storage::fold_rel(&device_rel)) {
                continue; // two library files with one short name (vanishingly rare)
            }
            let rel = &device_rel;
            let src = storage::join(&src_root, &[source_rel]);
            let source_key = if entry.content_key.is_empty() {
                None
            } else {
                Some(entry.content_key.as_str())
            };
            let dest_meta = dest_scan.lookup(rel);
            let dest_size = dest_meta.map(|(s, _)| s);
            let dest_key = dest_scan
                .content_keys
                .get(&storage::fold_rel(rel))
                .cloned()
                .or_else(|| dest_manifest.lookup(rel).map(|r| r.content_key.clone()))
                .unwrap_or_default();
            let again = plan.reconvert.contains(&storage::fold_rel(source_rel));
            if !again
                && dest_manifest.up_to_date(rel, entry.size, entry.mtime, dest_size, source_key)
            {
                continue;
            }
            if let Some((dst_size, _)) = dest_meta.filter(|_| !again) {
                let sk = source_key.unwrap_or("");
                let both = !sk.is_empty() && !dest_key.is_empty();
                if both && dest_key == sk && entry.size == dst_size {
                    continue;
                }
                if !both && entry.size == dst_size {
                    continue;
                }
            }
            let mut adopt_from = String::new();
            if dest_meta.is_none() && !config.keep_existing() {
                if let Some(held) = plan.moves.get(&storage::fold_rel(source_rel)) {
                    adopt_from = storage::join(&dest_drive, &[held]);
                } else if let Some(key) = source_key {
                    if let Some(held) = dest_scan.rel_for_key(key) {
                        adopt_from = storage::join(&dest_drive, &[&held]);
                    } else if let Some(held) = other_scan.rel_for_key(key) {
                        adopt_from = storage::join(&other_drive, &[&held]);
                    }
                }
            }
            let op = if !adopt_from.is_empty() {
                CopyOp::Adopt
            } else if dest_meta.is_some() {
                CopyOp::Replace
            } else {
                CopyOp::Add
            };
            jobs.push(CopyJob {
                src,
                dst: storage::join(&dest_drive, &[rel]),
                rel_path: rel.clone(),
                source_rel: if plan.short_names {
                    source_rel.clone()
                } else {
                    String::new()
                },
                transfer_bytes: entry.size,
                source_mtime: entry.mtime,
                content_key: source_key.unwrap_or("").to_string(),
                adopt_from,
                op,
            });
        }
    }
    sort_copy_jobs(&mut jobs);
    jobs
}

fn sort_copy_jobs(jobs: &mut [CopyJob]) {
    jobs.sort_by_key(|job| job.op.transfer_rank());
}

fn dest_relative(path: &str, dest: &str) -> Option<String> {
    let folded = storage::fold_path(path);
    let dest = storage::fold_path(dest);
    let dest = dest.trim_end_matches(['\\', '/']);
    let rest = folded.strip_prefix(dest)?;
    let rest = rest.trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        None
    } else {
        Some(rest.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))
    }
}

fn dest_adopt_held(jobs: &[CopyJob], dest: &str) -> HashSet<String> {
    jobs.iter()
        .filter(|job| job.op == CopyOp::Adopt && !job.adopt_from.is_empty())
        .filter_map(|job| dest_relative(&job.adopt_from, dest))
        .map(|rel| storage::fold_rel(&rel))
        .collect()
}

fn partition_stale<'a>(
    stale: &'a [String],
    held: &HashSet<String>,
) -> (Vec<&'a String>, Vec<&'a String>) {
    let mut ready = Vec::new();
    let mut deferred = Vec::new();
    for rel in stale {
        if held.contains(&storage::fold_rel(rel)) {
            deferred.push(rel);
        } else {
            ready.push(rel);
        }
    }
    (ready, deferred)
}

/// A file a sync puts on the player.
#[derive(Clone, Debug, Default)]
pub struct NewFile {
    /// Its library path.
    pub rel: String,
    pub bytes: u64,
}

/// A file a sync takes off the player.
#[derive(Clone, Debug, Default)]
pub struct RemovedFile {
    /// The library path it came from, or its path on the player.
    pub rel: String,
    /// Its size there; 0 for leftovers, whose size is not read.
    pub bytes: u64,
    /// Music, not a leftover such as cover art or a hidden `._` file.
    pub music: bool,
    /// The library still has it.
    pub in_library: bool,
}

/// What a sync does in one top-level folder.
#[derive(Clone, Debug, Default)]
pub struct AlbumChange {
    pub name: String,
    pub added: Vec<NewFile>,
    /// Files that take the place of an older version on the player.
    pub replaced: Vec<NewFile>,
    /// Size on the player of the versions `replaced` takes the place of.
    pub replaced_bytes: u64,
    pub removed: Vec<RemovedFile>,
}

impl AlbumChange {
    /// Files to copy: new ones and new versions.
    pub fn add_files(&self) -> u32 {
        (self.added.len() + self.replaced.len()) as u32
    }

    pub fn remove_files(&self) -> u32 {
        self.removed.len() as u32
    }

    pub fn add_bytes(&self) -> u64 {
        let files = self.added.iter().chain(&self.replaced);
        files.map(|f| f.bytes).sum()
    }

    /// The old versions' bytes too, as they are freed.
    pub fn remove_bytes(&self) -> u64 {
        self.replaced_bytes + self.removed.iter().map(|f| f.bytes).sum::<u64>()
    }

    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.replaced.is_empty() && self.removed.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlanDiff {
    /// Folders the player has no music from yet.
    pub added: Vec<AlbumChange>,
    /// Folders the player has music from, before and after.
    pub modified: Vec<AlbumChange>,
    /// Folders the player keeps no music from.
    pub removed: Vec<AlbumChange>,
    /// Files already on the player that a sync leaves as they are (neither
    /// replaced, renamed nor removed), and their size there.
    pub unchanged: usize,
    pub unchanged_bytes: u64,
    /// Files already on the player that are renamed into place (the library
    /// file moved), not copied again.
    pub moved: u32,
}

impl PlanDiff {
    /// Every folder a sync changes something in.
    pub fn folders(&self) -> impl Iterator<Item = &AlbumChange> {
        self.added.iter().chain(&self.modified).chain(&self.removed)
    }

    pub fn add_files(&self) -> u32 {
        self.folders().map(AlbumChange::add_files).sum()
    }

    pub fn remove_files(&self) -> u32 {
        self.folders().map(AlbumChange::remove_files).sum()
    }

    /// The songs among `remove_files`: no hidden files or cover art.
    pub fn remove_songs(&self) -> usize {
        let files = self.folders().flat_map(|a| &a.removed);
        files.filter(|f| f.music).count()
    }

    pub fn add_bytes(&self) -> u64 {
        self.folders().map(AlbumChange::add_bytes).sum()
    }

    pub fn remove_bytes(&self) -> u64 {
        self.folders().map(AlbumChange::remove_bytes).sum()
    }

    pub fn net_bytes(&self) -> i64 {
        self.add_bytes() as i64 - self.remove_bytes() as i64
    }
}

fn album_folder(rel: &str) -> String {
    Path::new(rel)
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_else(|| rel.to_string())
}

fn sort_changes(rows: &mut [AlbumChange]) {
    rows.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
}

/// What a sync would do by a report. Making it reads the manifest on the
/// player, so that is done once, for all that show it.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// By album, for the Preview and the dashboard.
    pub diff: PlanDiff,
    /// Bytes the player's volume gains and loses.
    pub add: u64,
    pub remove: u64,
}

impl Changes {
    pub fn of(config: &AppConfig, report: &ScanReport) -> Self {
        let jobs = match &report.plan {
            Some(plan) => build_copy_jobs(config, plan, &report.device_scans),
            None => Vec::new(),
        };
        let _span = crate::trace::span("sync.changes");
        let dest = config.dest_drive();
        let (add, remove) = dest_space_delta(&dest, report, &jobs);
        // files left alone are no part of what a sync changes
        let scan = report.device_scans.get(&dest);
        let without_kept = scan.filter(|_| !report.kept_twins.is_empty()).map(|scan| {
            let mut scan = scan.clone();
            for files in scan.artist_files.values_mut() {
                files.retain(|rel| !report.kept_twins.contains(&storage::fold_rel(rel)));
            }
            scan
        });
        let diff = classify_plan_diff(
            report.plan.as_ref(),
            without_kept.as_ref().or(scan),
            &dest,
            &jobs,
            &report.stale_files,
            &report.device_names,
        );
        Self { diff, add, remove }
    }
}

/// `names` maps an iPod's folded `Fnn/` paths to library paths (empty on
/// other players): files are grouped by the library album they came from.
/// An `Fnn/` file it does not name is not this app's and stays.
pub fn classify_plan_diff(
    plan: Option<&LibraryPlan>,
    dest_scan: Option<&DeviceScan>,
    dest_root: &str,
    jobs: &[CopyJob],
    stale: &[String],
    names: &HashMap<String, String>,
) -> PlanDiff {
    let dest_fold = storage::fold_path(dest_root);
    let dest_scan = dest_scan.cloned().unwrap_or_default();
    // top-level folders with music planned: whole assigned folders, plus the
    // folders of files chosen one by one (selection, sample, playlists)
    let planned: HashMap<String, String> = plan
        .map(|p| {
            p.assignments
                .keys()
                .cloned()
                .chain(p.extra_files.iter().map(|e| album_folder(&e.rel_path)))
                .map(|name| (storage::fold_rel(&name), name))
                .collect()
        })
        .unwrap_or_default();
    // the library path a device file stands for; None: not ours, kept
    let library_rel = |rel: &str| -> Option<String> {
        if names.is_empty() {
            return Some(rel.to_string());
        }
        match names.get(&storage::fold_rel(rel)) {
            Some(lib) => Some(lib.clone()),
            None if crate::ipod::is_short_layout(&rel.replace('\\', "/")) => None,
            None => Some(rel.to_string()),
        }
    };
    // album folder (folded) -> (its name, the device files in it)
    let mut dest_files: HashMap<String, (String, Vec<String>)> = HashMap::new();
    let mut device_rels: Vec<&String> = dest_scan.artist_files.values().flatten().collect();
    device_rels.sort();
    for rel in device_rels {
        let Some(lib) = library_rel(rel) else {
            continue;
        };
        let folder = album_folder(&lib);
        dest_files
            .entry(storage::fold_rel(&folder))
            .or_insert_with(|| (folder, Vec::new()))
            .1
            .push(rel.clone());
    }
    let dest_albums: HashMap<String, String> = dest_files
        .iter()
        .map(|(fold, (name, _))| (fold.clone(), name.clone()))
        .collect();

    let mut work: HashMap<String, AlbumChange> = HashMap::new();
    let ensure = |map: &mut HashMap<String, AlbumChange>, fold: &str, fallback: &str| {
        map.entry(fold.to_string()).or_insert_with(|| AlbumChange {
            name: planned
                .get(fold)
                .cloned()
                .or_else(|| dest_albums.get(fold).cloned())
                .unwrap_or_else(|| fallback.to_string()),
            ..AlbumChange::default()
        });
    };

    // files on the player a job renames into place: neither added nor removed
    let held = dest_adopt_held(jobs, dest_root);
    let mut moved = 0u32;
    for job in jobs {
        if job.op == CopyOp::Adopt && storage::fold_path(&job.adopt_from).starts_with(&dest_fold) {
            moved += 1;
            continue;
        }
        let folder = album_folder(job.library_rel());
        let fold = storage::fold_rel(&folder);
        ensure(&mut work, &fold, &folder);
        let row = work.get_mut(&fold).unwrap();
        let file = NewFile {
            rel: job.library_rel().to_string(),
            bytes: job.transfer_bytes,
        };
        if job.op == CopyOp::Replace {
            row.replaced.push(file);
            row.replaced_bytes += dest_scan.lookup(&job.rel_path).map_or(0, |(old, _)| old);
        } else {
            row.added.push(file);
        }
    }

    // exactly the files a sync removes: one in a folder no longer chosen stays
    // when a playlist on the player names it, or when nothing is to be removed
    let library: HashSet<String> = plan
        .filter(|_| !stale.is_empty())
        .map(|p| p.source_files.values().flatten())
        .into_iter()
        .flatten()
        .map(|e| storage::fold_rel(&e.rel_path))
        .collect();
    let mut stale_folds: HashSet<String> = HashSet::new();
    for rel in stale {
        let key = storage::fold_rel(rel);
        if held.contains(&key) || !stale_folds.insert(key) {
            continue;
        }
        let name = library_rel(rel).unwrap_or_else(|| rel.clone());
        let folder = album_folder(&name);
        let fold = storage::fold_rel(&folder);
        ensure(&mut work, &fold, &folder);
        work.get_mut(&fold).unwrap().removed.push(RemovedFile {
            bytes: dest_scan.lookup(rel).map_or(0, |(size, _)| size),
            music: storage::is_audio(rel.rsplit(['/', '\\']).next().unwrap_or(rel)),
            in_library: library.contains(&storage::fold_rel(&name)),
            rel: name,
        });
    }

    let mut diff = PlanDiff {
        moved,
        ..PlanDiff::default()
    };
    // device files a sync writes over: not kept as they are
    let replaced: HashSet<String> = jobs
        .iter()
        .filter(|job| job.op == CopyOp::Replace)
        .map(|job| storage::fold_rel(&job.rel_path))
        .collect();
    // folders with a file that stays
    let mut keeping: HashSet<&String> = HashSet::new();
    for (fold, (_, files)) in &dest_files {
        let mut seen: HashSet<String> = HashSet::new();
        for rel in files {
            let key = storage::fold_rel(rel);
            if replaced.contains(&key)
                || stale_folds.contains(&key)
                || held.contains(&key)
                || !seen.insert(key)
            {
                continue;
            }
            keeping.insert(fold);
            diff.unchanged += 1;
            diff.unchanged_bytes += dest_scan.lookup(rel).map(|(sz, _)| sz).unwrap_or(0);
        }
    }

    for (fold, change) in work {
        if change.is_empty() {
            continue;
        }
        let stays = planned.contains_key(&fold) || keeping.contains(&fold);
        let rows = match (stays, dest_albums.contains_key(&fold)) {
            (true, true) => &mut diff.modified,
            (true, false) => &mut diff.added,
            (false, _) => &mut diff.removed,
        };
        rows.push(change);
    }

    sort_changes(&mut diff.added);
    sort_changes(&mut diff.modified);
    sort_changes(&mut diff.removed);
    diff
}

/// Bytes the dest volume will gain and lose once this sync finishes.
fn dest_space_delta(dest: &str, report: &ScanReport, jobs: &[CopyJob]) -> (u64, u64) {
    let dest_fold = storage::fold_path(dest);
    let add = jobs
        .iter()
        .map(|job| match job.op {
            CopyOp::Add => job.transfer_bytes,
            CopyOp::Replace => 0,
            CopyOp::Adopt => {
                if storage::fold_path(&job.adopt_from).starts_with(&dest_fold) {
                    0
                } else {
                    job.transfer_bytes
                }
            }
        })
        .sum();
    let scan = report.device_scans.get(dest);
    let held = dest_adopt_held(jobs, dest);
    let remove = report
        .stale_files
        .iter()
        .filter(|rel| !held.contains(&storage::fold_rel(rel)))
        .map(|rel| {
            scan.and_then(|s| s.lookup(rel).map(|(sz, _)| sz))
                .unwrap_or(0)
        })
        .sum();
    (add, remove)
}

pub fn execute_copies(config: &AppConfig, jobs: &[CopyJob], progress: ProgressFn) -> SyncResult {
    let mut ordered = jobs.to_vec();
    sort_copy_jobs(&mut ordered);
    execute_copies_ordered(config, &ordered, progress)
}

fn execute_copies_ordered(
    config: &AppConfig,
    jobs: &[CopyJob],
    progress: ProgressFn,
) -> SyncResult {
    let mut result = SyncResult::default();
    let dest = config.dest_drive();
    if let Some(why) = config.target_refusal() {
        result.failed = jobs.len() as u32;
        result.log(why);
        return result;
    }
    let mut manifest = Manifest::load(&dest);
    let cat = Catalog::open(None).ok();
    let dest_kind = if config.dest_is_internal() {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let total: u64 = jobs.iter().map(|j| j.transfer_bytes).sum();
    let mut done = 0u64;
    for job in jobs {
        let label = job.progress_label();
        progress(&label, done, total);
        // planned for another drive than the one just checked
        if dest_relative(&job.dst, &dest).is_none() {
            result.failed += 1;
            result.log(format!("not copied, {} is not in {dest}", job.dst));
            continue;
        }
        if !job.adopt_from.is_empty() && !storage::is_remote(&job.adopt_from) {
            if let Some(parent) = Path::new(&job.dst).parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(()) = fs::rename(&job.adopt_from, &job.dst) {
                result.copied += 1;
                result.log(label.as_str());
                let size = fs::metadata(&job.dst)
                    .map(|m| m.len())
                    .unwrap_or(job.transfer_bytes);
                manifest.remember(
                    &job.rel_path,
                    job.transfer_bytes,
                    job.source_mtime,
                    size,
                    &job.content_key,
                );
                if let Some(cat) = &cat {
                    cat.upsert_dest_file(
                        dest_kind,
                        &dest,
                        &job.rel_path,
                        size,
                        storage::now_mtime(&job.dst),
                        &job.content_key,
                    );
                    if let Some(old_rel) = dest_relative(&job.adopt_from, &dest) {
                        cat.forget_dest_file(dest_kind, &dest, &old_rel);
                    }
                }
                done += job.transfer_bytes;
                progress(&label, done, total);
                continue;
            }
        }
        match storage::copy_file_progress(&job.src, &job.dst, &mut |n| {
            progress(&label, done.saturating_add(n), total);
        }) {
            Ok(copied) => {
                result.copied += 1;
                result.log(label.as_str());
                manifest.remember(
                    &job.rel_path,
                    job.transfer_bytes,
                    job.source_mtime,
                    copied,
                    &job.content_key,
                );
                if let Some(cat) = &cat {
                    cat.upsert_dest_file(
                        dest_kind,
                        &dest,
                        &job.rel_path,
                        copied,
                        storage::now_mtime(&job.dst),
                        &job.content_key,
                    );
                }
            }
            Err(e) => {
                result.failed += 1;
                result.log(format!("copy failed {}: {e}", job.rel_path));
            }
        }
        done += job.transfer_bytes;
        progress(&label, done, total);
    }
    let _ = manifest.save(&dest);
    result
}

pub fn write_playlist_files(config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    if let Some(why) = config.target_refusal() {
        return vec![why];
    }
    // a stock Walkman's playlists share one plan with AudioMuse's mixes
    if let Some(dev) = crate::playlists::stock_device(config) {
        return crate::playlists::stock_sync_step(&dev, plan);
    }
    let dest = config.dest_drive();
    for (name, tracks) in &plan.playlist {
        let drive = plan.playlist_drive.get(name).unwrap_or(&dest);
        // planned for another drive than the one just checked
        if drive != &dest && config.refusal_for(drive).is_some() {
            continue;
        }
        if config.is_ipod() {
            // `crate::playlists` writes the iPod's `/Playlists` (library,
            // AudioMuse and Navidrome together, before the copy); only an old
            // copy at the music folder root is cleared here.
            if ipod_layout(drive).is_some() {
                let old = storage::join(drive, &[name]);
                if storage::exists(&old) {
                    let _ = storage::remove(&old);
                }
                continue;
            }
        }
        let file_name = if config.is_stock() {
            walkman::stock_m3u_name(name)
        } else {
            name.clone()
        };
        let path = storage::join(drive, &[&file_name]);
        let mut body = String::from("#EXTM3U\n");
        for t in tracks {
            body.push_str(&t.replace('\\', "/"));
            body.push('\n');
        }
        let _ = storage::write_text(&path, &body);
        if config.is_stock() {
            let sibling = storage::join(drive, &[name]);
            if storage::fold_path(&sibling) != storage::fold_path(&path) {
                let _ = storage::remove(&sibling);
            }
        }
        if config.is_cinder() {
            let root = walkman::volume_root(drive);
            let cinder = storage::join(&root, &["cinder_playlists", name]);
            let prefix = if config.dest_is_internal() {
                "/MUSIC/"
            } else {
                "/WALKMAN_EXT/MUSIC/"
            };
            let mut cinder_body = String::from("#EXTM3U\n");
            for t in tracks {
                cinder_body.push_str(prefix);
                cinder_body.push_str(&t.replace('\\', "/"));
                cinder_body.push('\n');
            }
            let _ = storage::write_text(&cinder, &cinder_body);
        }
    }
    if config.is_ipod() {
        return trim_ipod_playlists(config);
    }
    // before the Navidrome files: one may now take a dropped library name
    let mut logs = forget_library_playlists(config, plan);
    logs.extend(write_remote_playlists(config, plan));
    logs
}

/// iPod, after the copy: the playlists this app wrote name only songs that
/// made it onto the iPod.
fn trim_ipod_playlists(config: &AppConfig) -> Vec<String> {
    let Some((root, _)) = writable_ipod(config) else {
        return Vec::new();
    };
    let (files, lines) = crate::playlists::trim_to_device(&root);
    if lines == 0 {
        return Vec::new();
    }
    vec![format!("Playlists: {lines} song(s) not on the iPod (over budget or not copied) left out of {files} playlist(s)")]
}

/// Cinder or Android: remove the library playlists this app wrote earlier
/// that this plan no longer writes (left out of the selection, or none of
/// their tracks on the player), then record the ones it does write. Files
/// this app did not write are never touched; nothing is removed when the
/// playlist folder could not be read.
fn forget_library_playlists(config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    if !plan.library_playlists_read {
        return Vec::new();
    }
    let dest = config.dest_drive();
    let root = walkman::volume_root(&dest);
    let record = storage::join(&root, &[LIBRARY_PLAYLISTS]);
    let before: Vec<String> = storage::read_text(&record)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut written: Vec<String> = plan.playlist.keys().cloned().collect();
    written.sort_by_key(|n| n.to_lowercase());
    let keep: HashSet<String> = written.iter().map(|f| f.to_lowercase()).collect();
    let mut logs = Vec::new();
    let mut removed = 0usize;
    for old in before.iter().filter(|f| !keep.contains(&f.to_lowercase())) {
        if storage::remove(&storage::join(&dest, &[old])).is_ok() {
            removed += 1;
        }
        if config.is_cinder() {
            let _ = storage::remove(&storage::join(&root, &["cinder_playlists", old]));
        }
    }
    if removed > 0 {
        logs.push(format!(
            "Library playlists: {removed} no longer chosen removed"
        ));
    }
    if written != before {
        let body = serde_json::to_string_pretty(&written).unwrap_or_default();
        if let Err(e) = storage::write_text(&record, &body) {
            logs.push(format!("could not save {LIBRARY_PLAYLISTS}: {e}"));
        }
    }
    logs
}

/// Cinder or Android: write the chosen Navidrome playlists beside the library
/// playlists, and remove the ones this app wrote that are no longer chosen.
fn write_remote_playlists(config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    let Some(remote) = &plan.remote_playlists else {
        return Vec::new();
    };
    let dest = config.dest_drive();
    let root = walkman::volume_root(&dest);
    let record = storage::join(&root, &[CHOSEN_PLAYLISTS]);
    let before: Vec<String> = storage::read_text(&record)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let prefix = if config.dest_is_internal() {
        "/MUSIC/"
    } else {
        "/WALKMAN_EXT/MUSIC/"
    };
    let mut logs = Vec::new();
    let mut written: Vec<String> = Vec::new();
    for r in remote {
        let mut body = String::from("#EXTM3U\n");
        let mut cinder = String::from("#EXTM3U\n");
        for t in &r.tracks {
            let t = t.replace('\\', "/");
            body.push_str(&t);
            body.push('\n');
            cinder.push_str(prefix);
            cinder.push_str(&t);
            cinder.push('\n');
        }
        let path = storage::join(&dest, &[&r.file_name]);
        if storage::read_text(&path).ok().as_deref() != Some(body.as_str()) {
            if let Err(e) = storage::write_text(&path, &body) {
                logs.push(format!("Navidrome playlist {}: {e}", r.file_name));
                continue;
            }
        }
        if config.is_cinder() {
            let _ = storage::write_text(
                &storage::join(&root, &["cinder_playlists", &r.file_name]),
                &cinder,
            );
        }
        written.push(r.file_name.clone());
    }
    // a name a library playlist now has is the library's file: leave it
    let keep: HashSet<String> = written
        .iter()
        .chain(plan.playlist.keys())
        .map(|f| f.to_lowercase())
        .collect();
    let mut removed = 0usize;
    for old in before.iter().filter(|f| !keep.contains(&f.to_lowercase())) {
        if storage::remove(&storage::join(&dest, &[old])).is_ok() {
            removed += 1;
        }
        if config.is_cinder() {
            let _ = storage::remove(&storage::join(&root, &["cinder_playlists", old]));
        }
    }
    if !written.is_empty() || removed > 0 {
        logs.push(format!(
            "Navidrome playlists: {} on the player, {removed} no longer chosen removed",
            written.len()
        ));
    }
    if written != before {
        let body = serde_json::to_string_pretty(&written).unwrap_or_default();
        if let Err(e) = storage::write_text(&record, &body) {
            logs.push(format!("could not save {CHOSEN_PLAYLISTS}: {e}"));
        }
    }
    logs
}

pub fn cleanup_stale(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    let _span = crate::trace::span("sync.cleanup_stale");
    if config.is_zune() {
        return cleanup_zune(config, &report.stale_files, dry_run, progress);
    }
    let result = cleanup_stale_files(config, &report.stale_files, dry_run, true, progress);
    if !dry_run {
        refresh_dest_usage(config);
    }
    result
}

/// Zune: the tracks no longer planned, removed over MTP (`zune::upload`).
fn cleanup_zune(
    config: &AppConfig,
    stale: &[String],
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    if dry_run || stale.is_empty() {
        let mut r = SyncResult::default();
        r.log(format!("Zune: {} track(s) would be removed", stale.len()));
        for rel in stale {
            r.log(format!("- {rel}"));
        }
        return r;
    }
    let work = crate::zune::upload::Work {
        removals: stale.to_vec(),
        ..Default::default()
    };
    let result = match Catalog::open(None) {
        Ok(mut cat) => crate::zune::upload::run(
            &config.dest_drive(),
            &config.settings.zune_key_file,
            &config.settings.zune_ffmpeg,
            config.zune_lossless(),
            &mut cat,
            &work,
            progress,
        ),
        Err(e) => {
            let mut r = SyncResult::default();
            r.log(format!(
                "Zune: nothing changed — the catalog would not open: {e}"
            ));
            r
        }
    };
    refresh_dest_usage(config);
    result
}

fn cleanup_stale_files(
    config: &AppConfig,
    stale: &[String],
    dry_run: bool,
    log_missing: bool,
    progress: ProgressFn,
) -> SyncResult {
    let mut result = SyncResult::default();
    if let (Some(why), false) = (config.target_refusal(), dry_run) {
        result.failed = 1;
        result.log(why);
        return result;
    }
    let dest = config.dest_drive();
    let dest_kind = if config.dest_is_internal() {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let cat = Catalog::open(None).ok();
    let mut manifest = Manifest::load(&dest);
    let total = stale.len() as u64;
    if total == 0 {
        progress("nothing to remove", 1, 1);
        return result;
    }
    progress("removing stale files", 0, total);
    for (index, rel) in stale.iter().enumerate() {
        let line = format!("- {rel}");
        let done = index as u64;
        progress(&line, done, total);
        let path = storage::join(&dest, &[rel]);
        if !dry_run && !log_missing && !storage::exists(&path) {
            manifest.forget(rel);
            if let Some(cat) = &cat {
                cat.forget_dest_file(dest_kind, &dest, rel);
            }
            progress(&line, done + 1, total);
            continue;
        }
        result.log(line.clone());
        if !dry_run && storage::remove(&path).is_ok() {
            manifest.forget(rel);
            if let Some(cat) = &cat {
                cat.forget_dest_file(dest_kind, &dest, rel);
            }
        }
        progress(&line, done + 1, total);
    }
    if !dry_run {
        let _ = manifest.save(&dest);
    }
    result
}

pub fn sync_library(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    sync_library_with(config, report, dry_run, &mut |_| {}, progress)
}

/// Why the iTunesDB of the iPod could not be written after a sync. Its
/// software lists nothing copied without that.
fn ipod_refusal(config: &AppConfig) -> Option<String> {
    let dest = config.dest_drive();
    if !config.is_ipod() || dest.is_empty() || storage::is_remote(&dest) {
        return None;
    }
    let root = walkman::volume_root(&dest);
    let root = Path::new(&root);
    let profile = config.settings.active_profile();
    let setting = profile.map_or("", |p| p.ipod_firmware.trim());
    if !crate::ipod::Firmware::resolve(setting, root).needs_itunesdb() {
        return None;
    }
    let guid = profile
        .map(|p| p.ipod_guid.trim().to_string())
        .filter(|g| !g.is_empty());
    crate::ipod::refusal(root, guid)
}

/// `sync_library`, running `before_ipod_db` (the likes sync) after the copy and
/// just before an iPod's iTunesDB is written, so one write carries both.
pub fn sync_library_with(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    before_ipod_db: &mut dyn FnMut(&mut SyncResult),
    progress: ProgressFn,
) -> SyncResult {
    let _span = crate::trace::span("sync.sync_library");
    let Some(plan) = &report.plan else {
        let mut r = SyncResult::default();
        r.log(if report.blocked.is_empty() {
            "No plan."
        } else {
            &report.blocked
        });
        r.log("Nothing was changed.");
        return r;
    };
    let refused = config.target_refusal().or_else(|| ipod_refusal(config));
    if let (Some(why), false) = (&refused, dry_run) {
        let mut r = SyncResult {
            failed: 1,
            ..SyncResult::default()
        };
        r.log(why);
        r.log("Nothing was changed.");
        return r;
    }
    let jobs = build_copy_jobs(config, plan, &report.device_scans);
    let modify = jobs.iter().filter(|j| j.op != CopyOp::Add).count();
    let add = jobs.len().saturating_sub(modify);
    if dry_run {
        let mut r = SyncResult::default();
        if let Some(why) = &refused {
            r.log(format!("A sync would stop here: {why}"));
        }
        r.log(format!("Writes to {}", config.target_line()));
        for line in target::synced_copy_warnings(&config.source_dir()) {
            r.log(line);
        }
        for line in &report.twin_warnings {
            r.log(line);
        }
        if !report.kept_twins.is_empty() {
            r.log(format!(
                "  {} file(s) on the player may be from them and are not indexed: left as they are",
                report.kept_twins.len()
            ));
        }
        r.log(format!(
            "{} file(s) would remove, {} would modify, {} would add",
            report.stale_files.len(),
            modify,
            add
        ));
        if config.is_zune() {
            let cat = Catalog::open(None).ok();
            let total = jobs.len() as u64;
            let mut convert = 0;
            for (i, j) in jobs.iter().enumerate() {
                if i % 64 == 0 {
                    progress("Zune: checking formats", i as u64, total);
                }
                let path = Path::new(&j.src);
                let needs = match &cat {
                    Some(cat) => crate::zune::upload::needs_converting(cat, path, &j.content_key),
                    None => {
                        crate::zune::upload::zune_format(&crate::ipod::tags::ext_of(&j.src), "aac")
                            .is_none()
                    }
                };
                convert += usize::from(needs);
            }
            if convert > 0 {
                use crate::zune::convert;
                let setting = &config.settings.zune_ffmpeg;
                let lossless = config.zune_lossless();
                let to = convert::Preset::for_ext("", lossless).label();
                r.log(match convert::find(setting) {
                    Ok(ff) => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first, with {}; converted files are kept for next time",
                        convert::tool(&ff, lossless)
                    ),
                    Err(why) if setting.trim().is_empty() && convert::can_fetch() => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first; {why}, so the sync downloads one"
                    ),
                    Err(why) => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) need converting, and will be skipped: {why}"
                    ),
                });
            }
        }
        // the last ones, as in the log of the sync itself
        let more = report.stale_files.len().saturating_sub(PREVIEW_CAP);
        if more > 0 {
            r.log(format!("... {more} more removals"));
        }
        for rel in &report.stale_files[more..] {
            r.log(format!("- {rel}"));
        }
        let more = jobs.len().saturating_sub(PREVIEW_CAP);
        if more > 0 {
            r.log(format!("... {more} more copies"));
        }
        for j in &jobs[more..] {
            r.log(j.progress_label());
        }
        return r;
    }
    if config.is_zune() {
        // worked out first, as the music was planned around it
        let podcasts = crate::podcast::sync::Room::of(config, 0);
        let removed = crate::podcast::sync::remove(config, podcasts);
        let mut result = sync_zune(config, report, &jobs, progress);
        for line in removed {
            result.log(line);
        }
        for line in crate::podcast::sync::copy(config, podcasts, progress) {
            result.log(line);
        }
        progress("Zune: writing playlists", 0, 0);
        if let Ok(mut cat) = Catalog::open(None) {
            let (playlists, all) = plan.zune_playlists();
            crate::zune::playlists::sync(
                &config.dest_drive(),
                &config.settings.zune_key_file,
                &playlists,
                all,
                &mut cat,
                &mut result,
            );
        }
        // likes after the uploads, so hearts can go on the tracks just sent
        progress("Zune: syncing likes", 0, 0);
        before_ipod_db(&mut result);
        if let Ok(mut cat) = Catalog::open(None) {
            let finder = config.settings.sync_steps.artist_pictures.then(|| {
                let key = config.credentials.secret("fanart_key").unwrap_or_else(|e| {
                    result.log(format!("fanart.tv key: {e}; looking without it"));
                    String::new()
                });
                crate::zune::artist_find::Finder::new(&key)
            });
            let sent = crate::zune::artists::sync(
                &config.dest_drive(),
                &config.settings.zune_key_file,
                Path::new(&config.source_dir()),
                finder.as_ref(),
                &mut cat,
                progress,
            );
            match sent {
                Ok(report) => {
                    let lines = [report.download_summary(), report.summary()];
                    for line in lines.into_iter().flatten() {
                        result.log(line);
                    }
                }
                Err(e) => result.log(format!("Zune: artist pictures not sent: {e}")),
            }
        }
        return result;
    }
    let dest = config.dest_drive();
    let mut jobs = jobs;
    let mut pre = SyncResult::default();
    let mut stale = Cow::Borrowed(&report.stale_files);
    if config.is_ipod() {
        let moved = migrate_ipod_layout(config, &dest, &mut pre);
        if !moved.is_empty() {
            let scan = report.device_scans.get(&dest);
            stale = Cow::Owned(follow_moved_songs(&moved, &dest, scan, &mut jobs, &stale));
        }
    }
    let held = dest_adopt_held(&jobs, &dest);
    let (ready, deferred): (Vec<String>, Vec<String>) = {
        let (ready, deferred) = partition_stale(&stale, &held);
        (
            ready.into_iter().cloned().collect(),
            deferred.into_iter().cloned().collect(),
        )
    };
    // before anything comes off: what does would count as free and as held
    let music = report.device_scans.get(&dest).map_or(0, |s| s.total_size());
    let podcasts = crate::podcast::sync::Room::of(config, music);
    let mut result = if ready.is_empty() {
        SyncResult::default()
    } else {
        cleanup_stale_files(config, &ready, false, true, progress)
    };
    let mut early = std::mem::take(&mut pre.logs);
    early.append(&mut result.logs);
    result.logs = early;
    for line in crate::podcast::sync::remove(config, podcasts) {
        result.log(line);
    }
    let copies = execute_copies_ordered(config, &jobs, progress);
    result.copied += copies.copied;
    result.skipped += copies.skipped;
    result.failed += copies.failed;
    let copies_failed = copies.failed > 0;
    result.append_log(copies);
    if copies_failed {
        // a song in one of two twins is not there while the other is shown
        for line in &report.twin_warnings {
            result.log(line);
        }
    }
    if !deferred.is_empty() {
        let leftovers = cleanup_stale_files(config, &deferred, false, false, progress);
        result.append_log(leftovers);
    }
    for line in crate::podcast::sync::copy(config, podcasts, progress) {
        result.log(line);
    }
    for line in write_playlist_files(config, plan) {
        result.log(line);
    }
    if config.is_ipod() {
        progress("iPod: syncing likes", 0, 0);
        before_ipod_db(&mut result);
        write_ipod_database(config, &mut result, &stale, progress);
        write_rockwheel_covers(config, &jobs, &mut result, progress);
        clean_ipod_apple_double(config, &mut result);
    }
    refresh_dest_usage(config);
    result
}

/// Zune: the copy plan carried out over MTP (`zune::upload`).
fn sync_zune(
    config: &AppConfig,
    report: &ScanReport,
    jobs: &[CopyJob],
    progress: ProgressFn,
) -> SyncResult {
    let dest = config.dest_drive();
    let work = zune_work(&dest, report, jobs);
    let mut cat = match Catalog::open(None) {
        Ok(c) => c,
        Err(e) => {
            let mut r = SyncResult::default();
            r.log(format!(
                "Zune: nothing changed — the catalog would not open: {e}"
            ));
            return r;
        }
    };
    let result = crate::zune::upload::run(
        &dest,
        &config.settings.zune_key_file,
        &config.settings.zune_ffmpeg,
        config.zune_lossless(),
        &mut cat,
        &work,
        progress,
    );
    refresh_dest_usage(config);
    result
}

/// The copy plan as what to send, move and remove on the Zune at `dest`. A
/// library file renamed since it went on the Zune is a move, which changes
/// only the catalog.
fn zune_work(dest: &str, report: &ScanReport, jobs: &[CopyJob]) -> crate::zune::upload::Work {
    use crate::zune::upload::{Upload, Work};
    let upload = |j: &CopyJob| Upload {
        src: j.src.clone(),
        rel: j.library_rel().to_string(),
        content_key: j.content_key.clone(),
        size: j.transfer_bytes,
        label: j.progress_label(),
    };
    let mut work = Work::default();
    let mut held = HashSet::new();
    for j in jobs {
        if j.op == CopyOp::Adopt {
            if let Some(old) = dest_relative(&j.adopt_from, dest) {
                held.insert(storage::fold_rel(&old));
                work.moves.push((old, upload(j)));
                continue;
            }
        }
        work.uploads.push(upload(j));
    }
    work.removals = report
        .stale_files
        .iter()
        .filter(|r| !held.contains(&storage::fold_rel(r)))
        .cloned()
        .collect();
    work
}

/// RockWheel: prepare the covers of the songs just copied, so the iPod's
/// Updating Library takes them instead of decoding each picture itself
/// (`ipod::covers_inbox`). The pictures are read from the library's files,
/// which the copies match byte for byte.
fn write_rockwheel_covers(
    config: &AppConfig,
    jobs: &[CopyJob],
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let Some((root, _)) = writable_ipod(config) else {
        return;
    };
    if crate::ipod::covers_inbox::inbox_side(&root).is_none() {
        return;
    }
    let songs: Vec<PathBuf> = jobs
        .iter()
        .filter(|j| {
            fs::metadata(&j.dst)
                .map(|m| m.len() == j.transfer_bytes)
                .unwrap_or(false)
        })
        .map(|j| PathBuf::from(&j.src))
        .collect();
    if songs.is_empty() {
        return;
    }
    progress("iPod: preparing covers", 0, songs.len() as u64);
    let total = songs.len();
    let started = std::time::Instant::now();
    // decoded in parallel: the step's bar shows only its start and end
    match crate::ipod::covers_inbox::write_for_songs(&root, &songs, &|_, _| {}) {
        Ok(Some(w)) => result.log(format!(
            "iPod (RockWheel): covers of {} of {} song(s) prepared, {} picture(s) and {:.1} MB in .rockbox/{} in {:.1} s; the iPod takes them at Updating Library",
            w.songs,
            total,
            w.pictures,
            w.bytes as f64 / 1_048_576.0,
            crate::ipod::covers_inbox::INBOX_NAME,
            started.elapsed().as_secs_f64(),
        )),
        Ok(None) => {}
        Err(e) => result.log(format!("iPod (RockWheel): covers not prepared: {e}")),
    }
    progress("iPod: preparing covers", total as u64, total as u64);
}

/// The iPod has no `iPod_Control/iTunes/iTunesDB` to rebuild: what that
/// means for this firmware and how to fix it, or None when the file is there.
/// This app cannot make an iTunesDB from nothing (it keeps Apple's own chunks
/// and signature from the existing one).
pub fn missing_itunesdb(
    root: &Path,
    folder: &str,
    firmware: crate::ipod::Firmware,
) -> Option<Vec<String>> {
    use crate::ipod::Firmware;
    let db = root.join(crate::ipod::device::ITUNES_DIR).join("iTunesDB");
    if db.is_file() {
        return None;
    }
    let tracks = crate::ipod::scan(root, &[folder.to_string()]).len();
    let mut lines = vec![format!(
        "iTunesDB: none on the iPod ({}), so {} lists none of the {tracks} track(s) in /{folder}.",
        db.display(),
        match firmware {
            Firmware::Rockbox => "the Apple side of the dual boot",
            other => other.label(),
        }
    )];
    if firmware == Firmware::Rockbox {
        lines.push("  Rockbox still plays them from its own database. For the Apple side, set the iPod up once in Finder/iTunes, then sync again.".into());
        return Some(lines);
    }
    lines.push("  To fix: connect the iPod to Finder (or iTunes), let it set the iPod up or restore it, eject, then sync again. That writes the empty iTunesDB this app fills in.".into());
    let info = crate::ipod::device::rockbox_info(root);
    if let Some(info) = info {
        lines.push(format!(
            "  This iPod has a Rockbox build ({}{}). If it boots that and not Apple's firmware, set ipod_firmware to \"{}\" in sync.json.",
            if info.distribution.is_empty() { "Rockbox" } else { &info.distribution },
            if info.version.is_empty() { String::new() } else { format!(" {}", info.version) },
            if info.is_rockwheel() { "rockwheel" } else { "rockbox" },
        ));
    }
    Some(lines)
}

/// iPod: rebuild and sign the Apple iTunesDB so the copied music shows in the
/// Apple firmware's menus. Skipped on RockWheel, which reads the tags of the
/// music in `/Music`; a missing iTunesDB is explained (`missing_itunesdb`).
pub fn write_ipod_database(
    config: &AppConfig,
    result: &mut SyncResult,
    removed: &[String],
    progress: ProgressFn,
) {
    let dest = config.dest_drive();
    if dest.is_empty() || storage::is_remote(&dest) {
        return;
    }
    if let Some(why) = config.target_refusal() {
        result.failed += 1;
        result.log(why);
        return;
    }
    let root = walkman::volume_root(&dest);
    let root_path = std::path::Path::new(&root);
    if !crate::ipod::device::is_ipod_root(root_path) {
        result.log(format!(
            "{root}: no iPod_Control folder, iTunesDB not written"
        ));
        return;
    }
    let Some((_, folder)) = ipod_layout(&dest) else {
        return;
    };
    let profile = config.settings.active_profile();
    let firmware_setting = profile.map(|p| p.ipod_firmware.trim()).unwrap_or("");
    let firmware = crate::ipod::Firmware::resolve(firmware_setting, root_path);
    let detected = crate::ipod::Firmware::parse_setting(firmware_setting).is_none();
    result.log(format!(
        "iPod firmware: {}{}",
        firmware.label(),
        if detected {
            " (detected; set ipod_firmware in sync.json to override)"
        } else {
            " (ipod_firmware in sync.json)"
        }
    ));
    if !firmware.writes_itunesdb() {
        result.log(format!(
            "iTunesDB: not needed, {} reads the tags of the music in /{folder}",
            firmware.label()
        ));
        return;
    }
    if let Some(problem) = missing_itunesdb(root_path, &folder, firmware) {
        if firmware.needs_itunesdb() {
            result.failed += 1;
        }
        for line in problem {
            result.log(line);
        }
        return;
    }
    migrate_ipod_layout(config, &dest, result);
    // covers come from the library's album folders: on the iPod an Fnn
    // folder mixes albums
    let mut cover_dirs = HashMap::new();
    let src = config.source_dir();
    if let Ok(cat) = Catalog::open(None) {
        for row in cat.files_for(catalog::KIND_SOURCE, Some(&src)) {
            let rel = row.rel.replace('\\', "/");
            let dir = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let key = format!("{folder}/{}", crate::ipod::short_path(&rel)).to_lowercase();
            cover_dirs.insert(key, Path::new(&src).join(dir));
        }
    }
    // without them, episodes would be written as songs
    let episodes = match crate::podcast::sync::episodes_on(config) {
        Ok(episodes) => episodes,
        Err(e) => {
            result.failed += 1;
            result.log(format!("iTunesDB not written: podcasts: {e}"));
            return;
        }
    };
    let remote_plays = profile.map(|p| p.ipod_listenbrainz_plays).unwrap_or(true);
    let opts = crate::ipod::Options {
        folders: vec![folder.clone()],
        firmware,
        guid: profile
            .map(|p| p.ipod_guid.trim().to_string())
            .filter(|g| !g.is_empty()),
        artwork: profile.map(|p| p.ipod_artwork).unwrap_or(true),
        cover_dirs,
        episodes,
        all_podcasts_by_show: profile.is_some_and(|p| p.ipod_podcasts_by_show),
        remote_plays,
        plays_source: if remote_plays {
            listenbrainz_plays_source(config)
        } else {
            None
        },
        otg_likes: profile.map(|p| p.ipod_on_the_go_likes).unwrap_or(false),
        album_artists: profile.map(|p| p.ipod_album_artists).unwrap_or(true),
        // files this sync removed on purpose, root-relative like the cache
        expected_removed: removed
            .iter()
            .map(|rel| format!("{folder}/{}", rel.replace('\\', "/")).to_lowercase())
            .collect(),
        ..Default::default()
    };
    let outcome = crate::ipod::sync_db(root_path, &opts, progress);
    if !outcome.ok {
        result.failed += 1;
    }
    for line in outcome.logs {
        result.log(line);
    }
}

/// iPod: copy the library tracks that playlists on the iPod reference but the
/// iPod lacks (after AudioMuse or likes wrote a playlist), then rebuild the
/// iTunesDB. Nothing is removed.
pub fn sync_playlist_tracks(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    if !config.is_ipod() || !config.dest_is_connected() {
        return result;
    }
    if let Some(why) = config.target_refusal() {
        result.failed += 1;
        result.log(why);
        return result;
    }
    migrate_ipod_layout(config, &config.dest_drive(), &mut result);
    let report = build_scan_report(config, ScanOpts::BEFORE_SYNC, progress);
    let Some(plan) = &report.plan else {
        result.failed += 1;
        result.log("Playlists: no plan, tracks not copied");
        return result;
    };
    let jobs: Vec<CopyJob> = build_copy_jobs(config, plan, &report.device_scans)
        .into_iter()
        .filter(|j| plan.playlist_refs.contains(&storage::fold_rel(&j.rel_path)))
        .collect();
    if jobs.is_empty() {
        result.log("Playlists: every track is already on the iPod");
    } else {
        let copies = execute_copies_ordered(config, &jobs, progress);
        let copied = copies.copied;
        result.copied += copied;
        result.failed += copies.failed;
        result.append_log(copies);
        result.log(format!("Playlists: copied {copied} track(s) to the iPod"));
    }
    for line in trim_ipod_playlists(config) {
        result.log(line);
    }
    write_ipod_database(config, &mut result, &[], progress);
    refresh_dest_usage(config);
    result
}

/// Listens read back per pull: the first pull only looks at the last few
/// thousand; later ones stop at the newest listen the previous pull saw.
const FIRST_PULL_PAGES: usize = 3;
const LATER_PULL_PAGES: usize = 10;

/// ListenBrainz play counts for the iPod database, when a token is saved.
fn listenbrainz_plays_source(config: &AppConfig) -> Option<crate::ipod::remote::PlaysSource> {
    use crate::ipod::remote::{PlaysSource, RemotePlay, RemotePlays};
    let mut lb = crate::listenbrainz::ListenBrainz::new(&config.credentials)?;
    let convert = |p: crate::listenbrainz::RecordingPlays| RemotePlay {
        artist: p.artist,
        title: p.track,
        album: p.release,
        plays: p.plays,
        last_played: p.last_played,
    };
    Some(PlaysSource::new(move |since| {
        let counts = lb.recording_counts().map_err(|e| e.to_string())?;
        let pages = if since == 0 {
            FIRST_PULL_PAGES
        } else {
            LATER_PULL_PAGES
        };
        let recent = lb.listens_since(since, pages).map_err(|e| e.to_string())?;
        Ok(RemotePlays {
            counts: counts.into_iter().map(convert).collect(),
            recent: recent.into_iter().map(convert).collect(),
        })
    }))
}

/// Menu "rebuild iTunesDB": rewrite the iPod's database from the music already
/// on it, without copying anything from the library.
pub fn rebuild_ipod_database(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    if !config.is_ipod() {
        result.failed += 1;
        result.log("the active player is not an iPod");
        return result;
    }
    if !config.dest_is_connected() {
        result.failed += 1;
        result.log("iPod not connected");
        return result;
    }
    if !crate::ipod::device::is_ipod_root(std::path::Path::new(&walkman::volume_root(
        &config.dest_drive(),
    ))) {
        result.failed += 1;
    }
    write_ipod_database(config, &mut result, &[], progress);
    result
}

fn refresh_dest_usage(config: &AppConfig) {
    let dest = config.dest_drive();
    if dest.is_empty() {
        return;
    }
    let _ = storage::refresh_disk_usage(&dest);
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
            let pending = crate::likes::count_uploadable_scrobbles(&text);
            files.push(ScrobbleFile { path, pending });
        }
        return files;
    }
    for root in [config.internal_drive(), config.sd_drive()] {
        if root.is_empty() {
            continue;
        }
        let vol = walkman::volume_root(&root);
        for name in [".scrobbler.log", "scrobble.logs"] {
            let path = storage::join(&vol, &[name]);
            if storage::exists(&path) {
                let pending = storage::read_text(&path)
                    .map(|t| crate::likes::count_uploadable_scrobbles(&t))
                    .unwrap_or(0);
                files.push(ScrobbleFile { path, pending });
            }
        }
    }
    files
}

pub fn file_row_to_entry(row: FileRow) -> FileEntry {
    FileEntry {
        rel_path: row.rel,
        size: row.size,
        mtime: row.mtime,
        content_key: row.content_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sep(parts: &[&str]) -> String {
        parts.join(std::path::MAIN_SEPARATOR_STR)
    }

    #[test]
    fn preview_kept_counts_files_left_as_they_are() {
        let entry = |rel: &str| FileEntry {
            rel_path: rel.into(),
            size: 10,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan::default();
        for (artist, files) in [
            ("Kept", vec!["Kept/A/1.mp3", "Kept/A/2.mp3"]),
            (
                "Grew",
                vec![
                    "Grew/A/1.mp3",
                    "Grew/A/2.mp3",
                    "Grew/B/1.mp3",
                    "Grew/B/2.mp3",
                ],
            ),
        ] {
            plan.assignments.insert(artist.into(), "/w".into());
            plan.source_files
                .insert(artist.into(), files.iter().map(|f| entry(f)).collect());
        }
        let mut scan = DeviceScan::default();
        let on_player = [
            ("Kept/A/1.mp3", 7),
            ("Kept/A/2.mp3", 7),
            ("Grew/A/1.mp3", 5),
            ("Grew/A/2.mp3", 5),
            ("Grew/A/old.mp3", 5),
            ("Gone/C/1.mp3", 9),
        ];
        for (rel, size) in on_player {
            let rel = sep(&rel.split('/').collect::<Vec<_>>());
            scan.files.insert(storage::fold_rel(&rel), (size, 0.0));
            scan.artist_files
                .entry(
                    rel.split(std::path::MAIN_SEPARATOR)
                        .next()
                        .unwrap()
                        .to_string(),
                )
                .or_default()
                .push(rel);
        }
        let job = |rel: &str, op| CopyJob {
            rel_path: sep(&rel.split('/').collect::<Vec<_>>()),
            transfer_bytes: 10,
            op,
            ..CopyJob::default()
        };
        let jobs = [
            job("Grew/A/2.mp3", CopyOp::Replace),
            job("Grew/B/1.mp3", CopyOp::Add),
            job("Grew/B/2.mp3", CopyOp::Add),
        ];
        let stale = vec![sep(&["Grew", "A", "old.mp3"]), sep(&["Gone", "C", "1.mp3"])];

        let diff = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            "/w",
            &jobs,
            &stale,
            &HashMap::new(),
        );
        // Kept/A/1, Kept/A/2 and Grew/A/1 stay; Grew/A/2 is replaced, old.mp3 is stale, Gone is removed
        assert_eq!((diff.unchanged, diff.unchanged_bytes), (3, 19), "{diff:?}");
        assert_eq!(diff.modified.len(), 1, "{diff:?}");
        assert_eq!(diff.removed.len(), 1, "{diff:?}");
    }

    /// A player's music folder: `files` are (path, size).
    fn scan_of(files: &[(&str, u64)]) -> DeviceScan {
        let mut scan = DeviceScan::default();
        for (rel, size) in files {
            let rel = sep(&rel.split('/').collect::<Vec<_>>());
            scan.files.insert(storage::fold_rel(&rel), (*size, 0.0));
            scan.artist_files
                .entry(album_folder(&rel))
                .or_default()
                .push(rel);
        }
        scan
    }

    #[test]
    fn preview_counts_as_removed_only_what_a_sync_removes() {
        // a playlist on the player still names Kept/A/1: the sweep leaves it
        let scan = scan_of(&[
            ("Kept/A/1.mp3", 7),
            ("Kept/A/2.mp3", 7),
            ("Gone/B/1.mp3", 9),
        ]);
        let stale = [sep(&["Kept", "A", "2.mp3"]), sep(&["Gone", "B", "1.mp3"])];
        let plan = LibraryPlan::default();
        let diff = |stale: &[String]| {
            classify_plan_diff(Some(&plan), Some(&scan), "/w", &[], stale, &HashMap::new())
        };
        let some = diff(&stale);
        assert_eq!(
            (some.remove_files(), some.remove_bytes()),
            (2, 16),
            "{some:?}"
        );
        assert_eq!((some.unchanged, some.unchanged_bytes), (1, 7), "{some:?}");
        let names = |rows: &[AlbumChange]| rows.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            (names(&some.modified), names(&some.removed)),
            (vec!["Kept".into()], vec!["Gone".into()])
        );
        // keep_existing: nothing is removed
        let none = diff(&[]);
        assert_eq!(none.remove_files(), 0, "{none:?}");
        assert!(none.removed.is_empty(), "{none:?}");
    }

    #[test]
    fn a_plan_follows_the_songs_an_ipod_sync_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().to_string_lossy().into_owned();
        // every file is 4 bytes; the plan knew what is in these
        let mut scan = DeviceScan::default();
        for (rel, key) in [
            ("A/same.mp3", "same"),
            ("A/new.mp3", "old"),
            ("B/older.mp3", "renamed"),
        ] {
            scan.files.insert(rel.to_lowercase(), (4, 0.0));
            scan.content_keys.insert(rel.to_lowercase(), key.into());
        }
        let moved = [
            (Some("A/same.mp3"), "F01/SAME.mp3"),
            (Some("A/new.mp3"), "F02/NEW.mp3"),
            (Some("B/older.mp3"), "F03/OLDER.mp3"),
            (Some("C/unknown.mp3"), "F04/UNKNOW.mp3"),
            (Some("D/gone.mp3"), "F05/GONE.mp3"),
            // from another folder (RockWheel)
            (None, "F06/OTHER.mp3"),
        ]
        .map(|(old, new)| MovedSong {
            old: old.map(str::to_string),
            new: new.to_string(),
        });
        for m in &moved {
            let path = tmp.path().join(&m.new);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "song").unwrap();
        }
        let job = |rel: &str, key: &str, from: &str| CopyJob {
            dst: storage::join(&dest, &[rel]),
            rel_path: rel.into(),
            transfer_bytes: 4,
            content_key: key.into(),
            adopt_from: match from {
                "" => String::new(),
                from => storage::join(&dest, &[from]),
            },
            op: match from {
                "" => CopyOp::Add,
                _ => CopyOp::Adopt,
            },
            ..CopyJob::default()
        };
        let mut jobs = vec![
            job("F01/SAME.mp3", "same", "A/same.mp3"),
            job("F10/TWIN.mp3", "same", "A/same.mp3"),
            job("F02/NEW.mp3", "new", ""),
            job("F11/RENAME.mp3", "renamed", "B/older.mp3"),
            job("F04/UNKNOW.mp3", "k", ""),
            job("F06/OTHER.mp3", "k", ""),
            job("F12/ADDED.mp3", "k", ""),
        ];
        let stale = [
            "A/same.mp3",
            "A/new.mp3",
            "B/older.mp3",
            "C/unknown.mp3",
            "D/gone.mp3",
            "F20/DROP.mp3",
        ]
        .map(str::to_string);

        let stale = follow_moved_songs(&moved, &dest, Some(&scan), &mut jobs, &stale);
        let left: Vec<(&str, CopyOp, &str)> = jobs
            .iter()
            .map(|j| (j.rel_path.as_str(), j.op, j.adopt_from.as_str()))
            .collect();
        let older = storage::join(&dest, &["F03/OLDER.mp3"]);
        assert_eq!(
            left,
            [
                // the same file as the first, which keeps it
                ("F10/TWIN.mp3", CopyOp::Add, ""),
                // another recording of the same size
                ("F02/NEW.mp3", CopyOp::Add, ""),
                ("F11/RENAME.mp3", CopyOp::Adopt, older.as_str()),
                ("F12/ADDED.mp3", CopyOp::Add, ""),
            ]
        );
        // where the plan wants a song, nothing is removed
        assert_eq!(stale, ["F03/OLDER.mp3", "F05/GONE.mp3", "F20/DROP.mp3"]);
        let held = dest_adopt_held(&jobs, &dest);
        let (ready, deferred) = partition_stale(&stale, &held);
        assert_eq!(ready, ["F05/GONE.mp3", "F20/DROP.mp3"]);
        assert_eq!(deferred, ["F03/OLDER.mp3"], "moved first");
    }

    #[test]
    fn ipod_preview_groups_short_named_files_by_library_album() {
        use crate::ipod::short_path;
        let entry = |rel: &str| FileEntry {
            rel_path: rel.into(),
            size: 10,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("Kept".into(), "/ipod".into());
        plan.source_files.insert(
            "Kept".into(),
            vec![entry("Kept/A/1.flac"), entry("Kept/A/2.flac")],
        );
        plan.desired_files
            .extend(["Kept/A/1.flac".to_string(), "Kept/A/2.flac".to_string()]);

        let (kept1, kept2) = (short_path("Kept/A/1.flac"), short_path("Kept/A/2.flac"));
        let dropped = short_path("Dropped/B/1.flac");
        let orphan = short_path("Renamed/C/1.flac");
        let finders = "F03/FINDER.m4a".to_string();
        let mut scan = DeviceScan::default();
        for rel in [&kept1, &kept2, &dropped, &orphan, &finders] {
            scan.files.insert(storage::fold_rel(rel), (10, 0.0));
            scan.artist_files
                .entry(rel[..3].to_string())
                .or_default()
                .push(rel.clone());
        }
        let names: HashMap<String, String> = [
            (&kept1, "Kept/A/1.flac"),
            (&kept2, "Kept/A/2.flac"),
            (&dropped, "Dropped/B/1.flac"),
            (&orphan, "Old Artist/C/Song"),
        ]
        .into_iter()
        .map(|(k, v)| (storage::fold_rel(k), v.to_string()))
        .collect();
        let stale = vec![dropped.clone(), orphan.clone()];

        let diff = classify_plan_diff(Some(&plan), Some(&scan), "/ipod", &[], &stale, &names);
        assert!(
            diff.added.is_empty() && diff.modified.is_empty(),
            "{diff:?}"
        );
        assert_eq!(
            (diff.unchanged, diff.unchanged_bytes),
            (2, 20),
            "the chosen album's two files already on the iPod stay"
        );
        let removed: Vec<(&str, u32)> = diff
            .removed
            .iter()
            .map(|a| (a.name.as_str(), a.remove_files()))
            .collect();
        assert_eq!(
            removed,
            [("Dropped", 1), ("Old Artist", 1)],
            "no Fnn rows, and Finder's file stays"
        );

        // without the names every Fnn folder would look removed
        let blind = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            "/ipod",
            &[],
            &stale,
            &HashMap::new(),
        );
        assert!(blind.removed.iter().any(|a| a.name.starts_with('F')));
    }

    #[test]
    fn ipod_moved_library_files_pair_with_their_old_copies() {
        use crate::ipod::{short_path, tags::TagInfo};
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("ipod");
        let dest_s = dest.to_string_lossy().into_owned();
        let config = test_config(&dest_s, crate::walkman::KIND_IPOD);
        let entry = |rel: &str, size: u64| FileEntry {
            rel_path: rel.into(),
            size,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("New".into(), dest_s.clone());
        plan.source_files.insert(
            "New".into(),
            vec![
                entry("New/A/solo.flac", 111), // the only 111-byte flac
                entry("New/A/one.flac", 222),  // two of 222 bytes: tags decide
                entry("New/A/two.flac", 222),
                entry("New/A/fresh.flac", 333), // nothing like it on the player
                entry("New/A/other.mp3", 444),  // type differs from the copy
            ],
        );
        let held = |rel: &str| short_path(rel);
        let (solo, one, two, mp3) = (
            held("Old/A/solo.flac"),
            held("Old/A/1.flac"),
            held("Old/A/2.flac"),
            held("Old/A/other.flac"),
        );
        let mut scan = DeviceScan::default();
        for (rel, size) in [(&solo, 111), (&one, 222), (&two, 222), (&mp3, 444)] {
            scan.files.insert(storage::fold_rel(rel), (size, 0.0));
        }
        let stale = vec![solo.clone(), one.clone(), two.clone(), mp3.clone()];
        let tag = |title: &str| TagInfo {
            title: title.into(),
            album: "A".into(),
            ..TagInfo::default()
        };
        let orphan_tags: HashMap<String, TagInfo> = [(&one, tag("One")), (&two, tag("Two"))]
            .into_iter()
            .map(|(k, t)| (storage::fold_rel(k), t))
            .collect();
        let row = |rel: &str, title: &str| {
            (
                storage::fold_rel(rel),
                FileRow {
                    rel: rel.into(),
                    title: title.into(),
                    album: "A".into(),
                    ..FileRow::default()
                },
            )
        };
        let library: HashMap<String, FileRow> =
            [row("New/A/one.flac", "One"), row("New/A/two.flac", "Two")]
                .into_iter()
                .collect();

        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &HashMap::new(),
            &orphan_tags,
            &library,
            &Manifest::default(),
        );
        let mut got: Vec<(String, String)> =
            moves.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        got.sort();
        let mut want = vec![
            ("new/a/one.flac".to_string(), one.clone()),
            ("new/a/solo.flac".to_string(), solo.clone()),
            ("new/a/two.flac".to_string(), two.clone()),
        ];
        want.sort();
        assert_eq!(got, want);

        // the copy job renames the old copy into place
        plan.moves = moves;
        let jobs = build_copy_jobs(
            &config,
            &plan,
            &HashMap::from([(config.dest_drive(), scan.clone())]),
        );
        let solo_job = jobs
            .iter()
            .find(|j| j.source_rel == "New/A/solo.flac")
            .unwrap();
        assert_eq!(solo_job.op, CopyOp::Adopt);
        assert_eq!(solo_job.adopt_from, storage::join(&dest_s, &[&solo]));
        assert_eq!(
            jobs.iter().filter(|j| j.op == CopyOp::Add).count(),
            2,
            "fresh and other.mp3 are copied"
        );

        // Preview: moved, not added and removed
        let diff = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            &dest_s,
            &jobs,
            &stale,
            &HashMap::new(),
        );
        assert_eq!(diff.moved, 3);
        assert_eq!(diff.add_files(), 2);
        assert_eq!(
            diff.remove_files(),
            1,
            "only the mp3-type orphan goes: {diff:?}"
        );
    }

    #[test]
    fn ipod_moves_need_agreeing_content_keys() {
        use crate::ipod::short_path;
        let config = test_config("/nowhere/ipod", crate::walkman::KIND_IPOD);
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("New".into(), config.dest_drive());
        plan.source_files.insert(
            "New".into(),
            vec![FileEntry {
                rel_path: "New/x.flac".into(),
                size: 5,
                content_key: "k1".into(),
                ..FileEntry::default()
            }],
        );
        let old = short_path("Old/x.flac");
        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(&old), (5, 0.0));
        scan.content_keys
            .insert(storage::fold_rel(&old), "k2".into());
        let stale = vec![old.clone()];
        let none = HashMap::new();
        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &none,
            &HashMap::new(),
            &HashMap::new(),
            &Manifest::default(),
        );
        assert!(moves.is_empty(), "same size, different song");
        scan.content_keys
            .insert(storage::fold_rel(&old), "k1".into());
        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &none,
            &HashMap::new(),
            &HashMap::new(),
            &Manifest::default(),
        );
        assert_eq!(moves.get("new/x.flac"), Some(&old));
    }

    #[test]
    fn stale_pass_is_hashset_lookup() {
        let mut plan = LibraryPlan::default();
        plan.desired_files.insert(sep(&["Artist", "keep.flac"]));
        let mut scan = DeviceScan::default();
        let keep = sep(&["Artist", "Keep.flac"]);
        let drop = sep(&["Artist", "gone.flac"]);
        let playlist = sep(&["Playlists", "mood.m3u8"]);
        let root_list = "Mix.m3u8".to_string();
        scan.files.insert(storage::fold_rel(&keep), (1, 0.0));
        scan.files.insert(storage::fold_rel(&drop), (1, 0.0));
        scan.files.insert(storage::fold_rel(&playlist), (1, 0.0));
        scan.files.insert(storage::fold_rel(&root_list), (1, 0.0));
        scan.artist_files
            .insert("Artist".into(), vec![keep.clone(), drop.clone()]);
        scan.artist_files
            .insert("Playlists".into(), vec![playlist.clone()]);
        let mut stale = Vec::new();
        let mut notes = Vec::new();
        collect_stale_files(&plan, &scan, &|_| false, &mut stale, &mut |s, _, _| {
            notes.push(s.to_string())
        });
        let stale_set: HashSet<String> = stale.into_iter().collect();
        assert_eq!(
            stale_set,
            HashSet::from([drop, playlist]),
            "nested playlists are stale; root Mix.m3u8 is not"
        );
        assert!(notes.iter().any(|n| n.contains("Planning: stale files")));
    }

    fn job(rel: &str, op: CopyOp, adopt_from: &str) -> CopyJob {
        CopyJob {
            rel_path: rel.into(),
            adopt_from: adopt_from.into(),
            op,
            ..CopyJob::default()
        }
    }

    #[test]
    fn copy_jobs_run_adopt_replace_then_add() {
        let mut jobs = vec![
            job("new.flac", CopyOp::Add, ""),
            job("old.flac", CopyOp::Replace, ""),
            job("moved.flac", CopyOp::Adopt, r"E:\MUSIC\held.flac"),
            job("later.flac", CopyOp::Add, ""),
        ];
        sort_copy_jobs(&mut jobs);
        assert_eq!(
            jobs.iter().map(|j| j.op).collect::<Vec<_>>(),
            vec![CopyOp::Adopt, CopyOp::Replace, CopyOp::Add, CopyOp::Add]
        );
    }

    #[test]
    fn adopt_sources_are_deferred_until_after_rename() {
        let dest = r"E:\MUSIC";
        let held = dest_adopt_held(
            &[job(
                "Artist\\track.flac",
                CopyOp::Adopt,
                &storage::join(dest, &["OldArtist", "track.flac"]),
            )],
            dest,
        );
        let stale = vec![sep(&["Gone", "x.flac"]), sep(&["OldArtist", "track.flac"])];
        let (ready, deferred) = partition_stale(&stale, &held);
        assert_eq!(ready, vec![&stale[0]]);
        assert_eq!(deferred, vec![&stale[1]]);
    }

    #[test]
    fn sync_preview_lists_removals_before_copies() {
        let dest = "MUSIC".to_string();
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![
                FileEntry {
                    rel_path: sep(&["Keep", "old.flac"]),
                    size: 10,
                    mtime: 9.0,
                    content_key: String::new(),
                },
                FileEntry {
                    rel_path: sep(&["Keep", "new.flac"]),
                    size: 4,
                    mtime: 9.0,
                    content_key: String::new(),
                },
            ],
        );
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel(&sep(&["Keep", "old.flac"])), (3, 0.0));
        scan.files
            .insert(storage::fold_rel(&sep(&["Gone", "x.flac"])), (8, 0.0));
        let mut report = ScanReport {
            plan: Some(plan),
            stale_files: vec![sep(&["Gone", "x.flac"])],
            ..ScanReport::default()
        };
        report.device_scans.insert(dest.clone(), scan);

        let mut settings = crate::walkman::SyncSettings {
            auto_detect_drives: false,
            active_device: "test".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "test".into(),
            crate::walkman::DeviceProfile {
                name: "test".into(),
                allow_same_volume: true,
                internal_drive: dest,
                dest: "internal".into(),
                ..crate::walkman::DeviceProfile::default()
            },
        );
        let config = AppConfig {
            settings,
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };
        let preview = sync_library(&config, &report, true, &mut |_, _, _| {});
        let logs = preview.logs.join("\n");
        let remove_at = logs.find("- ").expect(&logs);
        let replace_at = logs.find("~ ").expect(&logs);
        let add_at = logs.find("+ ").expect(&logs);
        assert!(remove_at < replace_at && replace_at < add_at, "{logs}");
        assert!(logs.contains("would remove"));
        assert!(logs.contains("would modify"));
        assert!(logs.contains("would add"));
    }

    #[test]
    fn a_long_preview_lists_the_last_files() {
        let config = AppConfig {
            settings: crate::walkman::SyncSettings {
                auto_detect_drives: false,
                ..Default::default()
            },
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };
        let report = ScanReport {
            plan: Some(LibraryPlan::default()),
            stale_files: (0..200).map(|i| format!("{i}.flac")).collect(),
            ..ScanReport::default()
        };
        let logs = sync_library(&config, &report, true, &mut |_, _, _| {}).logs;
        let at = logs
            .iter()
            .position(|l| l == "... 120 more removals")
            .expect("the files left out");
        assert_eq!(logs[at + 1], "- 120.flac");
        assert_eq!(logs[at + PREVIEW_CAP], "- 199.flac");
        assert_eq!(logs.len(), at + PREVIEW_CAP + 1);
    }

    #[test]
    fn sync_deletes_before_replace_before_add() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("lib");
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(src.join("Keep")).unwrap();
        fs::create_dir_all(dest.join("Keep")).unwrap();
        fs::create_dir_all(dest.join("Gone")).unwrap();
        fs::write(src.join("Keep").join("old.flac"), b"replaced").unwrap();
        fs::write(src.join("Keep").join("new.flac"), b"added!").unwrap();
        fs::write(dest.join("Keep").join("old.flac"), b"old").unwrap();
        fs::write(dest.join("Gone").join("x.flac"), b"stale").unwrap();

        let dest_s = dest.to_string_lossy().into_owned();
        let src_s = src.to_string_lossy().into_owned();
        let keep_old = sep(&["Keep", "old.flac"]);
        let keep_new = sep(&["Keep", "new.flac"]);
        let gone = sep(&["Gone", "x.flac"]);

        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![
                FileEntry {
                    rel_path: keep_old.clone(),
                    size: 8,
                    mtime: 99.0,
                    content_key: String::new(),
                },
                FileEntry {
                    rel_path: keep_new.clone(),
                    size: 6,
                    mtime: 99.0,
                    content_key: String::new(),
                },
            ],
        );
        plan.desired_files.insert(keep_old.clone());
        plan.desired_files.insert(keep_new.clone());

        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(&keep_old), (3, 0.0));
        scan.files.insert(storage::fold_rel(&gone), (5, 0.0));
        scan.artist_files
            .insert("Keep".into(), vec![keep_old.clone()]);
        scan.artist_files.insert("Gone".into(), vec![gone.clone()]);

        let mut report = ScanReport {
            plan: Some(plan),
            stale_files: vec![gone.clone()],
            ..ScanReport::default()
        };
        report.device_scans.insert(dest_s.clone(), scan);

        let mut settings = crate::walkman::SyncSettings {
            source_dir: src_s,
            auto_detect_drives: false,
            active_device: "test".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "test".into(),
            crate::walkman::DeviceProfile {
                name: "test".into(),
                allow_same_volume: true,
                internal_drive: dest_s,
                dest: "internal".into(),
                ..crate::walkman::DeviceProfile::default()
            },
        );
        let config = AppConfig {
            settings,
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };

        let mut labels = Vec::new();
        let result = sync_library(&config, &report, false, &mut |msg, _, _| {
            if msg.starts_with(['-', '~', '+']) && labels.last().map(String::as_str) != Some(msg) {
                labels.push(msg.to_string());
            }
        });
        assert_eq!(result.failed, 0, "{:?} labels={labels:?}", result.logs);
        let remove_at = labels
            .iter()
            .position(|s| s.starts_with('-'))
            .expect("remove");
        let replace_at = labels
            .iter()
            .position(|s| s.starts_with('~'))
            .expect("replace");
        let add_at = labels.iter().position(|s| s.starts_with('+')).expect("add");
        assert!(remove_at < replace_at && replace_at < add_at, "{labels:?}");
        // the log lists what was seen going by, copies too
        let mut listed = result.logs.clone();
        listed.retain(|l| is_file_line(l));
        assert_eq!(listed, labels);
        assert!(!dest.join("Gone").join("x.flac").exists());
        assert_eq!(
            fs::read(dest.join("Keep").join("old.flac")).unwrap(),
            b"replaced"
        );
        assert_eq!(
            fs::read(dest.join("Keep").join("new.flac")).unwrap(),
            b"added!"
        );
    }

    /// A log of `files` removals, numbered from 0.
    fn long_log(files: usize) -> SyncResult {
        let mut result = SyncResult::default();
        for i in 0..files {
            result.log(format!("- line {i}"));
        }
        result
    }

    #[test]
    fn a_long_log_keeps_the_latest_files() {
        let logs = long_log(450).logs;
        assert_eq!(logs.len(), LOG_CAP + 1);
        assert_eq!(logs[..2], ["… and 50 more", "- line 50"]);
        assert_eq!(logs[LOG_CAP], "- line 449");
        assert_eq!(long_log(LOG_CAP).logs[0], "- line 0", "all of them fit");
    }

    #[test]
    fn summary_and_failed_lines_survive_a_long_log() {
        let mut result = SyncResult::default();
        result.log("Zune: 89 file(s) converted");
        result.log("- first");
        result.log("! bad.flac: could not read");
        for i in 0..450 {
            result.log(format!("+ {i}"));
        }
        result.log("Likes: 67 hearts set");
        assert_eq!(
            result.logs[..4],
            [
                "Zune: 89 file(s) converted",
                "! bad.flac: could not read",
                "… and 52 more",
                "+ 51"
            ]
        );
        assert_eq!(result.logs.last().unwrap(), "Likes: 67 hearts set");
    }

    #[test]
    fn long_logs_of_two_steps_count_what_is_left_out_once() {
        let more = |r: &SyncResult| -> Vec<String> {
            let more = r.logs.iter().filter(|l| l.starts_with('…'));
            more.cloned().collect()
        };
        for (first, then) in [(10, 450), (450, 10), (450, 450), (300, 300)] {
            let mut result = long_log(first);
            result.log("a step's result");
            result.append_log(long_log(then));
            let left_out = first + then - LOG_CAP;
            assert_eq!(more(&result), [format!("… and {left_out} more")]);
            let files = result.logs.iter().filter(|l| is_file_line(l)).count();
            assert_eq!(files, LOG_CAP, "{first} then {then}");
            assert_eq!(result.logs.last(), Some(&format!("- line {}", then - 1)));
            // where the files left out were: before all that are listed
            let at = |what: fn(&str) -> bool| result.logs.iter().position(|l| what(l));
            assert!(at(|l| l.starts_with('…')) < at(is_file_line));
        }
    }

    #[test]
    fn playlist_line_strips_source_prefix_without_canonicalize() {
        let src = if cfg!(windows) {
            r"\\server\Music"
        } else {
            "/Volumes/Music"
        };
        let abs = storage::join(src, &["Artist", "Album", "01.flac"]);
        let rel = strip_source_prefix(Path::new(&abs), src).expect("prefix");
        assert_eq!(
            storage::fold_rel(&rel),
            storage::fold_rel(&sep(&["Artist", "Album", "01.flac"]))
        );
        assert_eq!(
            strip_source_prefix(Path::new(&sep(&["Artist", "Album", "01.flac"])), src),
            None,
            "relative catalog paths are not a source prefix"
        );
    }

    #[test]
    fn playlist_tracks_prefers_catalog_relative_and_string_strip() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("Music");
        let lists = tmp.path().join("Playlists");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&lists).unwrap();
        let m3u = lists.join("mix.m3u8");
        let src_s = src.to_string_lossy().into_owned();
        let abs = storage::join(&src_s, &["Kept", "a.flac"]);
        let body = format!(
            "#EXTM3U\nKept{sep}a.flac\n{abs}\n# comment\n",
            sep = std::path::MAIN_SEPARATOR
        );
        fs::write(&m3u, body).unwrap();
        let tracks = playlist_tracks(&m3u, &src_s);
        assert_eq!(tracks.len(), 2, "{tracks:?}");
        let folded: Vec<String> = tracks.iter().map(|t| storage::fold_rel(t)).collect();
        let want = storage::fold_rel(&sep(&["Kept", "a.flac"]));
        assert!(folded.iter().all(|t| t == &want), "{folded:?}");
    }

    pub(super) fn test_config(dest: &str, kind: &str) -> AppConfig {
        let mut settings = crate::walkman::SyncSettings {
            auto_detect_drives: false,
            active_device: "wm".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "wm".into(),
            crate::walkman::DeviceProfile {
                name: "WM1A".into(),
                allow_same_volume: true,
                internal_drive: dest.to_string(),
                dest: "internal".into(),
                device_kind: kind.to_string(),
                ..crate::walkman::DeviceProfile::default()
            },
        );
        AppConfig {
            settings,
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        }
    }

    /// Folders saved before the check: one in the library goes, one on an
    /// unplugged player stays, and the user is told.
    #[test]
    fn saved_folders_in_the_library_are_forgotten_and_said_so() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("Music").to_string_lossy().into_owned();
        fs::create_dir_all(&share).unwrap();
        let away = "/Volumes/no such player/MUSIC";
        let mut config = test_config(away, walkman::KIND_CINDER);
        config.settings.source_dir = share.clone();
        let profile = config.settings.active_profile_mut();
        profile.sd_drive = storage::join(&share, &["MUSIC"]);
        profile.sd_serial = "nas".into();
        assert!(config.drop_refused_drives());
        let profile = config.settings.active_profile().unwrap();
        assert_eq!(profile.internal_drive, away);
        assert_eq!(
            (profile.sd_drive.as_str(), profile.sd_serial.as_str()),
            ("", "")
        );
        let said = config.settings.notices.join("\n");
        assert!(said.contains("WM1A") && said.contains(&share), "{said}");
        assert!(!config.drop_refused_drives(), "said once");
        // the library's own drive is the user's to allow, so it stays saved
        let player = tmp.path().join("Player/MUSIC");
        fs::create_dir_all(&player).unwrap();
        config.settings.active_profile_mut().allow_same_volume = false;
        config.settings.active_profile_mut().sd_drive = player.to_string_lossy().into_owned();
        assert!(!config.drop_refused_drives());
    }

    #[test]
    fn album_sample_is_stable_whole_albums_under_the_cap() {
        let mut files: HashMap<String, Vec<FileEntry>> = HashMap::new();
        for a in 0..40 {
            for t in 0..3 {
                files
                    .entry(format!("Artist{}", a % 7))
                    .or_default()
                    .push(FileEntry {
                        rel_path: format!("Artist{}/Album{a}/{t}.flac", a % 7),
                        size: 100,
                        ..FileEntry::default()
                    });
            }
        }
        let pick = |seed: u64| {
            let (mut plan, mut used, mut result) =
                (LibraryPlan::default(), 0u64, SyncResult::default());
            add_album_sample(&files, 1_000, seed, &mut used, &mut plan, &mut result);
            let mut rels: Vec<String> = plan.desired_files.into_iter().collect();
            rels.sort();
            (rels, used)
        };
        let (a, used) = pick(7);
        assert_eq!(used, 900, "three whole 300-byte albums fit under 1000");
        assert_eq!(a.len(), 9);
        let albums: HashSet<&str> = a.iter().map(|r| r.rsplit_once('/').unwrap().0).collect();
        assert_eq!(albums.len(), 3);
        assert_eq!(pick(7).0, a, "same seed, same sample");
        assert_ne!(pick(8).0, a, "another seed draws another sample");
    }

    /// What a sync would do: (the library files chosen, the files copied, the
    /// files removed), sorted.
    fn planned(config: &AppConfig) -> (ScanReport, [Vec<String>; 3]) {
        let report = build_scan_report(config, ScanOpts::BEFORE_SYNC, &mut |_, _, _| {});
        let plan = report.plan.as_ref().expect(&report.blocked);
        let jobs = build_copy_jobs(config, plan, &report.device_scans);
        let mut lists = [
            plan.desired_files.iter().cloned().collect::<Vec<_>>(),
            jobs.iter().map(|j| j.library_rel().to_string()).collect(),
            report.stale_files.clone(),
        ]
        .map(|rels| {
            rels.iter()
                .map(|r| r.replace('\\', "/"))
                .collect::<Vec<_>>()
        });
        lists.iter_mut().for_each(|l| l.sort());
        (report, lists)
    }

    #[test]
    fn plans_agree_whichever_of_two_case_twins_the_share_shows() {
        let share = storage::stand_in::TwinShare::new();
        let player = share.path("player");
        let on_player = |rel: &str| {
            fs::create_dir_all(player.join(rel).parent().unwrap()).unwrap();
            fs::write(player.join(rel), [0u8; 10]).unwrap();
        };
        let mut config = test_config(&player.to_string_lossy(), crate::walkman::KIND_CINDER);
        config.settings.source_dir = share.root();
        config.settings.playlist_dir = share.path("none").to_string_lossy().into_owned();
        // a serial of its own: the tests share a catalog
        fs::create_dir_all(&player).unwrap();
        fs::write(player.join(".sony-sync-serial"), "case-twins").unwrap();
        on_player("Mae/Morning/1.flac");
        on_player("Mae/Evening/1.flac");
        on_player("Mae/Evening/cover.jpg");
        on_player("Old/Album/1.flac");
        // indexed while the server had one of the two folders
        share.one_name();
        let (_, before) = planned(&config);
        assert_eq!(
            before[2],
            [
                "Mae/Evening/1.flac",
                "Mae/Evening/cover.jpg",
                "Old/Album/1.flac"
            ]
        );

        share.two_names();
        for shown in ["two", "one", "two"] {
            share.show(shown);
            let (report, [chosen, copied, removed]) = planned(&config);
            assert_eq!(
                chosen,
                [
                    "Mae/Morning/1.flac",
                    "Mae/Morning/2.flac",
                    "Other/Album/1.flac"
                ],
                "{shown}"
            );
            assert_eq!(
                copied,
                ["Mae/Morning/2.flac", "Other/Album/1.flac"],
                "{shown}"
            );
            // the song only the player has may be in the folder not shown
            assert_eq!(removed, ["Old/Album/1.flac"], "{shown}");
            let changes = Changes::of(&config, &report);
            assert_eq!(changes.diff.remove_files(), 1, "{shown}");
            let said = sync_library(&config, &report, true, &mut |_, _, _| {}).logs;
            assert!(
                said.iter().any(|l| l == "  Mae / mae (2 song(s) indexed)"),
                "{said:?}"
            );
            assert!(
                said.iter().any(|l| l.contains("1 file(s) on the player")),
                "{said:?}"
            );
        }

        // not chosen for this player: it goes, as any other song would
        config.settings.excluded_albums = "Mae".into();
        let (_, [chosen, _, removed]) = planned(&config);
        assert_eq!(chosen, ["Other/Album/1.flac"]);
        assert_eq!(removed.len(), 4, "{removed:?}");
        config.settings.excluded_albums.clear();

        // merged on the server
        share.one_name();
        share.show("one");
        assert_eq!(planned(&config).1, before);
    }

    #[test]
    fn an_ipod_keeps_songs_named_as_a_case_twin() {
        let twins = [storage::CaseTwins {
            names: vec!["CAKE".into(), "Cake".into()],
        }];
        let config = test_config("/nowhere/ipod", crate::walkman::KIND_IPOD);
        let names: HashMap<String, String> = [
            ("f00/aaaaaa.flac", "Cake/Fashion Nugget/Frank Sinatra"),
            ("f00/bbbbbb.flac", "Cakewalk/Album/Song"),
            ("f00/cccccc.flac", "CAKE/Comfort Eagle/1.flac"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let library = HashSet::from(["cake/comfort eagle/1.flac".to_string()]);
        let mut stale: Vec<String> = ["F00/AAAAAA.flac", "F00/BBBBBB.flac", "F00/CCCCCC.flac"]
            .map(String::from)
            .into();
        let kept = keep_case_twins(&twins, &config, &library, &names, &mut stale);
        assert_eq!(kept, HashSet::from(["f00/aaaaaa.flac".to_string()]));
        // the last is in the index, so the plan knows it is not wanted
        assert_eq!(stale, ["F00/BBBBBB.flac", "F00/CCCCCC.flac"]);
    }

    /// A playlist's track that the index lacks is looked for on the disk; in
    /// one of two twins that would find it on one scan and not the next.
    #[test]
    fn a_playlist_does_not_bring_a_song_from_a_case_twin_by_chance() {
        let share = storage::stand_in::TwinShare::new();
        let lists = share.path("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Mix.m3u8"),
            "Mae/Morning/1.flac\nOther/Album/1.flac\n",
        )
        .unwrap();
        let mut selection = crate::selection::Selection::default();
        selection.include = vec![crate::selection::Rule::Playlist {
            playlist: "library".into(),
            name: "Mix".into(),
            id: String::new(),
        }];
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        cat.refresh_source(&share.root(), RefreshOpts::default(), None);
        for shown in ["one", "two"] {
            share.show(shown);
            let mut plan = LibraryPlan::default();
            add_playlist_tracks(
                &selection,
                &cat,
                &share.root(),
                &lists.to_string_lossy(),
                "",
                0,
                &mut 0,
                &mut plan,
                &mut SyncResult::default(),
            );
            let added: Vec<_> = plan.extra_files.iter().map(|e| &e.rel_path).collect();
            assert_eq!(added, ["Other/Album/1.flac"], "{shown}");
        }
    }

    #[test]
    fn keep_existing_removes_nothing_and_never_moves_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("Music");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, crate::walkman::KIND_IPOD);
        config.settings.active_profile_mut().keep_existing = true;
        assert!(config.keep_existing());
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("A".into(), dest_s.clone());
        plan.source_files.insert(
            "A".into(),
            vec![FileEntry {
                rel_path: "A/new.flac".into(),
                size: 4,
                mtime: 1.0,
                content_key: "k".into(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel("Old/held.flac"), (4, 1.0));
        scan.content_keys
            .insert(storage::fold_rel("Old/held.flac"), "k".into());
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&config, &plan, &scans);
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            jobs[0].op,
            CopyOp::Add,
            "copied, not moved from Old/held.flac"
        );
    }

    #[test]
    fn a_zune_keeps_matched_tracks_before_filling_by_artist() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/x/1.flac", "B/y/1.flac", "Z/z/1.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), [0u8; 100]).unwrap();
        }
        let mut config = test_config("zune://test-serial", crate::walkman::KIND_ZUNE);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = tmp.path().join("none").to_string_lossy().into_owned();
        // A 100-byte FLAC is counted at 50 (converted to AAC); room for one.
        config.settings.active_profile_mut().internal_max_gb = 75.0 / (1024.0 * 1024.0 * 1024.0);
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let matched = crate::catalog::ZuneObject {
            handle: 7,
            rel: "Z/z/1.flac".into(),
            adopted: true,
            ..Default::default()
        };
        cat.set_zune_objects("test-serial", &[matched]).unwrap();

        // Z is on the Zune, so it takes none of the budget
        let mut on_zune = DeviceScan::default();
        on_zune
            .files
            .insert(storage::fold_rel("Z/z/1.flac"), (100, 0.0));
        let scans = HashMap::from([("zune://test-serial".to_string(), on_zune)]);
        let plan_now = |config: &AppConfig, cat: &Catalog| {
            let mut result = SyncResult::default();
            let plan = build_library_plan(config, &mut result, &scans, cat, None).unwrap();
            let mut wanted: Vec<String> = plan
                .desired_files
                .iter()
                .map(|d| d.replace('\\', "/"))
                .collect();
            wanted.sort();
            (wanted, result.logs)
        };
        let (wanted, logs) = plan_now(&config, &cat);
        // Z was on the Zune already and stays; A fills the rest; B does not fit.
        assert_eq!(wanted, ["A/x/1.flac", "Z/z/1.flac"], "{logs:?}");
        assert!(
            logs.iter().any(|l| l.starts_with("Zune: keeping 1 tracks")),
            "{logs:?}"
        );

        // Music chosen for the player: only the choice counts.
        use crate::selection::{Mode, Rule, Selection};
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Artist { artist: "B".into() }],
            ..Selection::default()
        };
        let (wanted, logs) = plan_now(&config, &cat);
        assert_eq!(wanted, ["B/y/1.flac"], "{logs:?}");
    }

    #[test]
    fn a_zune_set_to_lossless_upgrades_only_what_fits() {
        use crate::zune::objects::format::{M4A, MP3, WMA};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let files = ["A/x/1.flac", "A/x/2.flac", "A/x/3.flac", "A/x/4.mp3"];
        fs::create_dir_all(lib.join("A/x")).unwrap();
        for rel in files {
            fs::write(lib.join(rel), vec![0u8; 100_000]).unwrap();
        }
        let mut config = test_config("zune://test-serial", crate::walkman::KIND_ZUNE);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = tmp.path().join("none").to_string_lossy().into_owned();
        // each FLAC is counted at 110,000 + 65,536 bytes as WMA Lossless
        config.settings.active_profile_mut().internal_max_gb =
            400_000.0 / (1024.0 * 1024.0 * 1024.0);
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut on_zune = DeviceScan::default();
        let mut objects = Vec::new();
        for (i, (rel, format)) in files.iter().zip([M4A, M4A, M4A, MP3]).enumerate() {
            on_zune.files.insert(storage::fold_rel(rel), (100_000, 0.0));
            objects.push(crate::catalog::ZuneObject {
                handle: i as u32 + 1,
                rel: rel.to_string(),
                size: 100_000,
                format,
                ..Default::default()
            });
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        let scans = HashMap::from([("zune://test-serial".to_string(), on_zune)]);
        let plan_now = |config: &AppConfig, cat: &Catalog| {
            let mut result = SyncResult::default();
            let plan = build_library_plan(config, &mut result, &scans, cat, None).unwrap();
            let jobs: Vec<(String, CopyOp)> = build_copy_jobs(config, &plan, &scans)
                .into_iter()
                .map(|j| (j.rel_path.replace('\\', "/"), j.op))
                .collect();
            (plan.desired_files.len(), jobs, result.logs)
        };
        let (wanted, jobs, logs) = plan_now(&config, &cat);
        assert_eq!((wanted, jobs.len()), (4, 0), "AAC is wanted: {logs:?}");

        config.settings.active_profile_mut().zune_lossless = true;
        let (wanted, mut jobs, logs) = plan_now(&config, &cat);
        assert_eq!(wanted, 4, "nothing comes off for want of room");
        jobs.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            jobs,
            [
                ("A/x/1.flac".to_string(), CopyOp::Replace),
                ("A/x/2.flac".to_string(), CopyOp::Replace)
            ],
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|l| l.contains("1 tracks stay as AAC")),
            "{logs:?}"
        );

        // once they are lossless they stay, and go back when it is turned off
        for o in &mut objects[..3] {
            o.format = WMA;
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        assert!(plan_now(&config, &cat).1.is_empty());
        config.settings.active_profile_mut().zune_lossless = false;
        assert_eq!(
            plan_now(&config, &cat).1.len(),
            3,
            "all three, never the MP3"
        );
        // tracks other software put on are left as they are
        for o in &mut objects {
            o.adopted = true;
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        assert!(plan_now(&config, &cat).1.is_empty());
    }

    #[test]
    fn chosen_music_plans_only_the_selection_and_its_playlists() {
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in [
            "Radiohead/OK/1.flac",
            "Radiohead/OK/2.flac",
            "Radiohead/KidA/1.flac",
            "Bjork/Post/1.flac",
            "Other/X/1.flac",
        ] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Road.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Bjork/Post/1.flac").display()),
        )
        .unwrap();
        fs::write(
            lists.join("Gym.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Radiohead/OK/1.flac").display()),
        )
        .unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, crate::walkman::KIND_CINDER);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist {
                    artist: "Radiohead".into(),
                },
                Rule::Playlist {
                    playlist: "library".into(),
                    name: "Road".into(),
                    id: String::new(),
                },
            ],
            exclude: vec![Rule::Track {
                track: "Radiohead/OK/2.flac".into(),
                key: String::new(),
            }],
            likes: false,
        };
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();

        let mut chosen: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        chosen.sort();
        assert_eq!(
            chosen,
            [
                "Bjork/Post/1.flac",
                "Radiohead/KidA/1.flac",
                "Radiohead/OK/1.flac"
            ],
            "{:?}",
            result.logs
        );
        assert!(
            plan.assignments.is_empty(),
            "nothing is planned by whole folder"
        );
        assert_eq!(build_copy_jobs(&config, &plan, &HashMap::new()).len(), 3);
        // only the chosen playlist is written
        let mut names: Vec<&String> = plan.playlist.keys().collect();
        names.sort();
        assert_eq!(names, ["Road.m3u8"]);
        assert_eq!(
            plan.why.get("bjork/post/1.flac").map(String::as_str),
            Some("library playlist “Road”")
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("Music on this player: chosen")),
            "{:?}",
            result.logs
        );

        // the preview counts the chosen folders as planned, not removed
        let diff = classify_plan_diff(Some(&plan), None, &dest_s, &[], &[], &HashMap::new());
        assert!(diff.removed.is_empty());

        // a default selection is not written to sync.json
        let json = serde_json::to_string(&crate::walkman::DeviceProfile::default()).unwrap();
        assert!(!json.contains("selection"), "{json}");
    }

    #[test]
    fn walkman_keeps_the_fuller_of_a_library_and_navidrome_playlist_with_one_name() {
        use crate::playlists::{Origin, RemoteCache, Source, SourcePlaylist, TEST_CACHE};
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/One/1.flac", "B/Two/2.flac", "C/Three/3.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lib_s = lib.to_string_lossy().into_owned();
        let abs = |rel: &str| lib.join(rel).to_string_lossy().into_owned();
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("road trip.m3u8"),
            format!("#EXTM3U\n{}\n", abs("A/One/1.flac")),
        )
        .unwrap();
        fs::write(
            lists.join("Gym.m3u8"),
            format!(
                "#EXTM3U\n{}\n{}\n",
                abs("A/One/1.flac"),
                abs("B/Two/2.flac")
            ),
        )
        .unwrap();
        let cache_path = tmp.path().join("remote.json");
        TEST_CACHE.with(|c| *c.borrow_mut() = Some(cache_path.clone()));
        let mut cache = RemoteCache {
            library: lib_s.clone(),
            ..RemoteCache::default()
        };
        let list = |name: &str, id: &str, tracks: &[&str]| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            ..SourcePlaylist::default()
        };
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![
                list("Road-Trip", "nd-1", &["A/One/1.flac", "B/Two/2.flac"]),
                list("gym", "nd-2", &["C/Three/3.flac"]),
            ],
        });
        cache.save_to(&cache_path).unwrap();

        let dest = tmp.path().join("WALKMAN").join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let mut config = test_config(&dest.to_string_lossy(), crate::walkman::KIND_CINDER);
        config.settings.source_dir = lib_s;
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        let pl = |origin: &str, name: &str, id: &str| Rule::Playlist {
            playlist: origin.into(),
            name: name.into(),
            id: id.into(),
        };
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist { artist: "A".into() },
                Rule::Artist { artist: "B".into() },
                Rule::Artist { artist: "C".into() },
                pl("library", "road trip", ""),
                pl("library", "Gym", ""),
                pl("navidrome", "Road-Trip", "nd-1"),
                pl("navidrome", "gym", "nd-2"),
            ],
            exclude: vec![],
            likes: false,
        };
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        TEST_CACHE.with(|c| *c.borrow_mut() = None);
        let mut library: Vec<&str> = plan.playlist.keys().map(String::as_str).collect();
        library.sort();
        assert_eq!(
            library,
            ["Gym.m3u8"],
            "the library's Gym has more tracks; its road trip has fewer: {:?}",
            result.logs
        );
        let remote: Vec<&str> = plan
            .remote_playlists
            .as_ref()
            .unwrap()
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(remote, ["Road-Trip"], "{:?}", result.logs);
    }

    #[test]
    fn chosen_navidrome_playlist_goes_on_a_walkman_with_its_tracks() {
        use crate::playlists::{Origin, RemoteCache, Source, SourcePlaylist, TEST_CACHE};
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/One/1.flac", "B/Two/2.flac", "C/Three/3.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lib_s = lib.to_string_lossy().into_owned();
        // a Navidrome pull cached two playlists
        let cache_path = tmp.path().join("remote.json");
        TEST_CACHE.with(|c| *c.borrow_mut() = Some(cache_path.clone()));
        let mut cache = RemoteCache {
            library: lib_s.clone(),
            ..RemoteCache::default()
        };
        let list = |name: &str, id: &str, tracks: &[&str]| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            ..SourcePlaylist::default()
        };
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![
                list("Late Night", "nd-1", &["B/Two/2.flac"]),
                list("Gym", "nd-2", &["C/Three/3.flac"]),
            ],
        });
        cache.save_to(&cache_path).unwrap();

        let dest = tmp.path().join("WALKMAN").join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, crate::walkman::KIND_CINDER);
        config.settings.source_dir = lib_s;
        config.settings.playlist_dir = tmp.path().join("no-lists").to_string_lossy().into_owned();
        let choose = |config: &mut AppConfig, include: Vec<Rule>| {
            config.settings.active_profile_mut().selection = Selection {
                mode: Mode::Chosen,
                include,
                exclude: vec![],
                likes: false,
            };
        };
        choose(
            &mut config,
            vec![
                Rule::Artist { artist: "A".into() },
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Late Night".into(),
                    id: "nd-1".into(),
                },
            ],
        );
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        let mut chosen: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        chosen.sort();
        assert_eq!(
            chosen,
            ["A/One/1.flac", "B/Two/2.flac"],
            "the playlist brings its track: {:?}",
            result.logs
        );
        let remote = plan.remote_playlists.clone().unwrap();
        assert_eq!(
            remote
                .iter()
                .map(|r| r.file_name.as_str())
                .collect::<Vec<_>>(),
            ["Late Night.m3u8"]
        );

        let (zune, all) = plan.zune_playlists();
        assert!(!all, "no library playlist folder here: remove none");
        assert_eq!(
            zune["Late Night.m3u8"],
            ["B/Two/2.flac"],
            "a Zune gets it too"
        );

        write_playlist_files(&config, &plan);
        assert_eq!(
            fs::read_to_string(dest.join("Late Night.m3u8")).unwrap(),
            "#EXTM3U\nB/Two/2.flac\n"
        );
        let root = tmp.path().join("WALKMAN");
        assert_eq!(
            fs::read_to_string(root.join("cinder_playlists/Late Night.m3u8")).unwrap(),
            "#EXTM3U\n/MUSIC/B/Two/2.flac\n"
        );
        assert!(!dest.join("Gym.m3u8").exists(), "not chosen");

        // choosing the other one instead swaps the files
        choose(
            &mut config,
            vec![
                Rule::Artist { artist: "A".into() },
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Gym".into(),
                    id: "nd-2".into(),
                },
            ],
        );
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        write_playlist_files(&config, &plan);
        assert!(dest.join("Gym.m3u8").is_file());
        assert!(
            !dest.join("Late Night.m3u8").exists()
                && !root.join("cinder_playlists/Late Night.m3u8").exists()
        );
        TEST_CACHE.with(|c| *c.borrow_mut() = None);
    }

    #[test]
    fn ipod_entries_map_old_and_new_music_folders() {
        let f = "iPod_Control/Music";
        assert_eq!(
            ipod_entry_rel("/Music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("/ipod_control/music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("A/1.flac\r", f, f).as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("../Music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(ipod_entry_rel("#EXTINF:1,x", f, f), None);
        assert_eq!(ipod_entry_rel("/Podcasts/x.mp3", f, "Playlists"), None);
    }

    #[test]
    fn liked_songs_on_an_ipod_bring_no_tracks() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/X/1.flac", "B/Y/2.flac"] {
            let p = lib.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"fLaC").unwrap();
        }
        let ipod = tmp.path().join("ipod");
        crate::ipod::tests::fixture_ipod(&ipod, "000A27001234ABCD");
        let music = ipod.join("iPod_Control/Music");
        fs::create_dir_all(&music).unwrap();
        let short = crate::ipod::short_path;
        fs::write(
            music.join("Liked Songs.m3u8"),
            format!(
                "#EXTM3U\n{}\n{}\n",
                short("A/X/1.flac"),
                short("B/Y/2.flac")
            ),
        )
        .unwrap();
        let mut config = test_config(&music.to_string_lossy(), crate::walkman::KIND_IPOD);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = String::new();
        // only chosen music, and nothing chosen (just podcasts, say)
        config.settings.active_profile_mut().selection.mode = crate::selection::Mode::Chosen;
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let planned = |config: &AppConfig| {
            let mut r = SyncResult::default();
            build_library_plan(config, &mut r, &HashMap::new(), &cat, None).unwrap()
        };
        let plan = planned(&config);
        assert!(plan.desired_files.is_empty(), "{:?}", plan.desired_files);
        assert!(build_copy_jobs(&config, &plan, &HashMap::new()).is_empty());

        // a liked song this app copied earlier is no longer kept for the list
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel(&short("B/Y/2.flac")), (4, 1.0));
        let mut stale = Vec::new();
        collect_stale_files(&plan, &scan, &|_| true, &mut stale, &mut |_, _, _| {});
        assert_eq!(stale, [storage::fold_rel(&short("B/Y/2.flac"))]);

        // choosing one of them brings that one
        config.settings.active_profile_mut().selection.include =
            vec![crate::selection::Rule::Artist { artist: "A".into() }];
        let plan = planned(&config);
        // on Windows a walked path can mix the two separators
        let desired: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        assert_eq!(desired, ["A/X/1.flac"]);
    }

    #[test]
    fn ipod_playlists_pull_in_their_tracks_and_live_in_playlists_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in [
            "Keep/A/1.flac",
            "Skip/B/2.flac",
            "Skip/B/3.flac",
            "Skip/B/4.flac",
        ] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Mix.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Skip/B/2.flac").display()),
        )
        .unwrap();
        let ipod = tmp.path().join("ipod");
        crate::ipod::tests::fixture_ipod(&ipod, "000A27001234ABCD");
        let music = ipod.join("iPod_Control/Music");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(ipod.join("Playlists")).unwrap();
        // a Rockbox-era playlist from another tool, still naming /Music
        fs::write(
            ipod.join("Playlists/Nav.m3u8"),
            "#EXTM3U\r\n/Music/Skip/B/3.flac\r\n",
        )
        .unwrap();

        let dest = music.to_string_lossy().into_owned();
        let mut config = test_config(&dest, crate::walkman::KIND_IPOD);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        config.settings.excluded_albums = "Skip".into();
        // playlists sync only when chosen
        config.settings.active_profile_mut().selection.include =
            vec![crate::selection::Rule::Playlist {
                playlist: "library".into(),
                name: "Mix.m3u8".into(),
                id: String::new(),
            }];
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();

        let mut extra: Vec<String> = plan
            .extra_files
            .iter()
            .map(|e| e.rel_path.replace('\\', "/"))
            .collect();
        extra.sort();
        // with a rule saved the selection plans the whole library too
        assert_eq!(
            extra,
            ["Keep/A/1.flac", "Skip/B/2.flac", "Skip/B/3.flac"],
            "{:?}",
            result.logs
        );
        assert!(!plan.desired_files.iter().any(|d| d.ends_with("4.flac")));
        let jobs = build_copy_jobs(&config, &plan, &HashMap::new());
        assert_eq!(jobs.len(), 3, "Keep/A/1 plus both playlist tracks");

        // the iPod's playlists are written by the central planner
        write_playlist_files(&config, &plan);
        assert!(
            !ipod.join("Playlists/Mix.m3u8").exists(),
            "write_playlist_files leaves the iPod to crate::playlists"
        );
        let index = crate::likes::LibraryIndex::from_entries(&config.source_dir(), Vec::new());
        let source =
            crate::playlists::library_source(&config.playlist_dir(), &config.source_dir(), &index)
                .unwrap();
        let lists_plan = crate::playlists::plan_ipod(&ipod, "iPod_Control/Music", vec![source]);
        crate::playlists::apply(&lists_plan).unwrap();
        // tracks are stored under short Fnn/ names, and playlists name those
        let short2 = crate::ipod::short_path("Skip/B/2.flac");
        let short3 = crate::ipod::short_path("Skip/B/3.flac");
        assert!(
            jobs.iter()
                .all(|j| crate::ipod::is_short_layout(&j.rel_path)),
            "{jobs:?}"
        );
        assert!(jobs
            .iter()
            .any(|j| j.rel_path == short2 && j.library_rel() == "Skip/B/2.flac"));
        let mix = fs::read_to_string(ipod.join("Playlists/Mix.m3u8")).unwrap();
        assert!(
            mix.contains(&format!("/iPod_Control/Music/{short2}")),
            "{mix}"
        );
        assert!(!music.join("Mix.m3u8").exists());

        // once the track is copied, the old /Music line is pointed at it
        fs::create_dir_all(music.join(&short3).parent().unwrap()).unwrap();
        fs::write(music.join(&short3), b"fLaC").unwrap();
        assert_eq!(fix_ipod_playlist_paths(&ipod, "iPod_Control/Music"), 1);
        assert_eq!(
            fs::read_to_string(ipod.join("Playlists/Nav.m3u8")).unwrap(),
            format!("#EXTM3U\r\n/iPod_Control/Music/{short3}\r\n")
        );
        assert_eq!(fix_ipod_playlist_paths(&ipod, "iPod_Control/Music"), 0);
        // a playlist naming a short path resolves back to the library file
        let mut result = SyncResult::default();
        let again = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        assert!(again.playlist_refs.contains(&storage::fold_rel(&short3)));

        // a device file only a playlist names is not stale
        let mut scan = DeviceScan::default();
        for rel in [short3.as_str(), "Other/x.flac"] {
            scan.files.insert(storage::fold_rel(rel), (4, 1.0));
        }
        let mut plan = again;
        plan.desired_files.remove("Skip/B/3.flac");
        let mut stale = Vec::new();
        collect_stale_files(&plan, &scan, &|_| false, &mut stale, &mut |_, _, _| {});
        assert_eq!(stale, ["other/x.flac"]);
        // once it is no longer wanted, a short-named file this app copied is
        // swept; one it did not copy (Finder's) is kept
        plan.playlist_refs.clear();
        let finder = "F07/ABCD.mp3";
        scan.files.insert(storage::fold_rel(finder), (4, 1.0));
        let mut stale = Vec::new();
        let ours = storage::fold_rel(&short3);
        collect_stale_files(&plan, &scan, &|f| f == ours, &mut stale, &mut |_, _, _| {});
        stale.sort();
        let mut want = vec!["other/x.flac".to_string(), storage::fold_rel(&short3)];
        want.sort();
        assert_eq!(stale, want);
    }

    #[test]
    fn cinder_removes_library_playlists_no_longer_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("WALKMAN");
        let dest = root.join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let config = test_config(&dest_s, crate::walkman::KIND_CINDER);
        let plan_of = |names: &[&str], read: bool| {
            let mut plan = LibraryPlan {
                library_playlists_read: read,
                ..LibraryPlan::default()
            };
            for n in names {
                plan.playlist
                    .insert(n.to_string(), vec!["A/B/1.flac".into()]);
                plan.playlist_drive.insert(n.to_string(), dest_s.clone());
            }
            plan
        };
        // the user's own playlist, never written by this app
        fs::write(dest.join("Mine.m3u8"), "#EXTM3U\n").unwrap();

        write_playlist_files(&config, &plan_of(&["Mix.m3u8", "Gym.m3u8"], true));
        assert!(dest.join("Mix.m3u8").is_file() && dest.join("Gym.m3u8").is_file());
        assert!(root.join("cinder_playlists/Gym.m3u8").is_file());

        // the playlist folder unreachable: nothing is removed
        write_playlist_files(&config, &plan_of(&[], false));
        assert!(dest.join("Mix.m3u8").is_file() && dest.join("Gym.m3u8").is_file());

        // Gym left out: its file and Cinder copy go, the others stay
        write_playlist_files(&config, &plan_of(&["Mix.m3u8"], true));
        assert!(dest.join("Mix.m3u8").is_file());
        assert!(
            !dest.join("Gym.m3u8").exists() && !root.join("cinder_playlists/Gym.m3u8").exists()
        );
        assert!(
            dest.join("Mine.m3u8").is_file(),
            "a playlist this app did not write is kept"
        );
    }

    #[test]
    fn stock_playlist_is_relative_m3u_without_cinder_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("Mix.m3u8"), "old").unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut plan = LibraryPlan::default();
        plan.playlist
            .insert("Mix.m3u8".into(), vec!["Artist/Album/01.flac".into()]);
        plan.playlist_drive
            .insert("Mix.m3u8".into(), dest_s.clone());
        let config = test_config(&dest_s, crate::walkman::KIND_STOCK);
        write_playlist_files(&config, &plan);
        let body = fs::read_to_string(dest.join("Mix.m3u")).unwrap();
        assert!(body.contains("Artist/Album/01.flac"), "{body}");
        assert!(!body.contains("/MUSIC/"), "{body}");
        assert!(!dest.join("Mix.m3u8").exists());
        assert!(!tmp.path().join("cinder_playlists").exists());
    }

    #[test]
    fn unkeyed_size_match_skips_despite_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let rel = "Keep/a.flac";
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![FileEntry {
                rel_path: rel.into(),
                size: 10,
                mtime: 1.0,
                content_key: String::new(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(rel), (10, 99_999.0));
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&test_config(&dest_s, "stock"), &plan, &scans);
        assert!(jobs.is_empty(), "{jobs:?}");
    }

    #[test]
    fn differing_content_keys_recopy_when_size_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let rel = "Keep/a.flac";
        let fold = storage::fold_rel(rel);
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![FileEntry {
                rel_path: rel.into(),
                size: 10,
                mtime: 1.0,
                content_key: "flac-new".into(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files.insert(fold.clone(), (10, 1.0));
        scan.content_keys.insert(fold, "flac-old".into());
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&test_config(&dest_s, "stock"), &plan, &scans);
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0].op, CopyOp::Replace);
    }

    #[test]
    fn rebuild_ipod_database_uses_music_already_on_the_ipod() {
        use crate::ipod::tests::{db_track_ids, fixture_ipod, wav};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        // music in iPod_Control/Music; the profile still names the old <volume>/Music
        std::fs::create_dir_all(root.join("iPod_Control/Music/Artist/Album")).unwrap();
        std::fs::write(
            root.join("iPod_Control/Music/Artist/Album/01 One.wav"),
            wav(44_100, 16, 200),
        )
        .unwrap();
        let saved = root.join("Music").to_string_lossy().into_owned();
        let music = root
            .join("iPod_Control/Music")
            .to_string_lossy()
            .into_owned();

        let walkman = rebuild_ipod_database(&test_config(&saved, "cinder"), &mut |_, _, _| {});
        assert_eq!(walkman.failed, 1, "only for an iPod: {:?}", walkman.logs);

        let mut config = test_config(&saved, walkman::KIND_IPOD);
        config.settings.active_profile_mut().sd_drive = "/nonexistent/sd".into();
        config.settings.active_profile_mut().dest = "sd".into();
        // as paths: Windows takes either separator
        assert_eq!(
            Path::new(&config.dest_drive()),
            Path::new(&music),
            "an iPod has no SD card"
        );
        let result = rebuild_ipod_database(&config, &mut |_, _, _| {});
        assert_eq!(result.failed, 0, "{:?}", result.logs);
        assert_eq!(
            db_track_ids(root),
            vec![(
                1000,
                format!(
                    ":iPod_Control:Music:{}",
                    crate::ipod::short_path("Artist/Album/01 One.wav")
                )
                .replace('/', ":")
            )]
        );
        // the long path was moved to its short name, not copied
        assert!(!root
            .join("iPod_Control/Music/Artist/Album/01 One.wav")
            .exists());

        let unplugged = test_config(&root.join("gone").to_string_lossy(), walkman::KIND_IPOD);
        assert_eq!(
            rebuild_ipod_database(&unplugged, &mut |_, _, _| {}).failed,
            1
        );
    }

    #[test]
    fn ipod_scrobbler_log_at_volume_root_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("iPod_Control/Music")).unwrap();
        let config = test_config(&root.join("Music").to_string_lossy(), walkman::KIND_IPOD);
        assert!(list_scrobble_files(&config).is_empty());
        assert!(missing_scrobble_message(&config).contains("Playback Log"));

        std::fs::write(
            root.join(".scrobbler.log"),
            "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/RepriseOS\n\
             Queen\tOpera\tNight\t1\t200\tL\t1700000000\n\
             Queen\tOpera\tSkip\t2\t200\tS\t1700000300\n",
        )
        .unwrap();
        let files = list_scrobble_files(&config);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(
            std::path::Path::new(&files[0].path),
            root.join(".scrobbler.log")
        );
        assert_eq!(files[0].pending, 1);
    }
}
