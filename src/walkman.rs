//! Volume detection, live disk budgets, and persisted sync settings.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::musicos::player::Route;
use crate::musicos::Storage;
use crate::paths;
use crate::player::PlayerKind;
#[cfg(target_os = "macos")]
use crate::storage::volume::DiskInfo;
#[cfg(any(target_os = "macos", test))]
use crate::storage::volume::DRIVE_FIXED;
use crate::storage::volume::{
    child_named, drive_root_of, get_volume_label, get_volume_serial, ipod_music_volume,
    volume_label_for, volume_root, DRIVE_REMOVABLE,
};
use crate::storage::{self, Scheme};

pub const HEADROOM_BYTES: u64 = 512 * 1024 * 1024;
pub const COPY_SPACE_RESERVE_BYTES: u64 = 64 * 1024 * 1024;
pub const DEST_INTERNAL: &str = "internal";
pub const DEST_SD: &str = "sd";
pub const DEST_AUTO: &str = "auto";
pub const PENDING_DEVICE_ID: &str = "pending";

const CINDER_MARKERS: &[&str] = &[
    "cinder_loved.tsv",
    "cinder_liked.conf",
    "cinder_liked_import.tsv",
    "listen_sources.conf",
    "OMGAUDIO",
];
const STOCK_MARKERS: &[&str] = &["DevIcon.fil", "DevLogo.fil"];
const IPOD_MARKERS: &[&str] = &["iPod_Control"];
/// Files that identify a Sony volume. `.scrobbler.log` is not one of them: a
/// WM1A recorder must not be classified as Cinder.
const DETECT_MARKERS: &[&str] = &[
    "cinder_loved.tsv",
    "cinder_liked.conf",
    "cinder_liked_import.tsv",
    "listen_sources.conf",
    "OMGAUDIO",
    "default-capability.xml",
    "DevIcon.fil",
    "DevLogo.fil",
    "iPod_Control",
];
const SD_LABELS: &[&str] = &["32 GB", "SD", "SD CARD", "SD_CARD"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceProfile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub internal_serial: String,
    #[serde(default)]
    pub sd_serial: String,
    #[serde(default)]
    pub internal_drive: String,
    #[serde(default)]
    pub sd_drive: String,
    #[serde(default = "default_dest")]
    pub dest: String,
    #[serde(default)]
    pub device_kind: PlayerKind,
    /// Model the player last reported (`NW-ZX300`), shown on the Devices
    /// screen while it is unplugged. Empty until it has been seen.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default)]
    pub internal_max_gb: f64,
    #[serde(default)]
    pub sd_max_gb: f64,
    /// iPod only: `stock` (MP3/AAC/ALAC/16-bit WAV) or `repriseos`
    /// (also Opus/Vorbis/FLAC/hi-res WAV in the Apple menus).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ipod_firmware: String,
    /// iPod only: FireWire GUID override (16 hex digits) when SysInfo lacks it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ipod_guid: String,
    /// iPod only: write album artwork (ArtworkDB). Set `false` to skip it.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub ipod_artwork: bool,
    /// iPod only: show ListenBrainz play counts on the iPod (each track gets the
    /// larger of its own count and ListenBrainz's). Set `false` to skip it.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub ipod_listenbrainz_plays: bool,
    /// iPod only: On-The-Go as a like button. Tracks added to On-The-Go are
    /// rated 5 stars (liked) on the next sync and On-The-Go is cleared.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ipod_on_the_go_likes: bool,
    /// iPod only: list artists by album artist, so 'X feat. Y' tracks show
    /// under X with '(feat. Y)' in the title. Set `false` to list track artists.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub ipod_album_artists: bool,
    /// iPod only, 1st to 3rd generation: list the podcasts iTunes put there by
    /// show too, as playlists and under Composers.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ipod_podcasts_by_show: bool,
    /// Sync a random sample of albums totalling this many GB instead of the
    /// whole library (0 = whole library).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub sample_gb: f64,
    /// Fixes which albums the sample holds; 0 derives one from the player id.
    /// Change it to draw a different sample.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub sample_seed: u64,
    /// Never remove or move files on the player: a sync only adds and updates.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_existing: bool,
    /// Sync even when this player's folder is on the drive the library is on.
    /// See `target::Guard`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_same_volume: bool,
    /// What goes on this player: the whole library (default) or chosen
    /// artists, albums, tracks and playlists. See `selection.rs`.
    #[serde(
        default,
        skip_serializing_if = "crate::selection::Selection::is_default"
    )]
    pub selection: crate::selection::Selection,
    /// Which podcast episodes go on this player. See `podcast/rules.rs`.
    #[serde(
        default,
        skip_serializing_if = "crate::podcast::rules::PodcastSelection::is_default"
    )]
    pub podcasts: crate::podcast::rules::PodcastSelection,
    /// Zune: lossless music goes on as WMA Lossless instead of AAC 256k.
    #[serde(default, skip_serializing_if = "is_false")]
    pub zune_lossless: bool,
    /// Paired over Wi-Fi: the serial musicOS gives, which no cable shows.
    /// Its token is with the credentials. See `musicos::saved`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wifi_serial: String,
    /// Where it was last found on Wi-Fi: a first guess, never proof of who it is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wifi_address: String,
}

fn is_true(v: &bool) -> bool {
    *v
}
fn is_false(v: &bool) -> bool {
    !*v
}
fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}
fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn default_dest() -> String {
    DEST_AUTO.to_string()
}
impl Default for DeviceProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            internal_serial: String::new(),
            sd_serial: String::new(),
            internal_drive: String::new(),
            sd_drive: String::new(),
            dest: DEST_AUTO.to_string(),
            device_kind: PlayerKind::Cinder,
            model: String::new(),
            internal_max_gb: 0.0,
            sd_max_gb: 0.0,
            ipod_firmware: String::new(),
            ipod_guid: String::new(),
            ipod_artwork: true,
            ipod_listenbrainz_plays: true,
            ipod_on_the_go_likes: false,
            ipod_album_artists: true,
            sample_gb: 0.0,
            sample_seed: 0,
            keep_existing: false,
            allow_same_volume: false,
            selection: crate::selection::Selection::default(),
            podcasts: Default::default(),
            ipod_podcasts_by_show: false,
            zune_lossless: false,
            wifi_serial: String::new(),
            wifi_address: String::new(),
        }
    }
}

impl DeviceProfile {
    pub fn primary_serial(&self) -> &str {
        if !self.internal_serial.is_empty() {
            &self.internal_serial
        } else {
            &self.sd_serial
        }
    }

    pub fn matches(&self, internal_serial: &str, sd_serial: &str) -> bool {
        let live: Vec<&str> = [internal_serial, sd_serial]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        if live.is_empty() {
            return false;
        }
        live.iter().any(|s| {
            (!self.internal_serial.is_empty() && self.internal_serial == *s)
                || (!self.sd_serial.is_empty() && self.sd_serial == *s)
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncSettings {
    /// Empty until it is set in Settings.
    #[serde(default)]
    pub source_dir: String,
    /// More folders of the same library, after `source_dir` (`library`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_source_dirs: Vec<String>,
    #[serde(default)]
    pub playlist_dir: String,
    #[serde(default)]
    pub excluded_albums: String,
    #[serde(default = "default_workers")]
    pub copy_workers: u32,
    #[serde(default = "default_true")]
    pub auto_detect_drives: bool,
    #[serde(default)]
    pub active_device: String,
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceProfile>,
    /// What **Sync library** does besides copying music, one switch per
    /// service. A service that is not set up is skipped either way.
    #[serde(default, skip_serializing_if = "SyncSteps::is_default")]
    pub sync_steps: SyncSteps,
    /// MTPZ key file for Zunes; empty = `~/.mtpz-data`. See `zune::keys`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zune_key_file: String,
    /// ffmpeg for converting music for a Zune; empty = find one. See
    /// `zune::convert`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zune_ffmpeg: String,
    /// The most GB of converted music to keep for other syncs and Zunes; 0
    /// keeps none. Shared by every Zune.
    #[serde(default = "default_keep_gb", skip_serializing_if = "is_default_keep")]
    pub zune_keep_gb: f64,
    /// Look for a new version of the app when it opens. See `update`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub update_check: bool,
    /// Why (part of) the saved file could not be read; empty when it could.
    /// Nothing is synced, or saved over it, until it is fixed.
    #[serde(skip)]
    pub problem: String,
    /// What the last look for players has to tell the user: a saved folder
    /// dropped, or drives that may be the SD card. Shown once.
    #[serde(skip)]
    pub notices: Vec<String>,
    /// Whether the active player was found on Wi-Fi, when it was last looked for
    /// (`AppConfig::refresh_drives`). True for this run of the app only.
    #[serde(skip)]
    pub over_wifi: OverWifi,
}

/// How a paired Walkman that is not plugged in was reached.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum OverWifi {
    /// It is plugged in, not paired, or was not looked for yet.
    #[default]
    Unasked,
    Here(Route),
    /// The one with this serial could not be reached: why.
    Away {
        serial: String,
        why: String,
    },
}

/// Sync's per-service switches (Settings ▸ Sync).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SyncSteps {
    /// Likes: device ⇄ ListenBrainz ⇄ MusicBee.
    #[serde(default = "default_true")]
    pub likes: bool,
    /// iPod: pull Navidrome playlists.
    #[serde(default = "default_true")]
    pub navidrome: bool,
    /// iPod: pull AudioMuse mixes (off by default: Playlists pulls them).
    #[serde(default)]
    pub audiomuse: bool,
    /// Zune HD: download pictures for artists the library has none for.
    #[serde(default = "default_true")]
    pub artist_pictures: bool,
    /// Podcasts: check the feeds of the podcasts on the player first.
    #[serde(default = "default_true")]
    pub podcast_feeds: bool,
}

impl Default for SyncSteps {
    fn default() -> Self {
        Self {
            likes: true,
            navidrome: true,
            audiomuse: false,
            artist_pictures: true,
            podcast_feeds: true,
        }
    }
}

impl SyncSteps {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn default_workers() -> u32 {
    1
}
fn default_true() -> bool {
    true
}
fn default_keep_gb() -> f64 {
    crate::zune::convert::KEEP_GB
}
fn is_default_keep(gb: &f64) -> bool {
    *gb == default_keep_gb()
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            source_dir: String::new(),
            extra_source_dirs: Vec::new(),
            playlist_dir: String::new(),
            excluded_albums: String::new(),
            copy_workers: 1,
            auto_detect_drives: true,
            active_device: String::new(),
            devices: BTreeMap::new(),
            sync_steps: SyncSteps::default(),
            zune_key_file: String::new(),
            zune_ffmpeg: String::new(),
            zune_keep_gb: default_keep_gb(),
            update_check: true,
            problem: String::new(),
            notices: Vec::new(),
            over_wifi: OverWifi::Unasked,
        }
    }
}

/// `sync.json` as saved, or what can be read of it and why the rest cannot.
/// A missing file is an empty one.
fn read_settings(path: &Path) -> Result<serde_json::Value, (serde_json::Value, String)> {
    let empty = || serde_json::json!({});
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty()),
        Err(e) => return Err((empty(), format!("{}: {e}", path.display()))),
    };
    // Notepad may start a file with a byte order mark
    let data: serde_json::Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(data) => data,
        Err(e) => {
            let why = format!(
                "{} is damaged (line {}): fix or delete it",
                path.display(),
                e.line()
            );
            return Err((empty(), why));
        }
    };
    let bad = |what: &str| format!("{}: cannot read {what}. Fix it by hand", path.display());
    let problem = if !data.is_object() {
        Some(bad("the settings"))
    } else if let Some(key) = [
        "source_dir",
        "playlist_dir",
        "excluded_albums",
        "active_device",
    ]
    .into_iter()
    .find(|k| data.get(*k).is_some_and(|v| !v.is_string()))
    {
        Some(bad(key))
    } else if data.get("extra_source_dirs").is_some_and(|v| {
        // a folder missed would look like music taken out of the library
        !v.as_array()
            .is_some_and(|l| l.iter().all(|f| f.is_string()))
    }) {
        Some(bad("extra_source_dirs"))
    } else if data
        .get("sync_steps")
        .is_some_and(|v| serde_json::from_value::<SyncSteps>(v.clone()).is_err())
    {
        Some(bad("sync_steps"))
    } else {
        match data.get("devices") {
            // the oldest files hold one player, not in a list
            None => data
                .get("device_kind")
                .filter(|v| serde_json::from_value::<PlayerKind>((*v).clone()).is_err())
                .map(|_| bad("device_kind")),
            Some(serde_json::Value::Object(map)) => map
                .iter()
                .find(|(_, v)| serde_json::from_value::<DeviceProfile>((*v).clone()).is_err())
                .map(|(key, _)| bad(&format!("the player {key}"))),
            Some(_) => Some(bad("devices")),
        }
    };
    match problem {
        Some(problem) => Err((data, problem)),
        None => Ok(data),
    }
}

/// A library or playlist folder as typed: the path to save, and whether it is
/// there now. A network or removable drive may be away; anything else must
/// exist. Never a folder on the player (`players`: its music folders), nor one
/// that holds it: a sync would read what it writes.
pub fn check_folder(typed: &str, players: &[String]) -> Result<(String, bool), String> {
    let typed = typed.trim();
    let typed = ['"', '\'']
        .iter()
        .find_map(|q| typed.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(typed);
    let path = match typed
        .strip_prefix("~/")
        .and_then(|r| Some((r, dirs::home_dir()?)))
    {
        Some((rest, home)) => home.join(rest).to_string_lossy().into_owned(),
        None => typed.to_string(),
    };
    // a folder dragged into a terminal comes with its spaces escaped
    let plain = unescaped(&path);
    let path = match cfg!(unix) && !Path::new(&path).exists() && Path::new(&plain).is_dir() {
        true => plain,
        false => path,
    };
    let share = path.starts_with("\\\\");
    if !share && !Path::new(&path).is_absolute() {
        return Err("type the whole path of the folder".into());
    }
    let found = resolve_library_path(&path);
    let real = |p: &str| fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    let folder = real(&found);
    for music in players
        .iter()
        .filter(|m| !m.is_empty() && !storage::is_remote(m))
    {
        let volume = volume_root(music);
        let on_player = folder.starts_with(real(music))
            || (volume != "/" && !volume.is_empty() && folder.starts_with(real(&volume)));
        if on_player || real(music).starts_with(&folder) {
            return Err(
                "that folder is on the player, or holds it: choose the one on your computer".into(),
            );
        }
    }
    match fs::metadata(&found) {
        Ok(m) if !m.is_dir() => Err("that is a file, not a folder".into()),
        Ok(_) => match fs::read_dir(&found) {
            Ok(_) => Ok((path, true)),
            Err(e) => Err(format!("that folder cannot be read: {e}")),
        },
        Err(_) if share || may_be_away(Path::new(&path)) => Ok((path, false)),
        Err(_) => Err(format!("there is no folder {path}")),
    }
}

/// `My\ Music` as a shell reads it.
fn unescaped(path: &str) -> String {
    let mut out = String::new();
    let mut chars = path.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

/// On a drive that is not mounted now?
fn may_be_away(path: &Path) -> bool {
    if cfg!(windows) {
        return path.ancestors().last().is_some_and(|root| !root.exists());
    }
    ["/Volumes", "/media", "/mnt", "/run/media"]
        .iter()
        .any(|at| path.starts_with(at) && path != Path::new(at))
}

impl SyncSettings {
    pub fn load() -> Self {
        Self::load_from(&paths::settings_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let mut settings = SyncSettings::default();
        let data = read_settings(path).unwrap_or_else(|(data, problem)| {
            settings.problem = problem;
            data
        });
        if let Some(s) = data.get("source_dir").and_then(|v| v.as_str()) {
            settings.source_dir = s.to_string();
        }
        if let Some(list) = data.get("extra_source_dirs").and_then(|v| v.as_array()) {
            let folders = list.iter().filter_map(|v| v.as_str());
            let folders = folders.filter(|f| !f.trim().is_empty());
            settings.extra_source_dirs = folders.map(str::to_string).collect();
        }
        if let Some(s) = data.get("playlist_dir").and_then(|v| v.as_str()) {
            settings.playlist_dir = s.to_string();
        }
        if let Some(s) = data.get("excluded_albums").and_then(|v| v.as_str()) {
            settings.excluded_albums = s.to_string();
        }
        if let Some(n) = data.get("copy_workers").and_then(|v| v.as_u64()) {
            settings.copy_workers = n.max(1) as u32;
        }
        if let Some(b) = data.get("auto_detect_drives").and_then(|v| v.as_bool()) {
            settings.auto_detect_drives = b;
        }
        if let Some(s) = data.get("active_device").and_then(|v| v.as_str()) {
            settings.active_device = s.to_string();
        }
        if let Some(s) = data.get("zune_key_file").and_then(|v| v.as_str()) {
            settings.zune_key_file = s.to_string();
        }
        if let Some(s) = data.get("zune_ffmpeg").and_then(|v| v.as_str()) {
            settings.zune_ffmpeg = s.to_string();
        }
        let keep = data.get("zune_keep_gb").and_then(|v| v.as_f64());
        if let Some(gb) = keep.filter(|gb| *gb >= 0.0) {
            settings.zune_keep_gb = gb;
        }
        if let Some(b) = data.get("update_check").and_then(|v| v.as_bool()) {
            settings.update_check = b;
        }
        // A missing switch keeps its default, so an older file still loads.
        if let Some(steps) = data.get("sync_steps").filter(|v| v.is_object()) {
            if let Ok(steps) = serde_json::from_value::<SyncSteps>(steps.clone()) {
                settings.sync_steps = steps;
            }
        }
        if let Some(map) = data.get("devices").and_then(|v| v.as_object()) {
            if !map.is_empty() {
                for (key, value) in map {
                    if let Ok(profile) = serde_json::from_value::<DeviceProfile>(value.clone()) {
                        settings.devices.insert(key.clone(), profile);
                    }
                }
            }
        }
        if settings.devices.is_empty() {
            settings.migrate_flat(&data);
        }
        settings.normalize();
        settings
    }

    fn migrate_flat(&mut self, data: &serde_json::Value) {
        let internal = data
            .get("internal_drive")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let sd = data
            .get("sd_drive")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let (internal_serial, sd_serial) = live_serials(&internal, &sd);
        let key = if !internal_serial.is_empty() {
            internal_serial.clone()
        } else if !sd_serial.is_empty() {
            sd_serial.clone()
        } else {
            PENDING_DEVICE_ID.to_string()
        };
        self.devices.insert(
            key.clone(),
            DeviceProfile {
                name: default_device_name(&internal, &sd, &[]),
                internal_serial,
                sd_serial,
                internal_drive: internal,
                sd_drive: sd,
                dest: data
                    .get("dest")
                    .and_then(|v| v.as_str())
                    .unwrap_or(DEST_AUTO)
                    .to_string(),
                device_kind: data
                    .get("device_kind")
                    .and_then(|v| v.as_str())
                    .and_then(PlayerKind::from_name)
                    .unwrap_or_default(),
                internal_max_gb: data
                    .get("internal_max_gb")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0),
                sd_max_gb: data
                    .get("sd_max_gb")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0),
                ..Default::default()
            },
        );
        self.active_device = key;
    }

    fn normalize(&mut self) {
        self.copy_workers = self.copy_workers.max(1);
        if !self.active_device.is_empty() && !self.devices.contains_key(&self.active_device) {
            if let Some(first) = self.devices.keys().next().cloned() {
                self.active_device = first;
            }
        }
        if self.active_device.is_empty() {
            if let Some(first) = self.devices.keys().next().cloned() {
                self.active_device = first;
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&paths::settings_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        // what cannot be read would be lost
        if let Err((_, problem)) = read_settings(path) {
            return Err(std::io::Error::other(problem));
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::private_file::write(path, (text + "\n").as_bytes())
    }

    /// The most bytes of converted music to keep.
    pub fn zune_keep(&self) -> u64 {
        (self.zune_keep_gb * 1024.0 * 1024.0 * 1024.0) as u64
    }

    pub fn active_profile(&self) -> Option<&DeviceProfile> {
        self.devices.get(&self.active_device)
    }

    pub fn active_profile_mut(&mut self) -> &mut DeviceProfile {
        if !self.devices.contains_key(&self.active_device) {
            let key = if self.active_device.is_empty() {
                PENDING_DEVICE_ID.to_string()
            } else {
                self.active_device.clone()
            };
            self.devices.insert(
                key.clone(),
                DeviceProfile {
                    name: "Walkman".into(),
                    ..DeviceProfile::default()
                },
            );
            self.active_device = key;
        }
        self.devices.get_mut(&self.active_device).unwrap()
    }

    /// The way to the active player, when that is Wi-Fi.
    pub fn wifi_route(&self) -> Option<&Route> {
        let player = self.active_profile()?;
        match &self.over_wifi {
            OverWifi::Here(route) if route.serial == player.wifi_serial => Some(route),
            OverWifi::Here(_) | OverWifi::Away { .. } | OverWifi::Unasked => None,
        }
    }
    /// Why the active player was not reached over Wi-Fi.
    pub fn wifi_trouble(&self) -> Option<&str> {
        let player = self.active_profile()?;
        match &self.over_wifi {
            OverWifi::Away { serial, why } if *serial == player.wifi_serial => Some(why),
            OverWifi::Here(_) | OverWifi::Away { .. } | OverWifi::Unasked => None,
        }
    }

    pub fn internal_drive(&self) -> String {
        if let Some(route) = self.wifi_route() {
            return route.folder(Storage::Internal);
        }
        match self.active_profile() {
            Some(p) if p.device_kind == PlayerKind::Ipod => {
                ipod_music_path_for(&p.internal_drive, &p.ipod_firmware)
            }
            Some(p) => p.internal_drive.clone(),
            None => String::new(),
        }
    }
    /// Empty on an iPod or Zune: no card slot, so a second volume is never its SD.
    pub fn sd_drive(&self) -> String {
        if let Some(route) = self.wifi_route() {
            return route.folder(Storage::Sd);
        }
        self.active_profile()
            .filter(|p| !p.device_kind.single_volume())
            .map(|p| p.sd_drive.clone())
            .unwrap_or_default()
    }
    /// Always internal on an iPod or Zune (no SD card).
    pub fn dest(&self) -> String {
        match self.active_profile() {
            Some(p) if p.device_kind.single_volume() => DEST_INTERNAL.into(),
            Some(p) => p.dest.clone(),
            None => DEST_AUTO.into(),
        }
    }
    pub fn has_sd_slot(&self) -> bool {
        !self.device_kind().single_volume()
    }
    /// iPod only: the firmware the active iPod runs, from `ipod_firmware`
    /// or, when that is empty/"auto", from its files. None for other players.
    pub fn ipod_firmware(&self) -> Option<crate::ipod::Firmware> {
        let p = self
            .active_profile()
            .filter(|p| p.device_kind == PlayerKind::Ipod)?;
        Some(ipod_firmware_for(&p.internal_drive, &p.ipod_firmware))
    }
    pub fn device_kind(&self) -> PlayerKind {
        self.active_profile()
            .map(|p| p.device_kind)
            .unwrap_or_default()
    }
    pub fn device_name(&self) -> String {
        self.active_profile()
            .map(|p| p.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "walkman".into())
    }
    pub fn other_device_names(&self) -> Vec<String> {
        self.devices
            .iter()
            .filter(|(k, _)| *k != &self.active_device)
            .map(|(k, p)| {
                if p.name.is_empty() {
                    k.clone()
                } else {
                    p.name.clone()
                }
            })
            .collect()
    }
}

pub fn resolve_library_path(path: &str) -> String {
    // asks the disk only about the one kind of path it could change: the
    // library can be on a share, and every screen wants to know where it is
    let folded = path.replace('/', "\\");
    if cfg!(windows) || !folded.starts_with("\\\\") {
        return path.to_string();
    }
    storage::asks_a_drive(path);
    if Path::new(path).is_dir() || Path::new(path).is_file() {
        return path.to_string();
    }
    let parts: Vec<&str> = folded.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return path.to_string();
    }
    let share = parts[1];
    let rest = &parts[2..];
    let mut candidates = vec![
        PathBuf::from("/Volumes").join(share),
        PathBuf::from("/Volumes")
            .join(share)
            .join(rest.iter().collect::<PathBuf>()),
    ];
    candidates.push(PathBuf::from("/Volumes").join(parts[0]).join(share));
    for c in candidates {
        if c.is_dir() {
            return c.to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

pub fn music_folder_names(android: bool) -> &'static [&'static str] {
    if android {
        &["Music", "MUSIC"]
    } else {
        &["MUSIC", "Music"]
    }
}

pub fn resolve_music_path(drive_root: &str, android: bool) -> String {
    let names = music_folder_names(android);
    if drive_root.starts_with("adb://") || drive_root.starts_with("mtp://") {
        let folded = drive_root.replace('\\', "/");
        let leaf = folded.rsplit('/').next().unwrap_or("");
        if leaf.eq_ignore_ascii_case("music") {
            return drive_root.trim_end_matches(['/', '\\']).to_string();
        }
        for name in names {
            let c = storage::join(drive_root, &[name]);
            if storage::isdir(&c) {
                return c;
            }
        }
        return storage::join(drive_root, &[names[0]]);
    }
    if let Some(music) = ipod_music_dir(Path::new(drive_root)) {
        return music.to_string_lossy().into_owned();
    }
    for name in names {
        let c = Path::new(drive_root).join(name);
        if c.is_dir() {
            return c.to_string_lossy().into_owned();
        }
    }
    Path::new(drive_root)
        .join(names[0])
        .to_string_lossy()
        .into_owned()
}

/// `iPod_Control/Music` on an iPod volume. Apple's firmware (and RepriseOS)
/// plays only files there; Rockbox plays them too.
pub fn ipod_music_dir(drive_root: &Path) -> Option<PathBuf> {
    let control = child_named(drive_root, "iPod_Control")?;
    Some(child_named(&control, "Music").unwrap_or_else(|| control.join("Music")))
}

/// An iPod's music folder: a saved `<volume>/Music` (where Rockbox-era
/// versions synced) moves to `<volume>/iPod_Control/Music`.
pub fn ipod_music_path(saved: &str) -> String {
    let path = Path::new(saved.trim_end_matches(['/', '\\']));
    if storage::is_remote(saved) || ipod_music_volume(path).is_some() {
        return saved.to_string();
    }
    let leaf = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let root = if leaf.eq_ignore_ascii_case("music") {
        path.parent()
    } else {
        Some(path)
    };
    root.and_then(ipod_music_dir)
        .map(|m| m.to_string_lossy().into_owned())
        .unwrap_or_else(|| saved.to_string())
}

/// The volume root of a saved iPod path: `<root>/iPod_Control/Music`,
/// `<root>/Music` or `<root>` itself.
pub fn ipod_volume_of(saved: &str) -> PathBuf {
    let path = Path::new(saved.trim_end_matches(['/', '\\']));
    if let Some(root) = ipod_music_volume(path) {
        return root.to_path_buf();
    }
    let leaf = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    match path.parent() {
        Some(parent) if leaf.eq_ignore_ascii_case("music") => parent.to_path_buf(),
        _ => path.to_path_buf(),
    }
}

/// The firmware of the iPod saved at `saved`: `setting` when it names one,
/// else what the mounted iPod's files say; None when neither tells.
pub fn ipod_firmware_known(saved: &str, setting: &str) -> Option<crate::ipod::Firmware> {
    if let Some(fw) = crate::ipod::Firmware::parse_setting(setting) {
        return Some(fw);
    }
    if saved.trim().is_empty() || storage::is_remote(saved) {
        return None;
    }
    storage::asks_a_drive(saved);
    let root = ipod_volume_of(saved);
    root.is_dir()
        .then(|| crate::ipod::device::detect_firmware(&root))
}

/// Whether the iPod saved at `saved` is of the 1st to 3rd generation, whose
/// software has no Podcasts menu; None while it isn't mounted.
pub fn ipod_is_early(saved: &str) -> Option<bool> {
    if saved.trim().is_empty() || storage::is_remote(saved) {
        return None;
    }
    let root = ipod_volume_of(saved);
    root.is_dir().then(|| crate::ipod::device::is_early(&root))
}

/// `ipod_firmware_known`, taking Apple's firmware when nothing tells.
pub fn ipod_firmware_for(saved: &str, setting: &str) -> crate::ipod::Firmware {
    ipod_firmware_known(saved, setting).unwrap_or(crate::ipod::Firmware::Stock)
}

/// An iPod's music folder for its firmware: `<root>/Music` on RockWheel
/// (it lists `iPod_Control/Music` only from an iTunesDB), else
/// `<root>/iPod_Control/Music` (see `ipod_music_path`).
pub fn ipod_music_path_for(saved: &str, setting: &str) -> String {
    if saved.trim().is_empty() || storage::is_remote(saved) {
        return saved.to_string();
    }
    if ipod_firmware_for(saved, setting) != crate::ipod::Firmware::RockWheel {
        return ipod_music_path(saved);
    }
    let root = ipod_volume_of(saved);
    child_named(&root, "Music")
        .unwrap_or_else(|| root.join("Music"))
        .to_string_lossy()
        .into_owned()
}

pub fn has_music_folder(drive_root: &str) -> bool {
    Path::new(drive_root).join("MUSIC").is_dir() || Path::new(drive_root).join("Music").is_dir()
}

pub fn has_walkman_marker(path: &str) -> bool {
    has_named_marker(path, DETECT_MARKERS)
}

fn has_named_marker(path: &str, names: &[&str]) -> bool {
    if path.is_empty() {
        return false;
    }
    for dir in marker_dirs(path) {
        for name in names {
            if storage::exists(&storage::join(&dir, &[name])) {
                return true;
            }
        }
    }
    false
}

pub fn stock_m3u_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".m3u8") {
        return format!("{}.m3u", &name[..name.len() - 5]);
    }
    if lower.ends_with(".m3u") {
        name.to_string()
    } else {
        format!("{name}.m3u")
    }
}

fn marker_dirs(path: &str) -> Vec<String> {
    let mut dirs = vec![path.to_string()];
    let leaf = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if let Some(root) = ipod_music_volume(Path::new(path)) {
        dirs.push(root.to_string_lossy().into_owned());
    } else if leaf.eq_ignore_ascii_case("music") {
        let parent = storage::parent(path);
        if !parent.is_empty() && storage::fold_path(&parent) != storage::fold_path(path) {
            dirs.push(parent);
        }
    }
    dirs
}

fn volume_present(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    storage::isdir(path) || marker_dirs(path).iter().any(|dir| storage::isdir(dir))
}

/// Kind from files on a mounted volume. The volume label and the path
/// (`D:\`, `adb://`, `mtp://`) are not evidence.
pub fn evident_device_kind(internal_root: &str, sd_root: &str) -> Option<PlayerKind> {
    // A Zune is known by its USB id, which `zune://` paths come from.
    if crate::zune::device::is_zune_path(internal_root) {
        return crate::zune::device::present(internal_root).then_some(PlayerKind::Zune);
    }
    let mounted: Vec<&str> = [internal_root, sd_root]
        .into_iter()
        .filter(|path| volume_present(path))
        .collect();
    if mounted.is_empty() {
        return None;
    }
    if mounted
        .iter()
        .any(|path| has_named_marker(path, CINDER_MARKERS))
    {
        Some(PlayerKind::Cinder)
    } else if mounted
        .iter()
        .any(|path| has_named_marker(path, IPOD_MARKERS))
    {
        Some(PlayerKind::Ipod)
    } else if mounted
        .iter()
        .any(|path| has_named_marker(path, STOCK_MARKERS))
    {
        Some(PlayerKind::Stock)
    } else {
        Some(PlayerKind::Android)
    }
}

pub fn infer_device_kind(internal_root: &str, sd_root: &str) -> PlayerKind {
    evident_device_kind(internal_root, sd_root).unwrap_or(PlayerKind::Cinder)
}

#[derive(Clone, Debug)]
pub struct VolumeCandidate {
    pub root: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
    /// `DRIVE_REMOVABLE` for media that comes out, as an SD card does; an
    /// external hard disk or SSD is not, though it can be unplugged.
    pub drive_type: u32,
    /// `(USB device, logical unit)` the volume sits on, when the OS says.
    /// A Walkman shows its internal storage and SD card as two units of one
    /// USB device; this is what ties them together.
    pub physical: Option<(String, u32)>,
}

/// Every mounted volume that could be a player or its SD card.
pub fn mounted_volumes() -> Vec<VolumeCandidate> {
    #[cfg(windows)]
    {
        collect_windows()
    }
    #[cfg(target_os = "macos")]
    {
        collect_macos()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn collect_windows() -> Vec<VolumeCandidate> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let mask = unsafe { GetLogicalDrives() };
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let system_root = if system.ends_with(':') {
        format!("{system}\\")
    } else {
        system
    };
    let mut found = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let drive = format!("{letter}:\\");
        if storage::fold_path(&drive) == storage::fold_path(&system_root) {
            continue;
        }
        let Some((total, free)) = storage::disk_usage(&drive) else {
            continue;
        };
        let wide: Vec<u16> = drive.encode_utf16().chain(Some(0)).collect();
        let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if matches!(drive_type, 1 | 4 | 5 | 6) {
            continue;
        }
        found.push(VolumeCandidate {
            root: drive.clone(),
            label: get_volume_label(&drive),
            total,
            free,
            drive_type,
            physical: None,
        });
    }
    found
}

#[cfg(target_os = "macos")]
fn collect_macos() -> Vec<VolumeCandidate> {
    use std::os::unix::fs::MetadataExt;
    let volumes = Path::new("/Volumes");
    if !volumes.is_dir() {
        return Vec::new();
    }
    let boot_dev = fs::metadata("/").map(|m| m.dev()).unwrap_or(u64::MAX);
    let mut usb: Option<std::collections::HashMap<String, (String, u32)>> = None;
    let mut found = Vec::new();
    let Ok(read) = fs::read_dir(volumes) else {
        return found;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.dev() == boot_dev {
            continue;
        }
        let root = path.to_string_lossy().into_owned();
        // A network share (an SMB music library, say) is never a player or
        // its SD card, however big it is or whatever folders it holds.
        if storage::is_network_fs(&root) {
            continue;
        }
        let Some((total, free)) = storage::disk_usage(&root) else {
            continue;
        };
        let physical = macos_bsd_name(&root).and_then(|bsd| {
            let map = usb.get_or_insert_with(macos_usb_units);
            map.get(&bsd).or_else(|| map.get(whole_disk(&bsd))).cloned()
        });
        // asked only of a volume that is not a player by its files
        let drive_type = if has_walkman_marker(&root) || DiskInfo::of(&root).removable {
            DRIVE_REMOVABLE
        } else {
            DRIVE_FIXED
        };
        found.push(VolumeCandidate {
            label: entry.file_name().to_string_lossy().into_owned(),
            root,
            total,
            free,
            drive_type,
            physical,
        });
    }
    found
}

/// What a Sony volume's `default-capability.xml` says about it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capability {
    /// `<model>`, as written (`NW-ZX300Series`).
    pub model: String,
    /// `<storage><type>CARD</type>`: the volume is the player's SD card.
    pub card: bool,
}

fn xml_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let len = text[start..].find(&format!("</{tag}>"))?;
    Some(text[start..start + len].trim())
}

/// `default-capability.xml` at the volume holding `path`, written by Sony
/// firmware (and kept by Cinder) on the internal storage and on the card.
pub fn read_capability(path: &str) -> Option<Capability> {
    if path.is_empty() || storage::is_remote(path) {
        return None;
    }
    let text = marker_dirs(path)
        .iter()
        .find_map(|dir| fs::read(Path::new(dir).join("default-capability.xml")).ok())?;
    let text = String::from_utf8_lossy(&text);
    let storage = text
        .find("<storage>")
        .map(|i| &text[i..])
        .and_then(|rest| xml_tag(rest, "type"))
        .unwrap_or("");
    Some(Capability {
        model: xml_tag(&text, "model").unwrap_or("").to_string(),
        card: storage.eq_ignore_ascii_case("CARD"),
    })
}

/// `NW-ZX300` from `NW-ZX300Series`, `zx300` (Cinder's `cinder_model`) or
/// `NW-ZX507`; empty for nothing.
pub fn normalize_model(raw: &str) -> String {
    let mut model = raw.trim().to_string();
    for suffix in ["Series", "series", "SERIES"] {
        if let Some(stripped) = model.strip_suffix(suffix) {
            model = stripped.trim_end().to_string();
        }
    }
    let model = model.to_ascii_uppercase();
    let bare = model.len() <= 8
        && model.starts_with(|c: char| c.is_ascii_alphabetic())
        && model.chars().any(|c| c.is_ascii_digit())
        && model.chars().all(|c| c.is_ascii_alphanumeric());
    if bare && !model.starts_with("NW") {
        format!("NW-{model}")
    } else {
        model
    }
}

/// The player's model, from what it reports: Sony's capability file, then
/// Cinder's `cinder_model`, then (over adb) `ro.product.model`. Empty when
/// it says nothing, rather than a guess.
pub fn device_model(internal: &str, sd: &str) -> String {
    for path in [internal, sd] {
        if path.is_empty() {
            continue;
        }
        if crate::zune::device::is_zune_path(path) {
            if let Some(m) = crate::zune::device::model(path) {
                return m.name().to_string();
            }
            continue;
        }
        if let Some(rest) = path.strip_prefix("adb://") {
            let serial = rest.split('/').next().unwrap_or("");
            if !serial.is_empty() {
                let model = normalize_model(&storage::adb_model(serial));
                if !model.is_empty() {
                    return model;
                }
            }
            continue;
        }
        if let Some(cap) = read_capability(path) {
            let model = normalize_model(&cap.model);
            if !model.is_empty() {
                return model;
            }
        }
        if storage::is_remote(path) {
            continue;
        }
        let cinder = marker_dirs(path)
            .iter()
            .find_map(|dir| fs::read_to_string(Path::new(dir).join("cinder_model")).ok());
        if let Some(text) = cinder {
            let model = normalize_model(text.lines().next().unwrap_or(""));
            if !model.is_empty() {
                return model;
            }
        }
    }
    String::new()
}

/// `disk5` for `disk5s1`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn whole_disk(bsd: &str) -> &str {
    let digits = bsd
        .strip_prefix("disk")
        .map(|rest| rest.bytes().take_while(u8::is_ascii_digit).count())
        .unwrap_or(0);
    if digits == 0 {
        bsd
    } else {
        &bsd[..4 + digits]
    }
}

/// BSD name (`disk5s1`) of the device mounted at `root`.
#[cfg(target_os = "macos")]
fn macos_bsd_name(root: &str) -> Option<String> {
    let fs = storage::macos_statfs(root)?;
    let from = unsafe { std::ffi::CStr::from_ptr(fs.f_mntfromname.as_ptr()) };
    let from = from.to_str().ok()?;
    from.strip_prefix("/dev/").map(str::to_string)
}

/// BSD name → `(USB device, logical unit)` for every disk on a USB device.
#[cfg(target_os = "macos")]
fn macos_usb_units() -> std::collections::HashMap<String, (String, u32)> {
    Command::new("ioreg")
        .args(["-w0", "-l", "-r", "-c", "IOUSBHostDevice"])
        .output()
        .map(|out| parse_ioreg_usb_units(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default()
}

/// Read `ioreg -l -r -c IOUSBHostDevice`: each `"BSD Name"` takes the
/// `locationID` of the nearest USB device above it and the
/// `"SCSI Logical Unit Number"` of the nearest unit above it.
pub fn parse_ioreg_usb_units(text: &str) -> std::collections::HashMap<String, (String, u32)> {
    struct Node {
        indent: usize,
        device: bool,
        key: Option<String>,
        lun: Option<u32>,
    }
    fn value<'a>(line: &'a str, name: &str) -> Option<&'a str> {
        let rest = &line[line.find(&format!("\"{name}\" = "))? + name.len() + 5..];
        Some(rest.trim().trim_matches('"'))
    }
    let mut map = std::collections::HashMap::new();
    let mut stack: Vec<Node> = Vec::new();
    for line in text.lines() {
        if let Some(indent) = line.find("+-o ") {
            while stack.last().is_some_and(|n| n.indent >= indent) {
                stack.pop();
            }
            stack.push(Node {
                indent,
                device: line.contains("<class IOUSBHostDevice,"),
                key: None,
                lun: None,
            });
            continue;
        }
        let Some(node) = stack.last_mut() else {
            continue;
        };
        if let Some(v) = value(line, "locationID") {
            if node.device {
                if let Ok(id) = v.parse::<u64>() {
                    node.key = Some(format!("usb-{id:x}"));
                }
            }
        } else if let Some(v) = value(line, "SCSI Logical Unit Number") {
            node.lun = v.parse().ok();
        } else if let Some(bsd) = value(line, "BSD Name") {
            let key = stack.iter().rev().find_map(|n| n.key.clone());
            let lun = stack.iter().rev().find_map(|n| n.lun);
            if let (Some(key), Some(lun)) = (key, lun) {
                map.insert(bsd.to_string(), (key, lun));
            }
        }
    }
    map
}

fn is_walkman(c: &VolumeCandidate) -> bool {
    has_walkman_marker(&c.root)
}

/// The one marked player among `volumes` and its SD card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkmanRoots {
    pub internal: String,
    pub sd: String,
    /// Volumes of which any could be the SD card: the user has to say.
    pub unsure: Vec<String>,
}

/// The player volume and its SD card among mounted `candidates`. A volume is
/// taken for the card only on evidence, the best first: it is on the player's
/// own USB device, its serial is saved as this player's card, it says it is a
/// card, or its medium comes out. Size says nothing: the largest volume is as
/// likely a backup disk. Two that are as likely are left to the user.
fn pick_walkman_roots(candidates: &[VolumeCandidate], settings: &SyncSettings) -> WalkmanRoots {
    let player = candidates.iter().find(|c| is_walkman(c));
    let internal = player.map(|c| c.root.clone()).unwrap_or_default();
    let mut found = WalkmanRoots {
        internal: internal.clone(),
        ..WalkmanRoots::default()
    };
    // An iPod has no card slot: never pair another volume with it.
    if !internal.is_empty() && has_named_marker(&internal, IPOD_MARKERS) {
        return found;
    }
    let others: Vec<&VolumeCandidate> = candidates
        .iter()
        .filter(|c| {
            internal.is_empty() || storage::fold_path(&c.root) != storage::fold_path(&internal)
        })
        .collect();
    if others.is_empty() {
        return found;
    }
    let serial = |root: &str| get_volume_serial(&resolve_music_path(root, false));
    let live = if internal.is_empty() {
        String::new()
    } else {
        serial(&internal)
    };
    let cards: Vec<&str> = settings
        .devices
        .values()
        .filter(|p| internal.is_empty() || (!live.is_empty() && p.internal_serial == live))
        .map(|p| p.sd_serial.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let usb = player.and_then(|p| p.physical.as_ref()).map(|(d, _)| d);
    let evidence: [&dyn Fn(&VolumeCandidate) -> bool; 4] = [
        &|c| usb.is_some() && c.physical.as_ref().map(|(d, _)| d) == usb,
        &|c| !cards.is_empty() && cards.contains(&serial(&c.root).as_str()),
        &is_card_volume,
        &|c| c.drive_type == DRIVE_REMOVABLE && (!internal.is_empty() || has_music_folder(&c.root)),
    ];
    for shows in evidence {
        let likely: Vec<&&VolumeCandidate> = others.iter().filter(|c| shows(c)).collect();
        match likely.as_slice() {
            [] => continue,
            [card] => found.sd = card.root.clone(),
            several => found.unsure = several.iter().map(|c| c.root.clone()).collect(),
        }
        break;
    }
    found
}

/// [`pick_walkman_roots`], with the music folders of the player and its card.
pub fn detect_walkman_paths(
    volumes: &[VolumeCandidate],
    settings: &SyncSettings,
    android: bool,
) -> WalkmanRoots {
    let mut found = pick_walkman_roots(volumes, settings);
    for root in [&mut found.internal, &mut found.sd] {
        if !root.is_empty() {
            *root = resolve_music_path(root, android);
        }
    }
    found
}

/// One player found on this computer right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetectedDevice {
    /// Music folder on the internal volume (or an `adb://` / `mtp://` URI).
    pub internal: String,
    /// Music folder on its SD card, if one was paired.
    pub sd: String,
    pub kind: PlayerKind,
    /// Volume label (or MTP device name), for a player with no saved profile.
    pub label: String,
    pub internal_serial: String,
    pub sd_serial: String,
    /// Bytes on the internal (or only) volume, read at detection time.
    pub total: u64,
    pub free: u64,
    /// Model it reports (`NW-ZX300`); empty when it says nothing.
    pub model: String,
    /// Kind its files prove (see `evident_device_kind`); `None` when they
    /// prove none, as over adb or MTP.
    pub evident_kind: Option<PlayerKind>,
}

impl DetectedDevice {
    pub fn new(internal: &str, sd: &str, kind: PlayerKind) -> Self {
        let (internal_serial, sd_serial) = live_serials(internal, sd);
        let main = if internal.is_empty() { sd } else { internal };
        let (total, free) = storage::disk_usage(main).unwrap_or((0, 0));
        let mut device = Self {
            internal: internal.to_string(),
            sd: sd.to_string(),
            kind,
            label: default_device_name(internal, sd, &[]),
            internal_serial,
            sd_serial,
            total,
            free,
            model: String::new(),
            evident_kind: None,
        };
        device.identify();
        device
    }

    /// Read model and evident kind again, after a card was paired.
    fn identify(&mut self) {
        self.model = device_model(&self.internal, &self.sd);
        self.evident_kind = evident_device_kind(&self.internal, &self.sd);
        if let Some(kind) = self.evident_kind {
            self.kind = kind;
        }
    }

    /// Kind to show for this player, given the kind its saved profile holds.
    pub fn shown_kind(&self, saved: Option<PlayerKind>) -> PlayerKind {
        match saved {
            Some(saved) => merged_kind(saved, self.evident_kind),
            None => self.kind,
        }
    }

    /// Saved profile key for this player, if it has been seen before.
    pub fn profile_key(&self, settings: &SyncSettings) -> Option<String> {
        settings
            .devices
            .iter()
            .find(|(_, p)| p.matches(&self.internal_serial, &self.sd_serial))
            .map(|(k, _)| k.clone())
    }
}

/// How many volumes carry a player marker (Cinder, stock Sony, iPod, …).
pub fn marked_volumes(volumes: &[VolumeCandidate]) -> usize {
    volumes.iter().filter(|c| is_walkman(c)).count()
}

/// Takes out the volumes a sync must not write to, such as the one the
/// library is on. A volume with a player's files stays: it is a player, and
/// the sync says why it will not write there.
pub fn without_refused(
    mut volumes: Vec<VolumeCandidate>,
    guard: &crate::storage::target::Guard,
) -> Vec<VolumeCandidate> {
    volumes
        .retain(|v| is_walkman(v) || guard.refusal(&resolve_music_path(&v.root, false)).is_none());
    volumes
}

/// Players when more than one marked volume is mounted. Cinder and stock
/// firmware write their files onto the SD card too, so a marked volume is
/// not always a player: volumes that are units of one USB device are one
/// player (unit 0 its internal storage). Where the OS does not say, a marked
/// card (capability file `CARD`, or labelled like one) goes with the player whose saved profile
/// knows its serial, or else with the only player that has no card. An
/// unmarked card is paired only through a saved profile.
pub fn detect_marked_devices(
    volumes: &[VolumeCandidate],
    settings: &SyncSettings,
) -> Vec<DetectedDevice> {
    group_marked_devices(volumes, settings)
}

fn is_card_label(label: &str) -> bool {
    SD_LABELS.iter().any(|l| label.eq_ignore_ascii_case(l))
}

/// A volume that is a player's SD card: Sony's capability file says `CARD`,
/// or, without one, it is labelled like a card.
fn is_card_volume(volume: &VolumeCandidate) -> bool {
    match read_capability(&volume.root) {
        Some(cap) if cap.card => true,
        Some(cap) if !cap.model.is_empty() => false,
        _ => is_card_label(&volume.label),
    }
}

/// `(player volume, its marked card volumes)` among `marked`.
fn group_marked_volumes<'a>(
    marked: &[&'a VolumeCandidate],
) -> (
    Vec<(&'a VolumeCandidate, Vec<&'a VolumeCandidate>)>,
    Vec<&'a VolumeCandidate>,
) {
    let mut groups: Vec<Vec<&VolumeCandidate>> = Vec::new();
    for volume in marked {
        let same = volume.physical.as_ref().and_then(|(device, _)| {
            groups.iter().position(|g| {
                g[0].physical
                    .as_ref()
                    .is_some_and(|(other, _)| other == device)
            })
        });
        match same {
            Some(i) => groups[i].push(volume),
            None => groups.push(vec![volume]),
        }
    }
    let mut players = Vec::new();
    let mut loose_cards = Vec::new();
    for mut group in groups {
        // Internal storage first: a volume labelled like a card goes last,
        // then by logical unit.
        group.sort_by_key(|v| (is_card_volume(v), v.physical.as_ref().map(|(_, lun)| *lun)));
        if group.len() == 1 && group[0].physical.is_none() && is_card_volume(group[0]) {
            loose_cards.push(group[0]);
            continue;
        }
        let player = group.remove(0);
        if has_named_marker(&player.root, IPOD_MARKERS) {
            // No card slot on an iPod: anything else on its USB device is
            // listed on its own.
            players.push((player, Vec::new()));
            players.extend(group.into_iter().map(|v| (v, Vec::new())));
        } else {
            players.push((player, group));
        }
    }
    (players, loose_cards)
}

fn group_marked_devices(
    candidates: &[VolumeCandidate],
    settings: &SyncSettings,
) -> Vec<DetectedDevice> {
    let marked: Vec<&VolumeCandidate> = candidates.iter().filter(|c| is_walkman(c)).collect();
    let unmarked: Vec<(String, String)> = candidates
        .iter()
        .filter(|c| !is_walkman(c))
        .map(|c| {
            let music = resolve_music_path(&c.root, false);
            let serial = get_volume_serial(&music);
            (music, serial)
        })
        .collect();
    let (players, mut loose_cards) = group_marked_volumes(&marked);
    // A card's music folder and serial: Cinder and stock both keep `MUSIC`.
    let card = |v: &VolumeCandidate| {
        let music = resolve_music_path(&v.root, false);
        let serial = get_volume_serial(&music);
        (music, serial)
    };
    let mut found = Vec::new();
    for (volume, cards) in &players {
        let kind = infer_device_kind(&volume.root, "");
        let android = kind == PlayerKind::Android || kind == PlayerKind::Ipod;
        let internal = resolve_music_path(&volume.root, android);
        let mut device = DetectedDevice::new(&internal, "", kind);
        if kind == PlayerKind::Ipod {
            found.push(device);
            continue;
        }
        if let Some(sd) = cards.first() {
            let (music, serial) = card(sd);
            device.sd = music;
            device.sd_serial = serial;
            device.identify();
            found.push(device);
            continue;
        }
        let card_serial = settings
            .devices
            .values()
            .find(|p| !p.internal_serial.is_empty() && p.internal_serial == device.internal_serial)
            .map(|p| p.sd_serial.clone())
            .unwrap_or_default();
        if !card_serial.is_empty() {
            let marked_card = loose_cards
                .iter()
                .position(|v| card(v).1 == card_serial)
                .map(|i| card(loose_cards.remove(i)));
            if let Some((music, serial)) =
                marked_card.or_else(|| unmarked.iter().find(|(_, s)| *s == card_serial).cloned())
            {
                device.sd = music;
                device.sd_serial = serial;
                device.identify();
            }
        }
        found.push(device);
    }
    // The one player still without a card takes the one card left over.
    let cardless: Vec<usize> = found
        .iter()
        .enumerate()
        .filter(|(_, d)| d.sd.is_empty() && d.kind != PlayerKind::Ipod)
        .map(|(i, _)| i)
        .collect();
    if cardless.len() == 1 && loose_cards.len() == 1 {
        let (music, serial) = card(loose_cards.remove(0));
        let device = &mut found[cardless[0]];
        device.sd = music;
        device.sd_serial = serial;
        device.identify();
    }
    // A card with no player to go with is still listed, as before.
    for volume in loose_cards {
        let kind = infer_device_kind(&volume.root, "");
        let internal = resolve_music_path(&volume.root, kind == PlayerKind::Android);
        found.push(DetectedDevice::new(&internal, "", kind));
    }
    found
}

pub fn live_serials(internal_drive: &str, sd_drive: &str) -> (String, String) {
    (
        if internal_drive.is_empty() {
            String::new()
        } else {
            get_volume_serial(internal_drive)
        },
        if sd_drive.is_empty() {
            String::new()
        } else {
            get_volume_serial(sd_drive)
        },
    )
}

pub fn default_device_name(internal_drive: &str, sd_drive: &str, existing: &[String]) -> String {
    let mut label = String::new();
    for path in [internal_drive, sd_drive] {
        if path.is_empty() {
            continue;
        }
        if crate::zune::device::is_zune_path(path) {
            label = storage::label(path);
            break;
        }
        if let Some(rest) = path.strip_prefix("mtp://") {
            if let Some(id) = rest.split('/').next() {
                if !id.is_empty() {
                    label = id.to_string();
                    break;
                }
            }
            continue;
        }
        if path.starts_with("adb://") {
            continue;
        }
        label = get_volume_label(&drive_root_of(path));
        if !label.is_empty() {
            break;
        }
    }
    let base = if label.trim().is_empty() {
        "Walkman".to_string()
    } else {
        label.trim().to_string()
    };
    let taken: Vec<String> = existing.iter().map(|s| s.to_ascii_lowercase()).collect();
    if !taken.contains(&base.to_ascii_lowercase()) {
        return base;
    }
    let mut index = 2;
    loop {
        let name = format!("{base} {index}");
        if !taken.contains(&name.to_ascii_lowercase()) {
            return name;
        }
        index += 1;
    }
}

fn apply_evident_kind(
    profile: &mut DeviceProfile,
    internal: &str,
    sd: &str,
    created: bool,
    inferred: PlayerKind,
) {
    let evident = evident_device_kind(internal, sd);
    profile.device_kind = if created {
        evident.unwrap_or(inferred)
    } else {
        merged_kind(profile.device_kind, evident)
    };
}

/// A saved player's kind once its mounted files have been looked at.
/// Cinder and iPod files always win. Sony's stock files do too, except over
/// a saved Cinder (Cinder keeps them). "Android" only means no marker was
/// found, so it never overrides a kind that markers once proved (a Cinder,
/// stock or iPod player seen through an unmarked volume, such as a share
/// mistaken for its card). With nothing mounted the saved kind stands.
pub fn merged_kind(saved: PlayerKind, evident: Option<PlayerKind>) -> PlayerKind {
    match evident {
        Some(kind @ (PlayerKind::Cinder | PlayerKind::Ipod | PlayerKind::Zune)) => kind,
        Some(PlayerKind::Stock) if saved != PlayerKind::Cinder => PlayerKind::Stock,
        Some(PlayerKind::Stock | PlayerKind::Android) | None => saved,
    }
}

pub fn bind_live_device(
    settings: &mut SyncSettings,
    internal_drive: &str,
    sd_drive: &str,
    inferred_kind: PlayerKind,
) -> (bool, bool) {
    if internal_drive.is_empty() && sd_drive.is_empty() {
        return (false, false);
    }
    let (internal_serial, sd_serial) = live_serials(internal_drive, sd_drive);
    let primary = if !internal_serial.is_empty() {
        internal_serial.clone()
    } else {
        sd_serial.clone()
    };
    if primary.is_empty() {
        return (false, false);
    }
    let matches: Vec<String> = settings
        .devices
        .iter()
        .filter(|(_, p)| p.matches(&internal_serial, &sd_serial))
        .map(|(k, _)| k.clone())
        .collect();
    let mut created = false;
    let key = if !matches.is_empty() {
        if matches.contains(&settings.active_device) {
            settings.active_device.clone()
        } else if !internal_serial.is_empty() {
            matches
                .iter()
                .find(|k| settings.devices[*k].internal_serial == internal_serial)
                .cloned()
                .unwrap_or_else(|| matches[0].clone())
        } else {
            matches[0].clone()
        }
    } else if settings.devices.contains_key(PENDING_DEVICE_ID) {
        let profile = settings.devices.remove(PENDING_DEVICE_ID).unwrap();
        settings.devices.insert(primary.clone(), profile);
        primary.clone()
    } else {
        created = true;
        let names: Vec<String> = settings.devices.values().map(|p| p.name.clone()).collect();
        settings.devices.insert(
            primary.clone(),
            DeviceProfile {
                name: default_device_name(internal_drive, sd_drive, &names),
                device_kind: inferred_kind,
                dest: DEST_AUTO.into(),
                ..DeviceProfile::default()
            },
        );
        primary.clone()
    };
    // A profile saved when the card was taken for a player of its own: the
    // card's serial sits where the player's should, and it took the card's
    // label (`SD_CARD`) for a name. Binding fixes the serials below; the
    // name is redone from the player's own volume.
    let named_for_card = {
        let profile = &settings.devices[&key];
        let label = volume_label_for(sd_drive);
        !internal_serial.is_empty()
            && !sd_serial.is_empty()
            && profile.internal_serial == sd_serial
            && !label.is_empty()
            && profile.name.eq_ignore_ascii_case(&label)
    };
    if named_for_card {
        settings.devices.get_mut(&key).unwrap().name.clear();
    }
    let before = {
        let profile = settings.devices.get_mut(&key).unwrap();
        let before = (
            settings.active_device.clone(),
            profile.internal_drive.clone(),
            profile.sd_drive.clone(),
            profile.internal_serial.clone(),
            profile.sd_serial.clone(),
        );
        if !internal_drive.is_empty() {
            profile.internal_drive = internal_drive.to_string();
            if !internal_serial.is_empty() {
                profile.internal_serial = internal_serial;
            }
        } else {
            profile.internal_drive.clear();
        }
        if !sd_drive.is_empty() {
            profile.sd_drive = sd_drive.to_string();
            if !sd_serial.is_empty() {
                profile.sd_serial = sd_serial;
            }
        } else {
            profile.sd_drive.clear();
        }
        apply_evident_kind(profile, internal_drive, sd_drive, created, inferred_kind);
        let model = device_model(internal_drive, sd_drive);
        if !model.is_empty() {
            profile.model = model;
        }
        before
    };
    if settings
        .devices
        .get(&key)
        .map(|p| p.name.is_empty())
        .unwrap_or(false)
    {
        let names: Vec<String> = settings
            .devices
            .iter()
            .filter(|(k, _)| *k != &key)
            .map(|(_, p)| p.name.clone())
            .collect();
        let name = default_device_name(internal_drive, sd_drive, &names);
        settings.devices.get_mut(&key).unwrap().name = name;
    }
    settings.active_device = key.clone();
    let profile = settings.devices.get(&key).unwrap();
    let after = (
        settings.active_device.clone(),
        profile.internal_drive.clone(),
        profile.sd_drive.clone(),
        profile.internal_serial.clone(),
        profile.sd_serial.clone(),
    );
    (created, created || before != after)
}

/// The room a sync may fill: free space and what the plan replaces, less
/// headroom. A budget of 0 means "unknown, no limit", so a player too full to
/// take anything gets 1 byte: nothing fits.
pub fn budget_from_free(free: u64, held: u64) -> u64 {
    (free + held).saturating_sub(HEADROOM_BYTES).max(1)
}

pub fn live_total_bytes(path: &str) -> u64 {
    storage::disk_usage(path).map(|(t, _)| t).unwrap_or(0)
}

pub fn pick_dest(dest: &str, internal_drive: &str, sd_drive: &str) -> String {
    match dest {
        DEST_SD => sd_drive.to_string(),
        DEST_INTERNAL => internal_drive.to_string(),
        // one drive (a Zune, an iPod, a Walkman without a card): nothing to
        // compare, so no capacity read (which on a Zune opens the device)
        _ if sd_drive.is_empty() => internal_drive.to_string(),
        _ => {
            let sd_total = live_total_bytes(sd_drive);
            let internal_total = live_total_bytes(internal_drive);
            if sd_total > internal_total {
                sd_drive.to_string()
            } else if sd_total == 0
                && internal_total == 0
                && !sd_drive.is_empty()
                && (storage::is_remote(sd_drive) || storage::is_remote(internal_drive))
            {
                // MTP/ADB cannot report capacity; Android internals are tiny, so prefer SD.
                sd_drive.to_string()
            } else {
                internal_drive.to_string()
            }
        }
    }
}

pub fn describe_mount(path: &str) -> String {
    if path.is_empty() {
        return "(none)".into();
    }
    match storage::scheme(path) {
        Scheme::Fs => {}
        Scheme::MusicOs => return storage::label(path),
        Scheme::Adb | Scheme::Mtp | Scheme::Zune => return path.to_string(),
    }
    let label = storage::label(path);
    let serial = storage::serial(path);
    if label.is_empty() {
        format!("{path}  [{serial}]")
    } else {
        format!("{path}  {label} [{serial}]")
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;

    #[test]
    fn ipod_music_lives_in_ipod_control() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("IPOD_CONTROL").join("music")).unwrap();
        fs::create_dir_all(root.join("Music")).unwrap();
        let drive = root.to_string_lossy().into_owned();
        let music = resolve_music_path(&drive, true);
        assert_eq!(Path::new(&music), root.join("IPOD_CONTROL").join("music"));
        assert_eq!(volume_root(&music), drive);
        assert_eq!(volume_root(&format!("{music}/")), drive);
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Ipod));
        // a plain Music folder still resolves to its parent
        let plain = root.join("Music").to_string_lossy().into_owned();
        assert_eq!(volume_root(&plain), drive);
        // a profile saved before the move follows the music
        assert_eq!(ipod_music_path(&plain), music);
        assert_eq!(ipod_music_path(&drive), music);
        assert_eq!(ipod_music_path(&music), music);
        let other = tmp
            .path()
            .join("missing")
            .join("Music")
            .to_string_lossy()
            .into_owned();
        assert_eq!(ipod_music_path(&other), other);
    }

    #[test]
    fn mounted_music_without_cinder_files_is_android() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Music")).unwrap();
        let path = root.join("Music").to_string_lossy().into_owned();
        assert_eq!(evident_device_kind(&path, ""), Some(PlayerKind::Android));
        assert_eq!(infer_device_kind(&path, ""), PlayerKind::Android);
    }

    #[test]
    fn unmounted_path_is_not_classified() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing").join("MUSIC");
        let path = missing.to_string_lossy().into_owned();
        assert_eq!(evident_device_kind(&path, ""), None);
    }

    #[test]
    fn cinder_markers_beside_music_override_android_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("cinder_loved.tsv"), "x").unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(infer_device_kind(&music, ""), PlayerKind::Cinder);
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Cinder));

        fs::write(root.join(".sony-sync-serial"), "silver").unwrap();
        let mut settings = SyncSettings::default();
        settings.devices.insert(
            "silver".into(),
            DeviceProfile {
                name: "Silver Walkman".into(),
                device_kind: PlayerKind::Android,
                internal_serial: "silver".into(),
                ..DeviceProfile::default()
            },
        );
        settings.active_device = "silver".into();
        bind_live_device(&mut settings, &music, "", PlayerKind::Cinder);
        assert_eq!(settings.device_kind(), PlayerKind::Cinder);
    }

    #[test]
    fn kind_ignores_volume_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("default-capability.xml"), "<c/>").unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Android));
    }

    #[test]
    fn damaged_settings_are_never_saved_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        for text in [
            "",
            "{\"source_dir\": \"/m\",}",
            "[]",
            r#"{"source_dir": 5}"#,
            r#"{"extra_source_dirs": "/m"}"#,
            r#"{"extra_source_dirs": ["/m", 5]}"#,
            r#"{"sync_steps": {"likes": "no"}}"#,
            r#"{"devices": []}"#,
            r#"{"active_device": "a", "devices": {"a": {"name": "A"}, "b": {"selection": 7}}}"#,
            // a kind only a later version knows
            r#"{"active_device": "a", "devices": {"a": {"name": "A"}, "b": {"device_kind": "zen"}}}"#,
            r#"{"internal_drive": "/w", "device_kind": "zen"}"#,
        ] {
            fs::write(&path, text).unwrap();
            let settings = SyncSettings::load_from(&path);
            assert!(!settings.problem.is_empty(), "{text}");
            assert!(settings.save_to(&path).is_err(), "{text}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        // what can be read is still there to look at
        fs::write(
            &path,
            r#"{"active_device": "a", "devices": {"a": {"name": "A"}, "b": {"selection": 7}}}"#,
        )
        .unwrap();
        assert_eq!(SyncSettings::load_from(&path).devices["a"].name, "A");

        for text in ["{}", "\u{feff}{\"source_dir\": \"/m\", \"later\": 1}"] {
            fs::write(&path, text).unwrap();
            let settings = SyncSettings::load_from(&path);
            assert_eq!(settings.problem, "", "{text}");
            settings.save_to(&path).unwrap();
        }
        assert_eq!(SyncSettings::load_from(&path).source_dir, "/m");
        assert_eq!(
            SyncSettings::load_from(&dir.path().join("none")).problem,
            ""
        );
        assert_eq!(SyncSettings::default().source_dir, "", "no one's own share");
    }

    /// Files from 0.3.1 and older load, and they can read ours.
    #[test]
    fn a_kind_is_saved_as_it_always_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        for kind in PlayerKind::ALL {
            let name = kind.name();
            let saved = serde_json::json!({
                "active_device": "a",
                "devices": {"a": {"name": "A", "device_kind": name}},
            });
            // before there was more than one player
            let flat = serde_json::json!({"internal_drive": "/w", "device_kind": name});
            for old in [saved, flat] {
                fs::write(&path, old.to_string()).unwrap();
                let settings = SyncSettings::load_from(&path);
                assert_eq!((settings.device_kind(), &*settings.problem), (kind, ""));
                settings.save_to(&path).unwrap();
                let text = fs::read_to_string(&path).unwrap();
                let now: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(now["devices"][&settings.active_device]["device_kind"], name);
            }
        }
        for old in [
            r#"{"devices": {"a": {"name": "A"}}}"#,
            r#"{"internal_drive": "/w"}"#,
        ] {
            fs::write(&path, old).unwrap();
            let settings = SyncSettings::load_from(&path);
            assert_eq!(settings.device_kind(), PlayerKind::Cinder);
            assert_eq!(settings.problem, "");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_settings_file_stays_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("synced.json"), dir.path().join("sync.json"));
        fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let settings = SyncSettings {
            source_dir: "/m".into(),
            ..SyncSettings::default()
        };
        settings.save_to(&link).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(SyncSettings::load_from(&real).source_dir, "/m");
    }

    #[test]
    fn only_a_usable_folder_is_taken_as_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p).to_string_lossy().into_owned();
        fs::create_dir_all(at("lib/A")).unwrap();
        fs::create_dir_all(at("player/MUSIC/A")).unwrap();
        fs::write(at("song.flac"), "x").unwrap();
        let players = [at("player/MUSIC"), String::new(), "zune://1".into()];
        let check = |p: &str| check_folder(p, &players);

        assert_eq!(check(&at("lib")), Ok((at("lib"), true)));
        assert_eq!(check(&format!(" '{}' ", at("lib"))), Ok((at("lib"), true)));
        if cfg!(unix) {
            // dragged into a terminal
            fs::create_dir_all(at("My Lib (1)/A")).unwrap();
            let dragged = at("My Lib (1)").replace(' ', "\\ ").replace('(', "\\(");
            let dragged = dragged.replace(')', "\\)");
            assert_eq!(check(&format!("{dragged} ")), Ok((at("My Lib (1)"), true)));
        }
        for bad in [
            at("none"),
            at("song.flac"),
            at("player"),
            at("player/MUSIC"),
            at("player/MUSIC/A"),
            at(""),
            "Music".into(),
            "smb://server/Music".into(),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
        // a share or drive that is away now is kept, and said to be
        let share = r"\\no-such-server\no such share";
        assert_eq!(check_folder(share, &[]), Ok((share.into(), false)));
        if cfg!(target_os = "macos") {
            let drive = "/Volumes/no such drive/Music";
            assert_eq!(check(drive), Ok((drive.into(), false)));
        }
    }

    #[test]
    fn converted_music_is_kept_to_what_was_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        let mut settings = SyncSettings::default();
        settings.save_to(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("zune_keep_gb"), "the usual 4 GB: {text}");
        assert_eq!(SyncSettings::load_from(&path).zune_keep(), 4 << 30);
        for (gb, bytes) in [(0.0, 0), (1.5, 3 << 29)] {
            settings.zune_keep_gb = gb;
            settings.save_to(&path).unwrap();
            assert_eq!(SyncSettings::load_from(&path).zune_keep(), bytes);
        }
        for wrong in [r#"{"zune_keep_gb": -2}"#, r#"{"zune_keep_gb": "lots"}"#] {
            fs::write(&path, wrong).unwrap();
            assert_eq!(SyncSettings::load_from(&path).zune_keep(), 4 << 30);
        }
    }

    #[test]
    fn sync_switches_survive_a_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        let settings = SyncSettings {
            sync_steps: SyncSteps {
                likes: false,
                navidrome: false,
                audiomuse: true,
                artist_pictures: false,
                podcast_feeds: true,
            },
            ..SyncSettings::default()
        };
        settings.save_to(&path).unwrap();
        assert_eq!(
            SyncSettings::load_from(&path).sync_steps,
            settings.sync_steps
        );

        // Defaults are not written, and a file with only some switches keeps the rest.
        SyncSettings::default().save_to(&path).unwrap();
        assert_eq!(
            SyncSettings::load_from(&path).sync_steps,
            SyncSteps::default()
        );
        fs::write(&path, r#"{"sync_steps": {"likes": false}}"#).unwrap();
        let loaded = SyncSettings::load_from(&path).sync_steps;
        assert_eq!(
            loaded,
            SyncSteps {
                likes: false,
                ..SyncSteps::default()
            }
        );
    }

    #[test]
    fn ipod_control_folder_is_ipod() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Music")).unwrap();
        fs::create_dir_all(root.join("iPod_Control/iTunes")).unwrap();
        fs::create_dir_all(root.join(".rockbox")).unwrap();
        let music = root.join("Music").to_string_lossy().into_owned();
        assert!(has_walkman_marker(&music));
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Ipod));
        let mut settings = SyncSettings::default();
        bind_live_device(&mut settings, &music, "", PlayerKind::Ipod);
        assert_eq!(settings.device_kind(), PlayerKind::Ipod);
    }

    /// A saved iPod stays an iPod when it is bound through an unmarked
    /// volume (a music share once mistaken for its SD card), and the
    /// share's own "no marker, so Android" verdict doesn't stick.
    #[test]
    fn unmarked_volume_never_turns_an_ipod_into_android() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("share");
        fs::create_dir_all(share.join("MUSIC")).unwrap();
        let music = share.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(evident_device_kind("", &music), Some(PlayerKind::Android));
        let mut profile = DeviceProfile {
            device_kind: PlayerKind::Ipod,
            ..DeviceProfile::default()
        };
        apply_evident_kind(&mut profile, "", &music, false, PlayerKind::Android);
        assert_eq!(profile.device_kind, PlayerKind::Ipod);
        // A new profile still takes the guess, and a saved Android stays Android.
        let mut fresh = DeviceProfile::default();
        apply_evident_kind(&mut fresh, "", &music, true, PlayerKind::Android);
        assert_eq!(fresh.device_kind, PlayerKind::Android);
    }

    /// With an iPod plugged in, another big removable volume holding music
    /// is not taken for its SD card: an iPod has no card slot.
    #[test]
    fn ipod_is_not_paired_with_another_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let ipod = tmp.path().join("SKINNY-BOY");
        fs::create_dir_all(ipod.join("iPod_Control/iTunes")).unwrap();
        fs::create_dir_all(ipod.join("Music")).unwrap();
        let other = tmp.path().join("Music");
        fs::create_dir_all(other.join("MUSIC")).unwrap();
        let volume = |root: &Path, label: &str, total: u64| VolumeCandidate {
            root: root.to_string_lossy().into_owned(),
            label: label.into(),
            total,
            free: 0,
            drive_type: DRIVE_REMOVABLE,
            physical: None,
        };
        let candidates = [
            volume(&ipod, "SKINNY-BOY", 1 << 30),
            volume(&other, "SD", 8 << 40),
        ];
        let found = pick_walkman_roots(&candidates, &SyncSettings::default());
        assert_eq!(found.internal, ipod.to_string_lossy());
        assert_eq!(found.sd, "");
    }

    fn plain_volume(root: &Path, label: &str, total: u64, drive_type: u32) -> VolumeCandidate {
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        VolumeCandidate {
            root: root.to_string_lossy().into_owned(),
            label: label.into(),
            total,
            free: 0,
            drive_type,
            physical: None,
        }
    }

    /// December 2026: a player and the library's share, far bigger than any
    /// card. The share was taken for the card, and 400 songs went into it.
    #[test]
    fn a_share_or_a_big_drive_is_never_taken_for_the_card() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        let cinder = cinder_volume(&at("WALKMAN"), "daf707e5", "WALKMAN", None);
        let share = plain_volume(&at("Music"), "Music", 8 << 40, DRIVE_REMOVABLE);
        let backup = plain_volume(&at("Backup"), "Backup", 4 << 40, DRIVE_FIXED);
        let library = plain_volume(&at("Library"), "Library", 2 << 40, DRIVE_REMOVABLE);
        storage::set_network_prefix_for_test(Some(share.root.clone()));
        let guard = crate::storage::target::Guard {
            library: vec![library.root.clone()],
            allow_same_volume: true, // all of it is in one temporary folder
        };
        let none = SyncSettings::default();
        let look = |volumes: Vec<VolumeCandidate>| {
            pick_walkman_roots(&without_refused(volumes, &guard), &none)
        };
        let others = || vec![share.clone(), backup.clone(), library.clone()];

        let found = look([vec![cinder.clone()], others()].concat());
        assert_eq!(found.internal, cinder.root);
        assert_eq!((found.sd.as_str(), found.unsure.len()), ("", 0));
        // no player at all, and each of them has a MUSIC folder
        assert_eq!(look(others()), WalkmanRoots::default());
        storage::set_network_prefix_for_test(None);
    }

    #[test]
    fn a_card_is_known_by_evidence_not_by_size() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        let mut cinder = cinder_volume(&at("WALKMAN"), "daf707e5", "WALKMAN", None);
        let backup = plain_volume(&at("Backup"), "Backup", 4 << 40, DRIVE_FIXED);
        let card = plain_volume(&at("Untitled"), "Untitled", 1 << 36, DRIVE_REMOVABLE);
        let none = SyncSettings::default();
        let sd = |volumes: &[&VolumeCandidate], settings: &SyncSettings| {
            let volumes: Vec<_> = volumes.iter().map(|v| (*v).clone()).collect();
            pick_walkman_roots(&volumes, settings)
        };

        // media that comes out
        assert_eq!(sd(&[&cinder, &backup, &card], &none).sd, card.root);
        assert_eq!(sd(&[&backup, &card], &none).sd, card.root);
        // two of them: the user has to say
        let stick = plain_volume(&at("Stick"), "Stick", 1 << 38, DRIVE_REMOVABLE);
        let found = sd(&[&cinder, &card, &stick], &none);
        assert_eq!(found.sd, "");
        assert_eq!(found.unsure, [card.root.clone(), stick.root.clone()]);
        // a label, though the reader says the medium is fixed
        let mut named = card.clone();
        (named.label, named.drive_type) = ("SD_CARD".into(), DRIVE_FIXED);
        assert_eq!(
            sd(&[&cinder, &backup, &named, &stick], &none).sd,
            named.root
        );
        // the serial saved as this player's card, against a bigger stick
        fs::write(at("Untitled").join(".sony-sync-serial"), "882c5dc4").unwrap();
        let mut saved = SyncSettings::default();
        let profile = DeviceProfile {
            internal_serial: "daf707e5".into(),
            sd_serial: "882c5dc4".into(),
            ..DeviceProfile::default()
        };
        saved.devices.insert("daf707e5".into(), profile);
        assert_eq!(sd(&[&cinder, &stick, &card], &saved).sd, card.root);
        // the other unit of the player's own USB device
        cinder.physical = Some(("usb-1".into(), 0));
        let mut unit = card.clone();
        unit.physical = Some(("usb-1".into(), 1));
        assert_eq!(sd(&[&cinder, &stick, &unit], &none).sd, unit.root);
    }

    /// The tree `ioreg -l -r -c IOUSBHostDevice` gives for a Walkman in USB
    /// mass-storage mode, cut down: two logical units of one USB device.
    const WALKMAN_IOREG: &str = r#"+-o WALKMAN@01100000  <class IOUSBHostDevice, id 0x1, registered>
  |   "USB Serial Number" = "10456CD5064969"
  |   "locationID" = 17825792
  +-o Mass Storage@0  <class IOUSBHostInterface, id 0x2, registered>
    |   "locationID" = 17825792
    +-o IOUSBMassStorageDriverNub  <class IOUSBMassStorageDriverNub, id 0x3, registered>
      |   "USB Device Info" = {"locationID"=17825792,"kUSBSerialNumberString"="10456CD5064969"}
      +-o IOUSBMassStorageDriver  <class IOUSBMassStorageDriver, id 0x4, !registered>
        +-o IOSCSILogicalUnitNub@0  <class IOSCSILogicalUnitNub, id 0x5, registered>
        | |   "SCSI Logical Unit Number" = 0
        | |   "Protocol Characteristics" = {"SCSI Logical Unit Number"=0}
        | +-o IOBlockStorageDriver  <class IOBlockStorageDriver, id 0x6, registered>
        |   +-o SONY WALKMAN Media  <class IOMedia, id 0x7, registered>
        |       "BSD Name" = "disk4"
        +-o IOSCSILogicalUnitNub@1  <class IOSCSILogicalUnitNub, id 0x8, registered>
          |   "SCSI Logical Unit Number" = 1
          +-o IOBlockStorageDriver  <class IOBlockStorageDriver, id 0x9, registered>
            +-o SONY WALKMAN Media  <class IOMedia, id 0xa, registered>
              |   "BSD Name" = "disk5"
              +-o SD_CARD@1  <class IOMedia, id 0xb, registered>
                    "BSD Name" = "disk5s1"
+-o Keyboard@01200000  <class IOUSBHostDevice, id 0xc, registered>
  |   "locationID" = 18874368
"#;

    #[test]
    fn ioreg_units_tie_both_walkman_disks_to_one_device() {
        let units = parse_ioreg_usb_units(WALKMAN_IOREG);
        let device = "usb-1100000".to_string();
        assert_eq!(units.get("disk4"), Some(&(device.clone(), 0)));
        assert_eq!(units.get("disk5"), Some(&(device.clone(), 1)));
        assert_eq!(units.get("disk5s1"), Some(&(device, 1)));
        assert_eq!(units.len(), 3);
        assert_eq!(whole_disk("disk5s1"), "disk5");
        assert_eq!(whole_disk("disk12"), "disk12");
    }

    /// A Cinder player's internal storage and SD card, each with Cinder and
    /// Sony files on it, as a test volume.
    fn cinder_volume(
        root: &Path,
        serial: &str,
        label: &str,
        physical: Option<(&str, u32)>,
    ) -> VolumeCandidate {
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("cinder_loved.tsv"), "").unwrap();
        fs::write(root.join("DevIcon.fil"), "icon").unwrap();
        fs::write(root.join(".sony-sync-serial"), serial).unwrap();
        VolumeCandidate {
            root: root.to_string_lossy().into_owned(),
            label: label.into(),
            total: 1 << 30,
            free: 0,
            drive_type: DRIVE_REMOVABLE,
            physical: physical.map(|(d, lun)| (d.to_string(), lun)),
        }
    }

    #[test]
    fn units_of_one_usb_device_are_one_player() {
        let tmp = tempfile::tempdir().unwrap();
        // The card is listed first and is not labelled like one: the
        // logical unit alone says which is the player.
        let candidates = [
            cinder_volume(
                &tmp.path().join("CARD"),
                "882c5dc4",
                "MUSICCARD",
                Some(("usb-1", 1)),
            ),
            cinder_volume(
                &tmp.path().join("WALKMAN"),
                "daf707e5",
                "WALKMAN",
                Some(("usb-1", 0)),
            ),
        ];
        let found = group_marked_devices(&candidates, &SyncSettings::default());
        assert_eq!(found.len(), 1);
        // as paths: Windows takes either separator
        assert_eq!(
            Path::new(&found[0].internal),
            tmp.path().join("WALKMAN/MUSIC")
        );
        assert_eq!(Path::new(&found[0].sd), tmp.path().join("CARD/MUSIC"));
        assert_eq!(found[0].internal_serial, "daf707e5");
        assert_eq!(found[0].sd_serial, "882c5dc4");
        assert_eq!(found[0].kind, PlayerKind::Cinder);
    }

    #[test]
    fn two_usb_devices_are_two_players() {
        let tmp = tempfile::tempdir().unwrap();
        let candidates = [
            cinder_volume(
                &tmp.path().join("A"),
                "aaaaaaaa",
                "WALKMAN",
                Some(("usb-1", 0)),
            ),
            cinder_volume(
                &tmp.path().join("A_SD"),
                "aaaaaaa1",
                "SD_CARD",
                Some(("usb-1", 1)),
            ),
            cinder_volume(
                &tmp.path().join("B"),
                "bbbbbbbb",
                "WALKMAN 1",
                Some(("usb-2", 0)),
            ),
        ];
        let found = group_marked_devices(&candidates, &SyncSettings::default());
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].internal_serial, "aaaaaaaa");
        assert_eq!(found[0].sd_serial, "aaaaaaa1");
        assert_eq!(found[1].internal_serial, "bbbbbbbb");
        assert_eq!(found[1].sd, "");
    }

    /// Where the OS does not say which USB device a volume is on, a marked
    /// volume labelled like a card goes with the only player.
    #[test]
    fn card_label_pairs_without_usb_info() {
        let tmp = tempfile::tempdir().unwrap();
        let candidates = [
            cinder_volume(&tmp.path().join("SD_CARD"), "882c5dc4", "SD_CARD", None),
            cinder_volume(&tmp.path().join("WALKMAN"), "daf707e5", "WALKMAN", None),
        ];
        let found = group_marked_devices(&candidates, &SyncSettings::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].internal_serial, "daf707e5");
        assert_eq!(found[0].sd_serial, "882c5dc4");
    }

    /// With two players and no USB info, a marked card goes with the player
    /// whose saved profile knows it, never by guess.
    #[test]
    fn marked_card_follows_saved_profile_without_usb_info() {
        let tmp = tempfile::tempdir().unwrap();
        let candidates = [
            cinder_volume(&tmp.path().join("A"), "aaaaaaaa", "WALKMAN", None),
            cinder_volume(&tmp.path().join("B"), "bbbbbbbb", "WALKMAN 1", None),
            cinder_volume(&tmp.path().join("SD"), "bbbbbbb1", "SD_CARD", None),
        ];
        let mut settings = SyncSettings::default();
        settings.devices.insert(
            "bbbbbbbb".into(),
            DeviceProfile {
                internal_serial: "bbbbbbbb".into(),
                sd_serial: "bbbbbbb1".into(),
                ..DeviceProfile::default()
            },
        );
        let found = group_marked_devices(&candidates, &settings);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].sd, "");
        assert_eq!(found[1].internal_serial, "bbbbbbbb");
        assert_eq!(found[1].sd_serial, "bbbbbbb1");

        // Unknown to every profile, it is listed on its own.
        let found = group_marked_devices(&candidates, &SyncSettings::default());
        assert_eq!(found.len(), 3);
    }

    /// A profile saved when the card was taken for a player (the card's
    /// serial as its internal one) becomes the whole player's profile.
    #[test]
    fn profile_saved_for_the_card_is_repaired() {
        let tmp = tempfile::tempdir().unwrap();
        let internal = cinder_volume(&tmp.path().join("WALKMAN"), "daf707e5", "WALKMAN", None);
        let card = cinder_volume(&tmp.path().join("SD_CARD"), "882c5dc4", "SD_CARD", None);
        let internal = resolve_music_path(&internal.root, false);
        let card = resolve_music_path(&card.root, false);
        let mut settings = SyncSettings::default();
        settings.devices.clear();
        settings.devices.insert(
            "882c5dc4".into(),
            DeviceProfile {
                name: "Kept".into(),
                internal_serial: "882c5dc4".into(),
                internal_drive: card.clone(),
                ..DeviceProfile::default()
            },
        );
        settings.active_device = "882c5dc4".into();
        let (created, changed) =
            bind_live_device(&mut settings, &internal, &card, PlayerKind::Cinder);
        assert!(!created);
        assert!(changed);
        assert_eq!(settings.devices.len(), 1);
        let profile = &settings.devices["882c5dc4"];
        assert_eq!(profile.internal_serial, "daf707e5");
        assert_eq!(profile.sd_serial, "882c5dc4");
        assert_eq!(profile.internal_drive, internal);
        assert_eq!(profile.sd_drive, card);
        // A name the user gave is not the card's label, so it stays.
        assert_eq!(profile.name, "Kept");
    }

    fn capability_xml(model: &str, storage: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<devices>\n  <device>\n    <identification>\n      <model>{model}</model>\n    </identification>\n    <storage>\n      <type>{storage}</type>\n    </storage>\n  </device>\n</devices>\n"
        )
    }

    #[test]
    fn model_names_are_normalized() {
        assert_eq!(normalize_model("NW-ZX300Series"), "NW-ZX300");
        assert_eq!(normalize_model("NW-A50 Series"), "NW-A50");
        assert_eq!(normalize_model("zx300\n"), "NW-ZX300");
        assert_eq!(normalize_model("wm1a"), "NW-WM1A");
        assert_eq!(normalize_model("NW-ZX507"), "NW-ZX507");
        assert_eq!(normalize_model("WALKMAN"), "WALKMAN");
        assert_eq!(normalize_model("  "), "");
    }

    #[test]
    fn model_comes_from_the_capability_file_then_cinder_model() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(
            device_model(&music, ""),
            "",
            "no guess when it says nothing"
        );
        fs::write(root.join("cinder_model"), "zx300\n").unwrap();
        assert_eq!(device_model(&music, ""), "NW-ZX300");
        fs::write(
            root.join("default-capability.xml"),
            capability_xml("NW-A50Series", "INTERNAL"),
        )
        .unwrap();
        assert_eq!(device_model(&music, ""), "NW-A50");
        assert_eq!(
            read_capability(&music),
            Some(Capability {
                model: "NW-A50Series".into(),
                card: false
            })
        );
    }

    /// The capability file says which volume is the card, whatever its label,
    /// so the pairing does not need a USB tree (Windows) or a card label.
    #[test]
    fn capability_file_marks_the_card() {
        let tmp = tempfile::tempdir().unwrap();
        let internal = cinder_volume(&tmp.path().join("WALKMAN"), "daf707e5", "WALKMAN", None);
        let card = cinder_volume(&tmp.path().join("UNTITLED"), "882c5dc4", "UNTITLED", None);
        fs::write(
            tmp.path().join("WALKMAN/default-capability.xml"),
            capability_xml("NW-ZX300Series", "INTERNAL"),
        )
        .unwrap();
        fs::write(
            tmp.path().join("UNTITLED/default-capability.xml"),
            capability_xml("NW-ZX300Series", "CARD"),
        )
        .unwrap();
        assert!(is_card_volume(&card));
        assert!(!is_card_volume(&internal));
        let found = group_marked_devices(&[card, internal], &SyncSettings::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].internal_serial, "daf707e5");
        assert_eq!(found[0].sd_serial, "882c5dc4");
        assert_eq!(found[0].model, "NW-ZX300");
        assert_eq!(found[0].kind, PlayerKind::Cinder);
    }

    #[test]
    fn plugged_in_files_beat_a_stale_saved_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let v = cinder_volume(&tmp.path().join("WALKMAN"), "daf707e5", "WALKMAN", None);
        let device =
            DetectedDevice::new(&resolve_music_path(&v.root, false), "", PlayerKind::Cinder);
        assert_eq!(device.evident_kind, Some(PlayerKind::Cinder));
        assert_eq!(
            device.shown_kind(Some(PlayerKind::Stock)),
            PlayerKind::Cinder
        );
        assert_eq!(
            device.shown_kind(Some(PlayerKind::Android)),
            PlayerKind::Cinder
        );
        assert_eq!(device.shown_kind(None), PlayerKind::Cinder);
        // Nothing to look at (adb, MTP): the saved kind stands.
        let adb = DetectedDevice {
            kind: PlayerKind::Cinder,
            ..DetectedDevice::default()
        };
        assert_eq!(
            adb.shown_kind(Some(PlayerKind::Android)),
            PlayerKind::Android
        );
        // Stock files under a saved Cinder: Cinder keeps them.
        assert_eq!(
            merged_kind(PlayerKind::Cinder, Some(PlayerKind::Stock)),
            PlayerKind::Cinder
        );
        assert_eq!(
            merged_kind(PlayerKind::Android, Some(PlayerKind::Stock)),
            PlayerKind::Stock
        );
        assert_eq!(
            merged_kind(PlayerKind::Stock, Some(PlayerKind::Android)),
            PlayerKind::Stock
        );
    }

    #[test]
    fn binding_saves_the_reported_model() {
        let tmp = tempfile::tempdir().unwrap();
        let v = cinder_volume(&tmp.path().join("WALKMAN"), "daf707e5", "WALKMAN", None);
        fs::write(tmp.path().join("WALKMAN/cinder_model"), "zx300").unwrap();
        let mut settings = SyncSettings::default();
        bind_live_device(
            &mut settings,
            &resolve_music_path(&v.root, false),
            "",
            PlayerKind::Cinder,
        );
        assert_eq!(settings.active_profile().unwrap().model, "NW-ZX300");
    }

    #[test]
    fn ipod_has_no_sd_card() {
        let mut settings = SyncSettings::default();
        let p = settings.active_profile_mut();
        p.device_kind = PlayerKind::Ipod;
        p.sd_drive = "/Volumes/OTHER/Music".into();
        p.dest = DEST_SD.into();
        assert!(!settings.has_sd_slot());
        assert_eq!(settings.sd_drive(), "");
        assert_eq!(settings.dest(), DEST_INTERNAL);
        settings.active_profile_mut().device_kind = PlayerKind::Cinder;
        assert!(settings.has_sd_slot());
        assert_eq!(settings.sd_drive(), "/Volumes/OTHER/Music");
        assert_eq!(settings.dest(), DEST_SD);
    }

    #[test]
    fn devicon_without_cinder_files_is_stock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("DevIcon.fil"), "icon").unwrap();
        fs::write(root.join(".sony-sync-serial"), "wm1a").unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Stock));
        assert_eq!(infer_device_kind(&music, ""), PlayerKind::Stock);

        let mut settings = SyncSettings::default();
        bind_live_device(&mut settings, &music, "", PlayerKind::Stock);
        assert_eq!(settings.device_kind(), PlayerKind::Stock);
    }

    #[test]
    fn cinder_files_win_over_devicon() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join("DevIcon.fil"), "icon").unwrap();
        fs::write(root.join("cinder_loved.tsv"), "a\tb\n").unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_eq!(evident_device_kind(&music, ""), Some(PlayerKind::Cinder));
    }

    #[test]
    fn scrobbler_log_alone_is_not_cinder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("MUSIC")).unwrap();
        fs::write(root.join(".scrobbler.log"), "#AUDIOSCROBBLER/1.1\n").unwrap();
        let music = root.join("MUSIC").to_string_lossy().into_owned();
        assert_ne!(evident_device_kind(&music, ""), Some(PlayerKind::Cinder));
        assert_eq!(infer_device_kind(&music, ""), PlayerKind::Android);
    }

    #[test]
    fn music_only_card_does_not_downgrade_stock() {
        let tmp = tempfile::tempdir().unwrap();
        let card = tmp.path().join("card");
        fs::create_dir_all(card.join("MUSIC")).unwrap();
        fs::write(card.join(".sony-sync-serial"), "wm1a-sd").unwrap();
        let music = card.join("MUSIC").to_string_lossy().into_owned();
        let mut settings = SyncSettings::default();
        settings.devices.insert(
            "wm1a-sd".into(),
            DeviceProfile {
                name: "WM1A".into(),
                device_kind: PlayerKind::Stock,
                sd_serial: "wm1a-sd".into(),
                ..DeviceProfile::default()
            },
        );
        settings.active_device = "wm1a-sd".into();
        bind_live_device(&mut settings, "", &music, PlayerKind::Android);
        assert_eq!(settings.device_kind(), PlayerKind::Stock);
    }
}

#[cfg(test)]
mod budget_tests {
    #[test]
    fn a_full_player_has_room_for_nothing_not_everything() {
        let gb = 1024 * 1024 * 1024;
        assert_eq!(
            crate::walkman::budget_from_free(10 * gb, 0),
            10 * gb - crate::walkman::HEADROOM_BYTES
        );
        assert_eq!(
            crate::walkman::budget_from_free(gb / 10, 0),
            1,
            "0.1 GB free is under the headroom"
        );
        assert_eq!(crate::walkman::budget_from_free(0, 0), 1);
        assert_eq!(
            crate::walkman::budget_from_free(gb / 10, 2 * gb),
            2 * gb + gb / 10 - crate::walkman::HEADROOM_BYTES
        );
    }
}
