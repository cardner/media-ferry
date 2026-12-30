//! Dest I/O: local filesystem, adb://, or mtp://.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use unicode_normalization::UnicodeNormalization;

use crate::musicos::player;
use crate::util::clock;

pub mod target;
pub mod volume;

pub const AUDIO_EXT: &[&str] = &[
    ".flac", ".wav", ".mp3", ".m4a", ".aac", ".alac", ".dsf", ".dff", ".aiff", ".aif",
];
pub const PLAYLIST_EXT: &[&str] = &[".m3u", ".m3u8"];
const INFO_NAMES: &[&str] = &["artist.nfo", "album.nfo"];
const PICTURE_EXT: &[&str] = &[".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp"];

/// The list of what a sync copied, in the folder it wrote to.
pub const MANIFEST_NAME: &str = ".sony-sync-manifest.tsv";

const SKIP_NAMES: &[&str] = &[
    ".sony-sync-manifest.tsv",
    "liked songs.m3u8",
    "liked songs.m3u",
    ".scrobbler.log",
    "scrobble.logs",
    "cinder_playlists",
    "cinder_palettes",
    "listen_sources.conf",
    "listen_sync_state.json",
];

const IGNORED_DIRS: &[&str] = &[
    "$recycle.bin",
    "#recycle",
    "@eadir",
    ".trashes",
    ".spotlight-v100",
    ".temporaryitems",
    "system volume information",
    ".git",
    // musicOS's own, on a Walkman: what it deleted, and uploads not finished
    ".musicos-trash",
    ".musicos-tmp",
];

const IGNORED_NAMES: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKeep {
    Audio,
    Unwanted,
}

/// Audio that belongs in the catalog / copy plan. Rejects AppleDouble, `.partial`,
/// and OS junk even when the name happens to end with an audio suffix.
pub fn is_audio(name: &str) -> bool {
    if is_ignored_name(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    AUDIO_EXT.iter().any(|e| lower.ends_with(e))
}

/// A file beside the music that goes on a Walkman with it: a picture (of the
/// artist or the album, by any name), an `artist.nfo` or an `album.nfo`.
pub fn is_companion(name: &str) -> bool {
    if is_ignored_name(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    INFO_NAMES.contains(&lower.as_str()) || PICTURE_EXT.iter().any(|e| lower.ends_with(e))
}

pub fn is_playlist(name: &str) -> bool {
    if name.to_ascii_lowercase().starts_with("._") {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    PLAYLIST_EXT.iter().any(|e| lower.ends_with(e))
}

/// The playlists right inside `dir`, by name; none when it cannot be read.
pub fn playlist_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.') && is_playlist(name) && p.is_file()
        })
        .collect();
    files.sort();
    files
}

pub fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name.to_ascii_lowercase().as_str())
}

pub fn is_preserved_dest(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("cinder_")
        || lower.starts_with("listen_")
        || SKIP_NAMES.contains(&lower.as_str())
        || is_apple_music_folder(&lower)
}

/// `F00`..`F49`: songs Finder/iTunes copied into iPod_Control/Music.
fn is_apple_music_folder(lower: &str) -> bool {
    let b = lower.as_bytes();
    b.len() == 3 && b[0] == b'f' && b[1].is_ascii_digit() && b[2].is_ascii_digit()
}

pub(crate) fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("._")
        || lower.ends_with(".partial")
        || IGNORED_NAMES.contains(&lower.as_str())
}

fn rel_file_name(rel: &str) -> &str {
    Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel)
}

fn rel_is_nested(rel: &str) -> bool {
    Path::new(rel).components().count() > 1
}

fn rel_has_skipped_component(rel: &str, dest: bool, keep: FileKeep) -> bool {
    Path::new(rel).components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        is_ignored_dir(&name) || (dest && skips_dest_dir(&name, keep))
    })
}

/// A dest folder the walk leaves alone. `F00`..`F49` hold the iPod's music
/// (ours in `short_path` form, or Finder's): the audio walk must see them or
/// every synced track looks missing and is copied again; only the leftover
/// sweep leaves them alone.
fn skips_dest_dir(name: &str, keep: FileKeep) -> bool {
    if keep == FileKeep::Audio && is_apple_music_folder(&name.to_ascii_lowercase()) {
        return false;
    }
    is_preserved_dest(name)
}

fn keep_walk_entry(rel: &str, dest: bool, keep: FileKeep) -> bool {
    if rel_has_skipped_component(rel, dest, keep) {
        return false;
    }
    let name = rel_file_name(rel);
    if dest && is_preserved_dest(name) {
        return false;
    }
    match keep {
        FileKeep::Audio => is_audio(name),
        FileKeep::Unwanted => {
            if is_audio(name) {
                return false;
            }
            // Root MUSIC playlists are rewritten by playlist_dir; leave them.
            rel_is_nested(rel)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Fs,
    Adb,
    Mtp,
    /// A Zune over USB (`zune://<serial>`). It has no file system: tracks go
    /// on it as MTP objects, through `crate::zune`.
    Zune,
    /// A Walkman on Wi-Fi (`musicos://<serial>/sd`), read and written through
    /// `crate::musicos::player`.
    MusicOs,
}

const ZUNE_NO_FILES: &str = "a Zune has no files to read or write this way";

/// A folder a sync wrote: a copy, not the library.
pub fn is_synced_copy(dir: &Path) -> bool {
    dir.join(MANIFEST_NAME).is_file()
}

pub fn is_remote(path: &str) -> bool {
    path.starts_with("adb://")
        || path.starts_with("mtp://")
        || crate::zune::device::is_zune_path(path)
        || player::is_address(path)
}

thread_local! {
    static NETWORK_PREFIX: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Test seam. A path under this prefix is treated as a network mount.
#[cfg(test)]
pub(crate) fn set_network_prefix_for_test(prefix: Option<String>) {
    NETWORK_PREFIX.with(|slot| *slot.borrow_mut() = prefix);
}

/// SMB, UNC, mapped drives, and adb/mtp. Not the same as [`is_remote`]: a network
/// library is still a normal filesystem path and can be opened for header reads.
pub fn is_network_fs(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let forced = NETWORK_PREFIX.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|prefix| !prefix.is_empty() && path.starts_with(prefix.as_str()))
    });
    if forced || is_remote(path) {
        return true;
    }
    if path.starts_with("\\\\") || path.starts_with("//") {
        return true;
    }
    platform_network_mount(path)
}

fn platform_network_mount(path: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_REMOTE: u32 = 4;
        let root = volume::drive_root_of(path);
        if root.is_empty() {
            return false;
        }
        let wide: Vec<u16> = std::ffi::OsStr::new(&root)
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_REMOTE }
    }
    #[cfg(target_os = "macos")]
    {
        macos_statfs(&volume::drive_root_of(path))
            .is_some_and(|fs| (fs.f_flags as i64) & (libc::MNT_LOCAL as i64) == 0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        false
    }
}

/// What macOS says about the volume `path` is on.
#[cfg(target_os = "macos")]
pub(crate) fn macos_statfs(path: &str) -> Option<libc::statfs> {
    let path = std::ffi::CString::new(path).ok()?;
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(path.as_ptr(), &mut fs) } == 0).then_some(fs)
}

pub fn scheme(path: &str) -> Scheme {
    if path.starts_with("adb://") {
        Scheme::Adb
    } else if path.starts_with("mtp://") {
        Scheme::Mtp
    } else if crate::zune::device::is_zune_path(path) {
        Scheme::Zune
    } else if player::is_address(path) {
        Scheme::MusicOs
    } else {
        Scheme::Fs
    }
}

pub fn norm(path: &str) -> String {
    if is_remote(path) {
        path.replace('\\', "/").trim_end_matches('/').to_string()
    } else {
        fold_path(path)
    }
}

/// Comparison key for a path on this computer: Windows ignores case and the
/// kind of slash.
pub fn fold_path(path: &str) -> String {
    let p = PathBuf::from(path);
    #[cfg(windows)]
    {
        p.to_string_lossy().replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().into_owned()
    }
}

/// Catalog and manifest display path: NFC, original case, `/` separators.
pub fn display_rel(rel: &str) -> String {
    rel.split(['\\', '/'])
        .filter(|part| !part.is_empty())
        .map(|part| part.nfc().collect::<String>())
        .collect::<Vec<_>>()
        .join("/")
}

/// A path as its disk spells it, for opening a file by a name the catalog has.
///
/// An accented letter can be written as one character or as a letter and its
/// accent. The catalog has the first ([`display_rel`]). A share, and Windows,
/// may hold the second, and then not find the file by the first. A path that is
/// not there comes back as it is.
pub fn on_disk(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text.is_ascii() || is_remote(&text) {
        return path.to_path_buf();
    }
    let there = |p: &Path| fs::symlink_metadata(p).is_ok();
    let names = |dir: &Path| {
        let listed = fs::read_dir(dir).into_iter().flatten().flatten();
        listed
            .filter_map(|item| item.file_name().into_string().ok())
            .collect()
    };
    spelled(path, &there, &names).unwrap_or_else(|| path.to_path_buf())
}

fn spelled(
    path: &Path,
    there: &dyn Fn(&Path) -> bool,
    names: &dyn Fn(&Path) -> Vec<String>,
) -> Option<PathBuf> {
    if there(path) {
        return Some(path.to_path_buf());
    }
    let folder = spelled(path.parent()?, there, names)?;
    let name = path.file_name()?.to_str()?;
    let decomposed: String = name.nfd().collect();
    // both ways first: a listing takes a share longer than two questions
    let quick = [name, decomposed.as_str()].map(|n| folder.join(n));
    if let Some(found) = quick.into_iter().find(|p| there(p)) {
        return Some(found);
    }
    if name.is_ascii() {
        return None;
    }
    let mut listed = names(&folder).into_iter();
    let found = listed.find(|n| n.nfd().eq(decomposed.chars()))?;
    Some(folder.join(found))
}

/// Comparison key shared by Windows and macOS.
pub fn fold_rel(rel: &str) -> String {
    display_rel(rel).to_ascii_lowercase()
}

pub fn join(base: &str, parts: &[&str]) -> String {
    let extra: Vec<String> = parts
        .iter()
        .copied()
        .filter(|p| !p.is_empty())
        .map(|p| p.replace('\\', "/").trim_matches('/').to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if is_remote(base) {
        if extra.is_empty() {
            return base.trim_end_matches('/').to_string();
        }
        format!(
            "{}/{}",
            base.replace('\\', "/").trim_end_matches('/'),
            extra.join("/")
        )
    } else if extra.is_empty() {
        base.to_string()
    } else {
        let mut p = PathBuf::from(base);
        for part in extra {
            p.push(part);
        }
        p.to_string_lossy().into_owned()
    }
}

pub fn parent(path: &str) -> String {
    if is_remote(path) {
        let folded = path.replace('\\', "/");
        let folded = folded.trim_end_matches('/');
        match folded.rsplit_once('/') {
            Some((head, _)) if head.matches('/').count() > 2 => head.to_string(),
            Some((head, _)) => head.to_string(),
            None => path.to_string(),
        }
    } else {
        Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

#[cfg(test)]
thread_local! {
    static DRAWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test seam. While it is kept, asking a drive on this thread panics.
#[cfg(test)]
pub(crate) struct Drawing {
    before: bool,
}

#[cfg(test)]
impl Drawing {
    pub fn start() -> Self {
        Self {
            before: DRAWING.replace(true),
        }
    }
}

#[cfg(test)]
impl Drop for Drawing {
    fn drop(&mut self) {
        DRAWING.set(self.before);
    }
}

/// Called before a drive is asked anything, which can take seconds: not to be
/// done while drawing (see `tui/drives.rs`), nor when a scan is taken in
/// (`tui/scanned.rs`). Checked in tests only.
#[track_caller]
pub(crate) fn asks_a_drive(path: &str) {
    #[cfg(test)]
    assert!(!DRAWING.get(), "a drive was asked while drawing: {path}");
    let _ = path;
}

#[track_caller]
pub fn isdir(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    asks_a_drive(path);
    match scheme(path) {
        Scheme::Adb => adb_isdir(path),
        Scheme::Mtp => mtp_isdir(path),
        Scheme::Zune => crate::zune::device::present(path),
        Scheme::MusicOs => player::present(path),
        Scheme::Fs => Path::new(path).is_dir(),
    }
}

#[track_caller]
pub fn exists(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    asks_a_drive(path);
    match scheme(path) {
        Scheme::Adb => adb_exists(path),
        Scheme::Mtp => mtp_isdir(path),
        Scheme::Zune => crate::zune::device::present(path),
        Scheme::MusicOs => player::exists(path),
        Scheme::Fs => Path::new(path).exists(),
    }
}

pub fn serial(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    match scheme(path) {
        Scheme::Adb => {
            let rest = &path[6..];
            let id = rest.split('/').next().unwrap_or(rest);
            format!("adb-{id}")
        }
        Scheme::Mtp => {
            let rest = &path[6..];
            let id = rest.split('/').next().unwrap_or(rest);
            format!("mtp-{id}")
        }
        Scheme::Zune => crate::zune::device::serial_of(path)
            .map(|s| format!("{}{s}", crate::zune::device::SERIAL_PREFIX))
            .unwrap_or_default(),
        Scheme::MusicOs => player::volume_serial(path),
        Scheme::Fs => volume::get_volume_serial(path),
    }
}

pub fn label(path: &str) -> String {
    match scheme(path) {
        Scheme::Adb => "adb".into(),
        Scheme::Mtp => "WALKMAN".into(),
        Scheme::Zune => crate::zune::device::model(path)
            .map_or("Zune", |m| m.name())
            .into(),
        Scheme::MusicOs => player::label(path),
        Scheme::Fs => volume::volume_label_for(path),
    }
}

#[track_caller]
pub fn disk_usage(path: &str) -> Option<(u64, u64)> {
    if path.is_empty() {
        return None;
    }
    asks_a_drive(path);
    match scheme(path) {
        Scheme::Fs => fs2_usage(path),
        Scheme::Mtp => mtp_disk_usage(path),
        Scheme::Adb => adb_disk_usage(path),
        Scheme::Zune => crate::zune::device::disk_usage(path),
        Scheme::MusicOs => player::disk_usage(path),
    }
}

/// Drop a cached ADB/MTP capacity row so the next `disk_usage` hits the device.
pub fn invalidate_disk_usage(path: &str) {
    if path.is_empty() {
        return;
    }
    match scheme(path) {
        Scheme::Adb => {
            let key = fold_path(path);
            if let Ok(mut cache) = ADB_USAGE.lock() {
                cache.retain(|(k, _)| k != &key);
            }
        }
        Scheme::Mtp => invalidate_mtp_usage(path),
        Scheme::Zune => crate::zune::device::invalidate_disk_usage(path),
        Scheme::MusicOs => player::invalidate_disk_usage(path),
        Scheme::Fs => {}
    }
}

/// Re-read volume capacity after dest files change. Safe to call from a worker
/// after copies/deletes finish (not during an in-flight `adb push`).
pub fn refresh_disk_usage(path: &str) -> Option<(u64, u64)> {
    invalidate_disk_usage(path);
    disk_usage(path)
}

fn invalidate_mtp_usage(path: &str) {
    #[cfg(windows)]
    {
        let Some((device, _)) = parse_mtp(path) else {
            return;
        };
        if let Ok(mut cache) = MTP_USAGE.lock() {
            if cache.as_ref().is_some_and(|hit| hit.device == device) {
                *cache = None;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn fs2_usage(path: &str) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut free = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
        if ok == 0 {
            None
        } else {
            Some((total, free))
        }
    }
    // not `statvfs`: on macOS it counts blocks in 32 bits, so a share with 1 KB
    // blocks reads wrong from 4 TB on, and a drive with 4 KB ones from 16 TB
    #[cfg(target_os = "macos")]
    {
        let fs = macos_statfs(path)?;
        let block = u64::from(fs.f_bsize);
        Some((
            fs.f_blocks.saturating_mul(block),
            fs.f_bavail.saturating_mul(block),
        ))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let path = std::ffi::CString::new(path).ok()?;
        let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut fs) } != 0 {
            return None;
        }
        let block = fs.f_frsize as u64;
        Some((
            (fs.f_blocks as u64).saturating_mul(block),
            (fs.f_bavail as u64).saturating_mul(block),
        ))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

/// How many songs are under `root`, counting no more than `max` and for no
/// longer than `time`. True: that was all of them.
pub fn count_audio(root: &str, max: usize, time: std::time::Duration) -> (usize, bool) {
    let started = std::time::Instant::now();
    let mut stack = vec![PathBuf::from(root)];
    let mut found = 0;
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if found >= max || started.elapsed() > time {
                return (found, false);
            }
            let name = item.file_name().to_string_lossy().into_owned();
            match item.file_type() {
                Ok(t) if t.is_dir() && !is_ignored_dir(&name) => stack.push(item.path()),
                Ok(t) if t.is_file() && is_audio(&name) => found += 1,
                _ => {}
            }
        }
    }
    (found, true)
}

pub fn walk_files(root: &str, dest: bool) -> Vec<(String, u64, f64)> {
    let _span = crate::trace::span("storage.walk_files");
    walk_entries(root, dest, FileKeep::Audio)
}

/// Nested files on dest MUSIC that are not audio (cover art, sidecars, nested
/// playlists), with their sizes. What the plan does not want of them is left over.
/// Root-level `.m3u`/`.m3u8` and preserved `cinder_*` / likes / scrobble files are omitted.
pub fn walk_dest_unwanted(root: &str) -> Vec<(String, u64)> {
    walk_entries(root, true, FileKeep::Unwanted)
        .into_iter()
        .map(|(rel, size, _)| (rel, size))
        .collect()
}

/// The songs on a player. One on Wi-Fi gives all of them or an error, and what
/// [`walk_dest_unwanted`] says after it is from the same look.
pub fn walk_player(root: &str) -> io::Result<Vec<(String, u64, f64)>> {
    if scheme(root) == Scheme::MusicOs {
        asks_a_drive(root);
        player::walk(root)?;
    }
    Ok(walk_files(root, true))
}

/// Makes sure that the app's record on a player can be read, or that it has
/// none. For one on a drive that is not asked: see [`crate::manifest`].
pub fn know_record(root: &str) -> io::Result<()> {
    match scheme(root) {
        Scheme::MusicOs => {
            asks_a_drive(root);
            if !player::present(root) {
                return Err(io::Error::other("the Walkman went away"));
            }
            player::know_record(root)
        }
        Scheme::Fs | Scheme::Adb | Scheme::Mtp | Scheme::Zune => Ok(()),
    }
}

/// Bytes in the trash of a Walkman on Wi-Fi.
pub fn in_trash(path: &str) -> Option<u64> {
    asks_a_drive(path);
    player::in_trash(path)
}

/// The serial by cable of the SD card that is usually in a Walkman on Wi-Fi.
pub fn usual_card(path: &str) -> Option<String> {
    player::usual_card(path)
}

/// Works out whether that card is in, after [`walk_player`], from the files the
/// catalog has of it.
pub fn compare_card(path: &str, usual: &std::collections::HashSet<String>) {
    player::compare_card(path, usual);
}

/// Whether another SD card is in a Walkman on Wi-Fi than the one seen by cable.
pub fn has_other_card(path: &str) -> bool {
    player::has_other_card(path)
}

fn wifi_walk(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    let listed = player::walked(root);
    let files = listed.iter().map(|f| {
        let rel = f.rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        (rel, f.size, f.mtime as f64)
    });
    files
        .filter(|(rel, _, _)| keep_walk_entry(rel, dest, keep))
        .collect()
}

fn walk_entries(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    match scheme(root) {
        Scheme::Adb => adb_walk(root, dest, keep),
        Scheme::Mtp => mtp_walk(root, dest, keep),
        // Phase 2 lists a Zune's tracks from its library database instead.
        Scheme::Zune => Vec::new(),
        Scheme::MusicOs => wifi_walk(root, dest, keep),
        Scheme::Fs => walk_fs(root, dest, keep),
    }
}

fn walk_fs(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    let mut entries = Vec::new();
    let root_path = Path::new(root);
    if !root_path.is_dir() {
        return entries;
    }
    let mut stack = vec![root_path.to_path_buf()];
    while let Some(current) = stack.pop() {
        // in the library, a folder a sync wrote is a copy of what is there
        if !dest && current != root_path && is_synced_copy(&current) {
            continue;
        }
        let Ok(read) = fs::read_dir(&current) else {
            continue;
        };
        for item in read.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if is_ignored_dir(&name) || (dest && skips_dest_dir(&name, keep)) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(root_path)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned();
                if !keep_walk_entry(&rel, dest, keep) {
                    continue;
                }
                let Ok(meta) = item.metadata() else {
                    continue;
                };
                let mtime = clock::modified(&meta).as_secs_f64();
                entries.push((rel, meta.len(), mtime));
            }
        }
    }
    entries
}

/// What [`walk_source_dirs`] found.
#[derive(Debug, Default)]
pub struct DirWalk {
    /// Audio files in folders that changed (or that had no saved time).
    pub files: Vec<(String, u64, f64)>,
    /// Pictures and `.nfo` files in the same folders ([`is_companion`]).
    pub companions: Vec<(String, u64, f64)>,
    /// Folded rel of each folder whose files were not read: its modified time
    /// matches the saved one, so its files are the catalog's.
    pub unchanged: Vec<String>,
    /// (folded rel, modified time, rel) of every folder seen, to save for
    /// next time. A time too close to the walk (or unknown) is saved as 0 so
    /// the folder is read again, but the folder itself is always saved.
    pub dirs: Vec<(String, f64, String)>,
    /// Folded rel of each folder that could not be listed (a network share
    /// dropping a request). Its files and subfolders are the catalog's: a
    /// failed listing must never read as deleted files.
    pub failed: Vec<String>,
    /// Folded rel of each audio file that was listed but could not be read
    /// (on SMB, a name ending in a dot). It keeps its catalog row, if any.
    pub unreadable: Vec<String>,
    /// Folders this computer cannot tell apart. They are not read, and what
    /// is under them is the catalog's.
    pub twins: Vec<CaseTwins>,
    /// Folders listed, and folders taken as unchanged without a listing.
    pub listed: usize,
    pub not_listed: usize,
}

/// Folders side by side whose names differ only in case, on a share that
/// tells them apart and a computer that does not: a Mac opens the same one of
/// them by every name, and which one that is changes from minute to minute.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CaseTwins {
    /// Path under the library of each, sorted.
    pub names: Vec<String>,
}

impl CaseTwins {
    /// Whether this folded path is one of the folders or in one.
    pub fn holds(&self, folded: &str) -> bool {
        self.names.iter().any(|name| {
            folded
                .strip_prefix(fold_rel(name).as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }
}

impl std::fmt::Display for CaseTwins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.names.join(" / "))
    }
}

/// Whether two names lead to one folder. When that cannot be found out they
/// are taken to: such a folder keeps its songs in the catalog, while one read
/// wrongly would lose them.
#[cfg(unix)]
fn one_folder(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |path| fs::metadata(path).map(|m| (m.dev(), m.ino()));
    match (id(a), id(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => true,
    }
}

/// Windows gives no id without opening the folder.
#[cfg(not(unix))]
fn one_folder(_: &Path, _: &Path) -> bool {
    true
}

/// (path, folded rel, rel, modified time; below 0: not read yet)
type SubDir = (PathBuf, String, String, f64);

/// Take the folders that cannot be told apart out of a folder's subfolders.
fn take_case_twins(subdirs: &mut Vec<SubDir>) -> Vec<CaseTwins> {
    let mut by_name: std::collections::HashMap<String, Vec<&SubDir>> =
        std::collections::HashMap::new();
    for dir in subdirs.iter() {
        // capitals outside ASCII too, which `fold_rel` keeps apart
        by_name.entry(dir.1.to_lowercase()).or_default().push(dir);
    }
    let mut twins: Vec<CaseTwins> = by_name
        .into_values()
        .filter(|same| {
            let mut rest = same.as_slice();
            std::iter::from_fn(|| {
                let (first, others) = rest.split_first()?;
                rest = others;
                Some(others.iter().any(|d| one_folder(&first.0, &d.0)))
            })
            .any(|same| same)
        })
        .map(|same| {
            let mut names: Vec<String> = same.iter().map(|d| display_rel(&d.2)).collect();
            names.sort();
            CaseTwins { names }
        })
        .collect();
    twins.sort_by(|a, b| a.names.cmp(&b.names));
    subdirs.retain(|d| !twins.iter().any(|t| t.holds(&d.1)));
    twins
}

/// List a folder whole, or not at all: an error part way through would drop
/// entries. A busy share refuses requests in bursts, so it is tried again
/// after a short and then a longer pause.
fn list_dir(path: &Path) -> Option<Vec<fs::DirEntry>> {
    for pause_ms in [0, 100, 500] {
        if pause_ms > 0 {
            std::thread::sleep(Duration::from_millis(pause_ms));
        }
        if let Ok(read) = fs::read_dir(path) {
            let listed: Result<Vec<_>, _> = read.collect();
            if let Ok(items) = listed {
                return Some(items);
            }
        }
    }
    None
}

/// Seconds a folder's time must be older than the walk to be saved. FAT and
/// SMB keep times to 2 s, so a file added just after the folder was read
/// could leave the time unchanged.
const DIR_SETTLE_SECS: f64 = 3.0;

/// A folder from the last walk: its saved time (0 = always read it again)
/// and its path under the root as the disk spells it.
#[derive(Debug, Clone, Default)]
pub struct PrevDir {
    pub mtime: f64,
    pub rel: String,
}

/// Walk a local library, reading files only in folders whose modified time
/// differs from `prev_dirs` (folded rel → saved folder). Adding, removing or
/// renaming a file or subfolder changes its folder's time; editing a file in
/// place does not, so a full walk is still needed now and then.
///
/// With `trust_children`, the saved folders are a complete list from an
/// earlier walk, so a folder whose time is unchanged is not listed at all:
/// its subfolders are the saved ones and each is only stat'd. On a network
/// share that turns a listing plus a stat per subfolder into one stat per
/// folder. Without it every folder is listed, one level at a time.
pub fn walk_source_dirs(
    root: &str,
    prev_dirs: &std::collections::HashMap<String, PrevDir>,
    trust_children: bool,
) -> DirWalk {
    use rayon::prelude::*;
    let mut out = DirWalk::default();
    let root_path = Path::new(root);
    let Ok(root_meta) = fs::metadata(root_path) else {
        return out;
    };
    if !root_meta.is_dir() {
        return out;
    }
    let started = clock::now().as_secs_f64();
    // saved subfolders of each saved folder: (folded rel, rel)
    let mut children: std::collections::HashMap<&str, Vec<(String, String)>> =
        std::collections::HashMap::new();
    if trust_children {
        for (folded, prev) in prev_dirs {
            if folded.is_empty() {
                continue;
            }
            let parent = folded.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            children
                .entry(parent)
                .or_default()
                .push((folded.clone(), prev.rel.clone()));
        }
    }
    let mut level: Vec<SubDir> = vec![(
        root_path.to_path_buf(),
        String::new(),
        String::new(),
        clock::modified(&root_meta).as_secs_f64(),
    )];
    // A share answers a few requests at once; more only queue on the server.
    let threads = if is_network_fs(root) { 8 } else { 0 };
    let Ok(mut pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else {
        return out;
    };
    // A share refuses some listings while busy that it answers when asked
    // alone: those folders get one more pass, one at a time, at the end.
    let mut retry: Vec<SubDir> = Vec::new();
    let mut last_pass = false;
    loop {
        if level.is_empty() {
            if last_pass || retry.is_empty() {
                break;
            }
            last_pass = true;
            level = std::mem::take(&mut retry);
            match rayon::ThreadPoolBuilder::new().num_threads(1).build() {
                Ok(single) => pool = single,
                Err(_) => {
                    for (_, folded, rel, _) in level {
                        out.dirs.push((folded.clone(), 0.0, rel));
                        out.failed.push(folded);
                    }
                    break;
                }
            }
        }
        struct Visit {
            path: PathBuf,
            folded: String,
            rel: String,
            mtime: f64,
            same: bool,
            listed: bool,
            files: Vec<(String, u64, f64)>,
            companions: Vec<(String, u64, f64)>,
            subdirs: Vec<SubDir>,
            twins: Vec<CaseTwins>,
            unreadable: Vec<String>,
            failed: bool,
            /// Written by a sync: none of it is the library's.
            copy: bool,
        }
        let batch = std::mem::take(&mut level);
        let visits: Vec<Visit> = pool.install(|| {
            batch
                .into_par_iter()
                .map(|(path, folded, rel, mtime)| {
                    // each folder reads its own time, in parallel, rather than
                    // its parent reading every child's one after another
                    let mtime = if mtime < 0.0 {
                        fs::metadata(&path)
                            .map(|m| clock::modified(&m).as_secs_f64())
                            .unwrap_or(0.0)
                    } else {
                        mtime
                    };
                    // a folder that did not change is not listed, so one named
                    // as a sync names it is asked for a manifest
                    let mut copy = !rel.is_empty()
                        && path
                            .file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case("music"))
                        && is_synced_copy(&path);
                    let same = !copy
                        && mtime > 0.0
                        && prev_dirs
                            .get(&folded)
                            .is_some_and(|prev| (prev.mtime - mtime).abs() < 1e-6);
                    let mut visit = Visit {
                        path,
                        folded,
                        rel,
                        mtime,
                        same,
                        listed: false,
                        files: Vec::new(),
                        companions: Vec::new(),
                        subdirs: Vec::new(),
                        twins: Vec::new(),
                        unreadable: Vec::new(),
                        failed: false,
                        copy,
                    };
                    if copy {
                        return visit;
                    }
                    if same && trust_children {
                        // unchanged: the same files and subfolders as last time
                        for (child_fold, child_rel) in
                            children.get(visit.folded.as_str()).into_iter().flatten()
                        {
                            visit.subdirs.push((
                                root_path.join(child_rel),
                                child_fold.clone(),
                                child_rel.clone(),
                                -1.0,
                            ));
                        }
                        return visit;
                    }
                    visit.listed = true;
                    let Some(items) = list_dir(&visit.path) else {
                        visit.failed = true;
                        return visit;
                    };
                    copy = !visit.rel.is_empty()
                        && items.iter().any(|i| i.file_name() == MANIFEST_NAME);
                    if copy {
                        visit.copy = true;
                        visit.same = false;
                        return visit;
                    }
                    for item in items {
                        let Ok(ft) = item.file_type() else {
                            continue;
                        };
                        let name = item.file_name().to_string_lossy().into_owned();
                        let child_rel = if visit.rel.is_empty() {
                            name.clone()
                        } else {
                            format!("{}/{name}", visit.rel)
                        };
                        if ft.is_dir() {
                            if is_ignored_dir(&name) {
                                continue;
                            }
                            let child = if visit.folded.is_empty() {
                                fold_rel(&name)
                            } else {
                                format!("{}/{}", visit.folded, fold_rel(&name))
                            };
                            visit.subdirs.push((item.path(), child, child_rel, -1.0));
                        } else if ft.is_file() && !same {
                            let rel = child_rel;
                            let companion = is_companion(&name);
                            if !companion && !keep_walk_entry(&rel, false, FileKeep::Audio) {
                                continue;
                            }
                            let found = match companion {
                                true => &mut visit.companions,
                                false => &mut visit.files,
                            };
                            match item.metadata() {
                                Ok(meta) => found.push((
                                    rel,
                                    meta.len(),
                                    clock::modified(&meta).as_secs_f64(),
                                )),
                                Err(_) => visit.unreadable.push(fold_rel(&rel)),
                            }
                        }
                    }
                    #[cfg(test)]
                    stand_in::add_names(&mut visit.subdirs, &visit.path);
                    visit.twins = take_case_twins(&mut visit.subdirs);
                    visit
                })
                .collect()
        });
        for v in visits {
            out.unreadable.extend(v.unreadable);
            if v.listed {
                out.listed += 1;
            } else {
                out.not_listed += 1;
            }
            if v.failed {
                if last_pass {
                    // kept with no time, so the next walk lists it again and
                    // a parent that did not change never loses it
                    out.dirs.push((v.folded.clone(), 0.0, v.rel));
                    out.failed.push(v.folded);
                } else {
                    retry.push((v.path, v.folded, v.rel, v.mtime));
                }
                continue;
            }
            if v.same {
                out.unchanged.push(v.folded.clone());
            }
            // every folder is saved, so the list stays complete; one too new
            // to trust (or with no time) is saved with none and read again, as
            // is one that holds twins, to see when they are gone
            for name in v.twins.iter().flat_map(|t| &t.names) {
                out.dirs.push((fold_rel(name), 0.0, name.clone()));
            }
            let settled = !v.copy
                && v.twins.is_empty()
                && v.mtime > 0.0
                && started - v.mtime > DIR_SETTLE_SECS;
            out.dirs
                .push((v.folded, if settled { v.mtime } else { 0.0 }, v.rel));
            out.files.extend(v.files);
            out.companions.extend(v.companions);
            out.twins.extend(v.twins);
            level.extend(v.subdirs);
        }
    }
    distrust_case_twins(&mut out.dirs);
    out
}

/// A share as a Mac sees it, without one: a folder at the top of a library
/// has a second name, which leads to the same folder.
#[cfg(test)]
pub(crate) mod stand_in {
    use super::*;
    use std::sync::Mutex;

    /// (library root, the name added, the folder it leads to)
    static NAMES: Mutex<Vec<(PathBuf, String, PathBuf)>> = Mutex::new(Vec::new());

    pub fn second_name(root: &Path, name: &str, leads_to: &Path) {
        let row = (root.to_path_buf(), name.into(), leads_to.to_path_buf());
        NAMES.lock().unwrap().push(row);
    }

    pub(super) fn add_names(subdirs: &mut Vec<SubDir>, dir: &Path) {
        for (root, name, leads_to) in NAMES.lock().unwrap().iter() {
            if root == dir {
                subdirs.push((leads_to.clone(), fold_rel(name), name.clone(), -1.0));
            }
        }
    }

    /// A library with `Other/Album/1.flac` and, on the server, two folders
    /// `Mae` and `mae`: `one` has `Morning/1.flac` and `2.flac`, `two` has
    /// `Evening/1.flac`. Both names lead to the one that is shown.
    pub struct TwinShare(tempfile::TempDir);

    impl TwinShare {
        pub fn new() -> Self {
            let share = Self(tempfile::tempdir().unwrap());
            for song in [
                "one/Morning/1.flac",
                "one/Morning/2.flac",
                "two/Evening/1.flac",
                "Music/Other/Album/1.flac",
            ] {
                let song = share.path(song);
                fs::create_dir_all(song.parent().unwrap()).unwrap();
                fs::write(song, [0u8; 10]).unwrap();
            }
            share.show("one");
            share.two_names();
            share
        }

        pub fn path(&self, rel: &str) -> PathBuf {
            self.0.path().join(rel)
        }

        /// The library folder.
        pub fn root(&self) -> String {
            self.path("Music").to_string_lossy().into_owned()
        }

        /// Both names now lead to this one of the server's folders.
        pub fn show(&self, server: &str) {
            let seen = self.path("Music/Mae");
            for away in ["one", "two"].map(|s| self.path(s)) {
                if !away.exists() && seen.exists() {
                    fs::rename(&seen, away).unwrap();
                }
            }
            fs::rename(self.path(server), &seen).unwrap();
        }

        pub fn two_names(&self) {
            second_name(&self.path("Music"), "mae", &self.path("Music/Mae"));
        }

        /// The server has only the folder that is shown.
        pub fn one_name(&self) {
            let root = self.path("Music");
            NAMES.lock().unwrap().retain(|(r, _, _)| *r != root);
        }
    }

    impl Drop for TwinShare {
        fn drop(&mut self) {
            self.one_name();
        }
    }
}

/// On a case-sensitive share "CAKE" and "Cake" are two folders with one
/// folded key, and the saved list keeps only one spelling per key. Such a
/// folder and its parent are saved with no time, so they are always listed
/// and both spellings found, rather than one taken from the saved list.
fn distrust_case_twins(dirs: &mut [(String, f64, String)]) {
    let mut count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (folded, _, _) in dirs.iter() {
        *count.entry(folded.as_str()).or_default() += 1;
    }
    let mut distrust: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (folded, n) in count {
        if n > 1 {
            distrust.insert(folded.to_string());
            distrust.insert(
                folded
                    .rsplit_once('/')
                    .map(|(p, _)| p.to_string())
                    .unwrap_or_default(),
            );
        }
    }
    for (folded, mtime, _) in dirs.iter_mut() {
        if distrust.contains(folded.as_str()) {
            *mtime = 0.0;
        }
    }
}

#[track_caller]
pub fn read_text(path: &str) -> io::Result<String> {
    asks_a_drive(path);
    match scheme(path) {
        Scheme::Fs => fs::read_to_string(path),
        Scheme::Adb => adb_read(path),
        Scheme::Mtp => Err(io::Error::other("mtp read not implemented in rust path")),
        Scheme::Zune => Err(io::Error::other(ZUNE_NO_FILES)),
        Scheme::MusicOs => player::read_text(path),
    }
}

/// Writing is asked of a [`target::Target`].
fn write_text(path: &str, body: &str) -> io::Result<()> {
    match scheme(path) {
        Scheme::Fs => {
            if let Some(dir) = Path::new(path).parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(path, body)
        }
        Scheme::Adb => adb_write(path, body),
        Scheme::Mtp => Err(io::Error::other("mtp write not implemented in rust path")),
        Scheme::Zune => Err(io::Error::other(ZUNE_NO_FILES)),
        Scheme::MusicOs => player::write_text(path, body),
    }
}

fn remove(path: &str) -> io::Result<()> {
    match scheme(path) {
        Scheme::Fs => fs::remove_file(path),
        Scheme::Adb => adb_remove(path),
        Scheme::Mtp => Err(io::Error::other("mtp remove not implemented")),
        Scheme::Zune => Err(io::Error::other(ZUNE_NO_FILES)),
        Scheme::MusicOs => player::remove(path),
    }
}

/// A file on this computer or a mounted drive, as its disk spells it.
pub fn local_file(path: &str) -> Option<PathBuf> {
    if is_remote(path) {
        None
    } else {
        Some(on_disk(Path::new(path)))
    }
}

/// Whether an error says that a Walkman on Wi-Fi is gone, so that nothing after
/// it can work either.
pub fn is_lost(e: &io::Error) -> bool {
    player::is_lost(e)
}

/// Two paths for which this is the same are one file on a player's card.
pub fn same_on_card(rel: &str) -> String {
    player::same_on_card(rel)
}

/// The size of a file that a sync just moved on a player.
pub fn moved_size(path: &str) -> Option<u64> {
    match scheme(path) {
        Scheme::Fs => fs::metadata(path).ok().map(|m| m.len()),
        Scheme::MusicOs => player::size(path),
        Scheme::Adb | Scheme::Mtp | Scheme::Zune => None,
    }
}

pub fn now_mtime(path: &str) -> f64 {
    let at = fs::metadata(path).map_or_else(|_| clock::now(), |m| clock::modified(&m));
    at.as_secs_f64()
}

fn adb_bin() -> String {
    crate::adb::adb_bin()
}

fn parse_adb(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("adb://")?;
    let (serial, path) = rest.split_once('/')?;
    Some((serial.to_string(), format!("/{path}")))
}

fn adb_command() -> Command {
    #[allow(unused_mut)] // only Windows sets creation flags
    let mut cmd = Command::new(adb_bin());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn adb_shell(serial: &str, command: &str) -> String {
    adb_command()
        .args(["-s", serial, "shell", command])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n"))
        .unwrap_or_default()
}

fn df_block_bytes(header: &str) -> u64 {
    let h = header.to_ascii_lowercase();
    if h.contains("512-blocks") || h.contains("512-byte") {
        512
    } else {
        1024
    }
}

/// POSIX `df -P` reports 512-byte blocks; `df -kP` reports 1024-byte blocks.
fn parse_df_p(raw: &str) -> Option<(u64, u64)> {
    let mut unit = 1024u64;
    let mut data: Option<&str> = None;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.to_ascii_lowercase().starts_with("filesystem") {
            unit = df_block_bytes(t);
            continue;
        }
        data = Some(t);
    }
    let cols: Vec<&str> = data?.split_whitespace().collect();
    if cols.len() < 4 {
        return None;
    }
    let total = cols[1].parse::<u64>().ok()?.saturating_mul(unit);
    let free = cols[3].parse::<u64>().ok()?.saturating_mul(unit);
    (total > 0).then_some((total, free))
}

struct AdbUsageCache {
    total: u64,
    free: u64,
    at: Instant,
}

const REMOTE_STAT_TTL: Duration = Duration::from_secs(30);

static ADB_USAGE: Mutex<Vec<(String, AdbUsageCache)>> = Mutex::new(Vec::new());

struct AdbDirCache {
    present: bool,
    at: Instant,
}

static ADB_DIR: Mutex<Vec<(String, AdbDirCache)>> = Mutex::new(Vec::new());

fn adb_disk_usage(uri: &str) -> Option<(u64, u64)> {
    let key = fold_path(uri);
    if let Ok(cache) = ADB_USAGE.lock() {
        if let Some((_, hit)) = cache.iter().find(|(k, _)| k == &key) {
            if hit.at.elapsed() < REMOTE_STAT_TTL {
                return Some((hit.total, hit.free));
            }
        }
    }
    let (serial, path) = parse_adb(uri)?;
    let raw = adb_shell(&serial, &format!("df -kP \"{path}\" 2>/dev/null"));
    let (total, free) = parse_df_p(&raw).or_else(|| {
        parse_df_p(&adb_shell(
            &serial,
            &format!("df -P \"{path}\" 2>/dev/null"),
        ))
    })?;
    if let Ok(mut cache) = ADB_USAGE.lock() {
        cache.retain(|(k, _)| k != &key);
        cache.push((
            key,
            AdbUsageCache {
                total,
                free,
                at: Instant::now(),
            },
        ));
        if cache.len() > 8 {
            cache.remove(0);
        }
    }
    Some((total, free))
}

fn adb_cached_dir(uri: &str) -> bool {
    let key = fold_path(uri);
    if let Ok(cache) = ADB_DIR.lock() {
        if let Some((_, hit)) = cache.iter().find(|(k, _)| k == &key) {
            if hit.at.elapsed() < REMOTE_STAT_TTL {
                return hit.present;
            }
        }
    }
    let Some((serial, path)) = parse_adb(uri) else {
        return false;
    };
    let present =
        adb_shell(&serial, &format!("if [ -d \"{path}\" ]; then echo 1; fi")).trim() == "1";
    if let Ok(mut cache) = ADB_DIR.lock() {
        cache.retain(|(k, _)| k != &key);
        cache.push((
            key,
            AdbDirCache {
                present,
                at: Instant::now(),
            },
        ));
        if cache.len() > 8 {
            cache.remove(0);
        }
    }
    present
}

fn adb_isdir(uri: &str) -> bool {
    adb_cached_dir(uri)
}

fn adb_exists(uri: &str) -> bool {
    let Some((serial, path)) = parse_adb(uri) else {
        return false;
    };
    adb_shell(&serial, &format!("if [ -e \"{path}\" ]; then echo 1; fi")).trim() == "1"
}

fn adb_read(uri: &str) -> io::Result<String> {
    let (serial, path) = parse_adb(uri).ok_or_else(|| io::Error::other("bad adb uri"))?;
    let out = adb_command()
        .args(["-s", &serial, "exec-out", "cat", &path])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("adb cat failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn adb_write(uri: &str, body: &str) -> io::Result<()> {
    let (serial, path) = parse_adb(uri).ok_or_else(|| io::Error::other("bad adb uri"))?;
    let tmp = std::env::temp_dir().join("media-ferry-adb.tmp");
    fs::write(&tmp, body)?;
    let status = adb_command()
        .args(["-s", &serial, "push", &tmp.to_string_lossy(), &path])
        .status()?;
    let _ = fs::remove_file(&tmp);
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("adb push failed"))
    }
}

fn adb_remove(uri: &str) -> io::Result<()> {
    let (serial, path) = parse_adb(uri).ok_or_else(|| io::Error::other("bad adb uri"))?;
    adb_shell(&serial, &format!("rm -f \"{path}\""));
    Ok(())
}

fn parse_adb_stat_listing(
    raw: &str,
    root: &str,
    dest: bool,
    keep: FileKeep,
) -> Vec<(String, u64, f64)> {
    let prefix = format!("{}/", root.trim_end_matches('/'));
    let mut entries = Vec::new();
    for line in raw.lines() {
        let mut parts = line.trim().splitn(3, ' ');
        let Some(size_s) = parts.next() else { continue };
        let Some(mtime_s) = parts.next() else {
            continue;
        };
        let Some(abs_path) = parts.next() else {
            continue;
        };
        let Ok(size) = size_s.parse::<u64>() else {
            continue;
        };
        let mtime = mtime_s.parse::<f64>().unwrap_or(0.0);
        let rel = if let Some(stripped) = abs_path.strip_prefix(&prefix) {
            stripped.to_string()
        } else if abs_path == root || abs_path == root.trim_end_matches('/') {
            continue;
        } else {
            Path::new(abs_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let rel = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        if rel.is_empty() || !keep_walk_entry(&rel, dest, keep) {
            continue;
        }
        entries.push((rel, size, mtime));
    }
    entries
}

fn adb_walk(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    let Some((serial, path)) = parse_adb(root) else {
        return Vec::new();
    };
    let stat_out = adb_shell(
        &serial,
        &format!(
            "toybox find \"{path}\" -type f -exec toybox stat -c \"%s %Y %n\" {{}} + 2>/dev/null"
        ),
    );
    let mut entries = parse_adb_stat_listing(&stat_out, &path, dest, keep);
    if !entries.is_empty() {
        return entries;
    }
    let listing = adb_shell(
        &serial,
        &format!("find \"{path}\" -type f -printf '%P\\t%s\\t%T@\\n' 2>/dev/null"),
    );
    entries = parse_mtp_walk_output(&listing)
        .into_iter()
        .filter(|(rel, _, _)| keep_walk_entry(rel, dest, keep))
        .collect();
    entries
}

pub fn detect_android_mounts() -> (String, String) {
    let adb = detect_adb();
    if !adb.0.is_empty() || !adb.1.is_empty() {
        return adb;
    }
    detect_mtp()
}

/// `ro.product.model` of the Android player at `adb://<serial>/…`.
pub fn adb_model(serial: &str) -> String {
    adb_shell(serial, "getprop ro.product.model")
        .trim()
        .to_string()
}

fn looks_like_walkman_model(model: &str) -> bool {
    let upper = model.to_ascii_uppercase();
    upper.starts_with("NW-") || upper.contains("WALKMAN") || upper.contains("ZX")
}

fn looks_like_sd_storage(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "emulated" | "self" | "sdcard0" | "sdcard1") {
        return false;
    }
    if lower.contains("sd") {
        return true;
    }
    let b = name.as_bytes();
    b.len() == 9
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_hexdigit())
}

fn detect_adb() -> (String, String) {
    if !crate::adb::worth_asking() {
        return (String::new(), String::new());
    }
    let output = adb_command().arg("devices").output().ok();
    let Some(output) = output else {
        return (String::new(), String::new());
    };
    if !output.status.success() {
        return (String::new(), String::new());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut serials = Vec::new();
    for line in text.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let Some(id) = parts.next() else { continue };
        let Some(state) = parts.next() else { continue };
        if state == "device" {
            serials.push(id.to_string());
        }
    }
    let mut chosen = String::new();
    for serial in &serials {
        let model = adb_shell(serial, "getprop ro.product.model");
        if looks_like_walkman_model(&model) {
            chosen = serial.clone();
            break;
        }
        if serials.len() == 1 {
            chosen = serial.clone();
        }
    }
    if chosen.is_empty() {
        return (String::new(), String::new());
    }
    // The first Music folder that exists; failing both, make the first.
    const INTERNAL: [&str; 2] = ["/sdcard/Music", "/storage/emulated/0/Music"];
    let existing = INTERNAL.into_iter().find(|candidate| {
        adb_shell(
            &chosen,
            &format!("if [ -d \"{candidate}\" ]; then echo 1; fi"),
        )
        .trim()
            == "1"
    });
    let candidate = existing.unwrap_or_else(|| {
        adb_shell(&chosen, &format!("mkdir -p \"{}\"", INTERNAL[0]));
        INTERNAL[0]
    });
    let internal = format!("adb://{chosen}{candidate}");
    let mut sd = String::new();
    let listing = adb_shell(&chosen, "ls /storage 2>/dev/null");
    for name in listing.split_whitespace() {
        if !looks_like_sd_storage(name) {
            continue;
        }
        let music = format!("/storage/{name}/Music");
        let probe = format!("if [ -d \"{music}\" ] || [ -d \"/storage/{name}\" ]; then echo 1; fi");
        if adb_shell(&chosen, &probe).trim() == "1" {
            adb_shell(&chosen, &format!("mkdir -p \"{music}\""));
            sd = format!("adb://{chosen}{music}");
            break;
        }
    }
    (internal, sd)
}

/// Parse Explorer "This PC" MTP listing: `DEVICE\\tstorage\\tstorage...`.
pub fn parse_mtp_listing(raw: &str) -> (String, String) {
    let mut internal = String::new();
    let mut sd = String::new();
    for line in raw.lines() {
        let mut parts = line.split('\t').map(str::trim).filter(|s| !s.is_empty());
        let Some(device) = parts.next() else {
            continue;
        };
        let names: Vec<&str> = parts.collect();
        if names.is_empty() {
            continue;
        }
        for name in &names {
            let music = format!("mtp://{device}/{name}/Music");
            let lower = name.to_ascii_lowercase();
            if lower.contains("internal") || lower.contains("shared") || lower == "phone" {
                internal = music;
            } else {
                sd = music;
            }
        }
        if internal.is_empty() {
            internal = format!("mtp://{device}/{}/Music", names[0]);
        }
        if !internal.is_empty() {
            break;
        }
    }
    (internal, sd)
}

fn detect_mtp() -> (String, String) {
    #[cfg(windows)]
    {
        detect_mtp_windows()
    }
    #[cfg(not(windows))]
    {
        (String::new(), String::new())
    }
}

#[cfg(windows)]
fn powershell_output(script: &str) -> Option<String> {
    powershell_invoke(["-NoProfile", "-STA", "-Command", script])
}

#[cfg(windows)]
struct TempPath(PathBuf);

#[cfg(windows)]
impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(windows)]
fn powershell_file(script: &str) -> Option<String> {
    let nanos = clock::now().as_nanos();
    let path = std::env::temp_dir().join(format!(
        "media-ferry-mtp-{}-{nanos}.ps1",
        std::process::id()
    ));
    fs::write(&path, script).ok()?;
    let _guard = TempPath(path.clone());
    powershell_invoke([
        "-NoProfile",
        "-STA",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        path.to_str()?,
    ])
}

#[cfg(windows)]
fn powershell_invoke<'a>(args: impl IntoIterator<Item = &'a str>) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("powershell")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(windows)]
fn detect_mtp_windows() -> (String, String) {
    const SCRIPT: &str = r#"
$shell = New-Object -ComObject Shell.Application
$ns = $shell.NameSpace(0x11)
if (-not $ns) { exit }
foreach ($i in $ns.Items()) {
  $n = $i.Name
  if ($n -match 'WALKMAN|NW-') {
    $storages = @()
    try { foreach ($s in $i.GetFolder.Items()) { $storages += $s.Name } } catch {}
    Write-Output ($n + "`t" + ($storages -join "`t"))
  }
}
"#;
    let Some(text) = powershell_output(SCRIPT) else {
        return (String::new(), String::new());
    };
    parse_mtp_listing(&text)
}

// MTP is driven through PowerShell, so these helpers only run on Windows (and in tests).
#[cfg(any(windows, test))]
fn parse_mtp(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("mtp://")?;
    let (device, rel) = match rest.split_once('/') {
        Some((d, r)) => (d, r.replace('\\', "/")),
        None => (rest, String::new()),
    };
    if device.is_empty() {
        None
    } else {
        Some((device.to_string(), rel))
    }
}

#[cfg(windows)]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn mtp_isdir(uri: &str) -> bool {
    #[cfg(windows)]
    {
        mtp_probe(uri)
    }
    #[cfg(not(windows))]
    {
        let _ = uri;
        false
    }
}

#[cfg(windows)]
struct MtpPresentCache {
    device: String,
    present: bool,
    at: Instant,
}

#[cfg(windows)]
static MTP_PRESENT: Mutex<Option<MtpPresentCache>> = Mutex::new(None);

#[cfg(windows)]
fn mtp_probe(uri: &str) -> bool {
    let Some((device, _rel)) = parse_mtp(uri) else {
        return false;
    };
    if let Ok(cache) = MTP_PRESENT.lock() {
        if let Some(hit) = cache.as_ref() {
            if hit.device == device && hit.at.elapsed() < REMOTE_STAT_TTL {
                return hit.present;
            }
        }
    }
    let script = format!(
        "$s = New-Object -ComObject Shell.Application; \
         $n = $s.NameSpace(17); if (-not $n) {{ '0'; exit }}; \
         $hit = $n.Items() | Where-Object {{ $_.Name -eq {} }}; \
         if ($hit) {{ '1' }} else {{ '0' }}",
        ps_quote(&device)
    );
    let present = powershell_output(&script)
        .map(|o| o.trim() == "1")
        .unwrap_or(false);
    if let Ok(mut cache) = MTP_PRESENT.lock() {
        *cache = Some(MtpPresentCache {
            device,
            present,
            at: Instant::now(),
        });
    }
    present
}

#[cfg(any(windows, test))]
fn parse_mtp_usage(raw: &str) -> Vec<(String, u64, u64)> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(name) = parts.next() else { continue };
        let Some(total_s) = parts.next() else {
            continue;
        };
        let Some(free_s) = parts.next() else { continue };
        let Ok(total) = total_s.parse::<u64>() else {
            continue;
        };
        let Ok(free) = free_s.parse::<u64>() else {
            continue;
        };
        if name.is_empty() || total == 0 {
            continue;
        }
        rows.push((name.to_string(), total, free));
    }
    rows
}

#[cfg(any(windows, test))]
fn mtp_storage_name(rel: &str) -> Option<&str> {
    rel.split('/').find(|part| !part.is_empty())
}

fn mtp_disk_usage(uri: &str) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        mtp_disk_usage_windows(uri)
    }
    #[cfg(not(windows))]
    {
        let _ = uri;
        None
    }
}

#[cfg(windows)]
struct MtpUsageCache {
    device: String,
    rows: Vec<(String, u64, u64)>,
    at: Instant,
}

#[cfg(windows)]
static MTP_USAGE: Mutex<Option<MtpUsageCache>> = Mutex::new(None);

#[cfg(windows)]
fn mtp_usage_script(device: &str) -> String {
    format!(
        "$shell = New-Object -ComObject Shell.Application; \
         $ns = $shell.NameSpace(0x11); if (-not $ns) {{ exit }}; \
         $dev = $null; foreach ($i in $ns.Items()) {{ if ($i.Name -eq {device}) {{ $dev = $i; break }} }}; \
         if (-not $dev) {{ exit }}; \
         foreach ($s in $dev.GetFolder.Items()) {{ \
           $cap = 0; $free = 0; \
           try {{ $cap = [uint64]$s.ExtendedProperty('System.Capacity') }} catch {{}}; \
           try {{ $free = [uint64]$s.ExtendedProperty('System.FreeSpace') }} catch {{}}; \
           if ($cap -gt 0) {{ Write-Output ($s.Name + \"`t\" + $cap + \"`t\" + $free) }} \
         }}",
        device = ps_quote(device),
    )
}

#[cfg(windows)]
fn mtp_usage_rows(device: &str) -> Vec<(String, u64, u64)> {
    if let Ok(cache) = MTP_USAGE.lock() {
        if let Some(hit) = cache.as_ref() {
            if hit.device == device && hit.at.elapsed() < REMOTE_STAT_TTL {
                return hit.rows.clone();
            }
        }
    }
    let rows = powershell_output(&mtp_usage_script(device))
        .map(|raw| parse_mtp_usage(&raw))
        .unwrap_or_default();
    if let Ok(mut cache) = MTP_USAGE.lock() {
        *cache = Some(MtpUsageCache {
            device: device.to_string(),
            rows: rows.clone(),
            at: Instant::now(),
        });
    }
    rows
}

#[cfg(windows)]
fn mtp_disk_usage_windows(uri: &str) -> Option<(u64, u64)> {
    let (device, rel) = parse_mtp(uri)?;
    let storage = mtp_storage_name(&rel)?;
    mtp_usage_rows(&device)
        .into_iter()
        .find(|(name, _, _)| name.eq_ignore_ascii_case(storage))
        .map(|(_, total, free)| (total, free))
}

fn parse_mtp_walk_output(raw: &str) -> Vec<(String, u64, f64)> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(rel) = parts.next() else { continue };
        let Some(size_s) = parts.next() else { continue };
        let Some(mtime_s) = parts.next() else {
            continue;
        };
        let Ok(size) = size_s.parse::<u64>() else {
            continue;
        };
        let mtime = mtime_s.parse::<f64>().unwrap_or(0.0);
        let rel = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        if rel.is_empty() {
            continue;
        }
        entries.push((rel, size, mtime));
    }
    entries
}

fn mtp_walk(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    #[cfg(windows)]
    {
        mtp_walk_windows(root, dest, keep)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, dest, keep);
        Vec::new()
    }
}

#[cfg(windows)]
fn mtp_list_script(device: &str, rel: &str) -> String {
    let parts: Vec<String> = rel
        .split('/')
        .filter(|p| !p.is_empty())
        .map(ps_quote)
        .collect();
    let parts_ps = parts.join(", ");
    format!(
        r#"$ErrorActionPreference = 'Continue'
$shell = New-Object -ComObject Shell.Application
$ns = $shell.NameSpace(0x11)
if (-not $ns) {{ exit 1 }}
$dev = $null
foreach ($i in $ns.Items()) {{ if ($i.Name -eq {device}) {{ $dev = $i; break }} }}
if (-not $dev) {{ exit 1 }}
$root = $dev.GetFolder
$parts = @({parts})
foreach ($part in $parts) {{
  $hit = $null
  foreach ($c in $root.Items()) {{ if ($c.Name -eq $part) {{ $hit = $c; break }} }}
  if (-not $hit) {{ exit 1 }}
  $root = $hit.GetFolder
}}
$out = Join-Path $env:TEMP ('media-ferry-mtp-' + [guid]::NewGuid().ToString() + '.tsv')
$utf8 = New-Object System.Text.UTF8Encoding $false
$sw = New-Object System.IO.StreamWriter $out, $false, $utf8
function Walk($folder, $prefix) {{
  foreach ($item in $folder.Items()) {{
    $name = $item.Name
    if (-not $item.IsFolder) {{
      try {{
        $fn = [string]$item.ExtendedProperty('System.FileName')
        if ($fn) {{ $name = $fn }}
      }} catch {{}}
    }}
    $rel = if ($prefix) {{ $prefix + '/' + $name }} else {{ $name }}
    if ($item.IsFolder) {{
      Walk $item.GetFolder $rel
    }} else {{
      $size = 0
      try {{
        $sz = $item.ExtendedProperty('System.Size')
        if ($null -ne $sz) {{ $size = [int64]$sz }}
      }} catch {{}}
      if ($size -eq 0) {{
        try {{ $size = [int64]$item.Size }} catch {{ $size = 0 }}
      }}
      $mtime = 0
      try {{
        $mtime = [DateTimeOffset]$item.ModifyDate.ToUniversalTime()
        $mtime = $mtime.ToUnixTimeSeconds()
      }} catch {{}}
      $sw.WriteLine($rel + "`t" + $size + "`t" + $mtime)
    }}
  }}
}}
try {{
  Walk $root ''
}} finally {{
  $sw.Close()
}}
Write-Output $out
"#,
        device = ps_quote(device),
        parts = parts_ps,
    )
}

#[cfg(windows)]
fn mtp_walk_windows(root: &str, dest: bool, keep: FileKeep) -> Vec<(String, u64, f64)> {
    let Some((device, rel)) = parse_mtp(root) else {
        return Vec::new();
    };
    let Some(raw) = powershell_file(&mtp_list_script(&device, &rel)) else {
        return Vec::new();
    };
    let list_path = raw.trim();
    if list_path.is_empty() {
        return Vec::new();
    }
    let _guard = TempPath(PathBuf::from(list_path));
    let text = fs::read_to_string(list_path).unwrap_or_default();
    parse_mtp_walk_output(&text)
        .into_iter()
        .filter(|(rel, _, _)| keep_walk_entry(rel, dest, keep))
        .collect()
}

fn copy_file_progress(src: &str, dst: &str, progress: &mut dyn FnMut(u64)) -> io::Result<u64> {
    let found = on_disk(Path::new(src));
    let src = found.to_str().unwrap_or(src);
    if is_remote(dst) || is_remote(src) {
        if scheme(dst) == Scheme::Adb {
            let (serial, path) = parse_adb(dst).ok_or_else(|| io::Error::other("bad adb"))?;
            let status = adb_command()
                .args(["-s", &serial, "push", src, &path])
                .status()?;
            if !status.success() {
                return Err(io::Error::other("adb push failed"));
            }
            return Ok(fs::metadata(src)?.len());
        }
        if scheme(dst) == Scheme::MusicOs {
            return player::send(src, dst, progress);
        }
        return Err(io::Error::other("remote copy not supported"));
    }
    crate::copy::copy_atomic_progress(Path::new(src), Path::new(dst), progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn free_space_is_what_df_says() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let (total, free) = disk_usage(path).unwrap();
        let out = Command::new("df").args(["-kP", path]).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let cols: Vec<&str> = text.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(total / 1024, cols[1].parse::<u64>().unwrap());
        // other programs write meanwhile, so free space is not compared exactly
        let df_free = cols[3].parse::<u64>().unwrap() * 1024;
        assert!(free.abs_diff(df_free) < 1 << 30, "{free} {df_free}");

        assert_eq!(disk_usage(&format!("{path}/not there")), None);
        assert_eq!(disk_usage(""), None);
    }

    #[test]
    fn case_twins_and_their_parent_are_always_listed() {
        let mut dirs = vec![
            ("cake".to_string(), 10.0, "CAKE".to_string()),
            ("cake".to_string(), 11.0, "Cake".to_string()),
            (
                "tv on the radio".to_string(),
                12.0,
                "TV on the Radio".to_string(),
            ),
            (
                "tv on the radio/dear science".to_string(),
                13.0,
                "TV on the Radio/Dear Science".to_string(),
            ),
            (
                "tv on the radio/dear science".to_string(),
                14.0,
                "TV On The Radio/Dear Science".to_string(),
            ),
            ("other".to_string(), 15.0, "Other".to_string()),
            ("".to_string(), 16.0, String::new()),
        ];
        distrust_case_twins(&mut dirs);
        let times: Vec<f64> = dirs.iter().map(|d| d.1).collect();
        // twins, the root above CAKE/Cake, and the artist above the albums
        assert_eq!(times, vec![0.0, 0.0, 0.0, 0.0, 0.0, 15.0, 0.0]);
    }

    #[test]
    fn apple_song_folders_are_preserved() {
        assert!(is_preserved_dest("F00"));
        assert!(is_preserved_dest("f49"));
        assert!(!is_preserved_dest("F1"));
        assert!(!is_preserved_dest("Foo"));
        assert!(!is_preserved_dest("F100"));
    }

    /// iPod music lives in `Fnn/` short names; a dest walk that skipped those
    /// folders saw none of it, so every playlist sync copied it all again.
    #[test]
    fn dest_audio_walk_sees_ipod_song_folders() {
        let root = std::env::temp_dir().join(format!("ws-fnn-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("F19")).unwrap();
        fs::write(root.join("F19").join("6W0Q60.flac"), b"abc").unwrap();
        fs::write(root.join("F19").join("cover.jpg"), b"x").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let audio: Vec<String> = walk_files(&root_s, true)
            .into_iter()
            .map(|(rel, _, _)| rel.replace('\\', "/"))
            .collect();
        let unwanted = walk_dest_unwanted(&root_s);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(audio, vec!["F19/6W0Q60.flac".to_string()]);
        assert!(
            unwanted.is_empty(),
            "Fnn leftovers stay untouched: {unwanted:?}"
        );
    }
    use crate::util::format;

    #[test]
    fn parse_mtp_listing_splits_internal_and_sd() {
        let raw = "WALKMAN\tSlvrWalkman\tInternal shared storage\n";
        let (internal, sd) = parse_mtp_listing(raw);
        assert_eq!(internal, "mtp://WALKMAN/Internal shared storage/Music");
        assert_eq!(sd, "mtp://WALKMAN/SlvrWalkman/Music");
        assert_eq!(serial(&internal), "mtp-WALKMAN");
    }

    #[test]
    fn parse_mtp_listing_falls_back_to_first_storage() {
        let (internal, sd) = parse_mtp_listing("NW-ZX507\tSD card\n");
        assert_eq!(internal, "mtp://NW-ZX507/SD card/Music");
        assert_eq!(sd, "mtp://NW-ZX507/SD card/Music");
    }

    #[test]
    fn parse_mtp_splits_device_and_rel() {
        let (device, rel) = parse_mtp("mtp://WALKMAN/Internal shared storage/Music").unwrap();
        assert_eq!(device, "WALKMAN");
        assert_eq!(rel, "Internal shared storage/Music");
        assert_eq!(mtp_storage_name(&rel), Some("Internal shared storage"));
    }

    #[test]
    fn parse_mtp_usage_reads_capacity() {
        let raw = "SlvrWalkman\t1025289224192\t322692448256\nInternal shared storage\t53521575936\t45753921536\n";
        let rows = parse_mtp_usage(raw);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ("SlvrWalkman".into(), 1025289224192, 322692448256));
        assert_eq!(
            rows[1],
            ("Internal shared storage".into(), 53521575936, 45753921536)
        );
    }

    #[test]
    fn parse_mtp_walk_output_reads_rows() {
        let raw = "Artist - Album/01.flac\t4096\t1700000000\nfolder.jpg\t80\t1\n";
        let rows = parse_mtp_walk_output(raw);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].0.replace('\\', "/").ends_with("01.flac"));
        assert_eq!(rows[0].1, 4096);
        let audio: Vec<_> = rows
            .into_iter()
            .filter(|(rel, _, _)| keep_walk_entry(rel, true, FileKeep::Audio))
            .collect();
        assert_eq!(audio.len(), 1);
    }

    #[test]
    fn parse_df_p_reads_posix_df() {
        let raw = "\
Filesystem     1024-blocks      Used Available Capacity Mounted on
/dev/fuse         999424     654336    345088      66% /storage/XXXX-XXXX
";
        let (total, free) = parse_df_p(raw).unwrap();
        assert_eq!(total, 999424 * 1024);
        assert_eq!(free, 345088 * 1024);
    }

    #[test]
    fn parse_df_p_reads_toybox_512_blocks() {
        let internal = "\
Filesystem     512-blocks      Used Available Capacity Mounted on
/dev/fuse      104534328   15171180   89363128      15% /storage/emulated/0
";
        let (total, free) = parse_df_p(internal).unwrap();
        assert_eq!(total, 53_521_575_936);
        assert_eq!(free, 45_753_921_536);
        assert_eq!(format::human_size(total), "49.85 GB");

        let sd = "\
Filesystem     512-blocks      Used Available Capacity Mounted on
/dev/fuse     2002518016  1371667968  630850048      69% /storage/75D7-DC5F
";
        let (total, _) = parse_df_p(sd).unwrap();
        assert_eq!(total, 1_025_289_224_192);
        assert_eq!(format::human_size(total), "954.88 GB");
    }

    #[test]
    fn parse_df_p_skips_header_only() {
        assert!(parse_df_p("Filesystem 1K-blocks Used Available\n").is_none());
        assert!(parse_df_p("").is_none());
    }

    #[test]
    fn parse_adb_stat_listing_keeps_audio() {
        let raw = "\
4096 1700000000 /sdcard/Music/Artist - Album/01.flac
80 1 /sdcard/Music/folder.jpg
";
        let rows = parse_adb_stat_listing(raw, "/sdcard/Music", true, FileKeep::Audio);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].0.replace('\\', "/").ends_with("01.flac"));
        assert_eq!(rows[0].1, 4096);
    }

    #[test]
    fn looks_like_sd_storage_accepts_volume_uuid() {
        assert!(looks_like_sd_storage("0000-1111"));
        assert!(looks_like_sd_storage("12AB-CDEF"));
        assert!(!looks_like_sd_storage("emulated"));
        assert!(!looks_like_sd_storage("self"));
    }

    #[test]
    #[ignore]
    fn live_adb_walk_lists_audio() {
        let found = detect_adb();
        let root = if !found.1.is_empty() {
            found.1.as_str()
        } else {
            found.0.as_str()
        };
        assert!(!root.is_empty(), "expected adb:// dest, got {found:?}");
        let files = walk_files(root, true);
        assert!(
            !files.is_empty(),
            "expected audio files under {root}, got 0"
        );
    }

    #[test]
    #[ignore]
    fn live_adb_disk_usage_reports_capacity() {
        let found = detect_adb();
        let root = if !found.1.is_empty() {
            found.1.as_str()
        } else {
            found.0.as_str()
        };
        assert!(!root.is_empty(), "expected adb:// dest, got {found:?}");
        let (total, free) = disk_usage(root).expect("adb df");
        assert!(
            total > 0 && free <= total,
            "expected adb capacity, got total={total} free={free} for {root}"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_mtp_detect_sees_walkman_when_plugged_in() {
        let found = detect_mtp();
        assert!(
            !found.0.is_empty() || !found.1.is_empty(),
            "expected This PC\\WALKMAN over MTP, got {found:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_mtp_disk_usage_reports_sd_capacity() {
        let found = detect_mtp();
        let sd = found.1;
        assert!(!sd.is_empty(), "expected SD MTP URI");
        let (total, free) = disk_usage(&sd).expect("MTP capacity");
        assert!(
            total > free && total > 1_000_000_000,
            "expected SD capacity > 1 GB, got total={total} free={free}"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_mtp_walk_lists_audio_on_plugged_walkman() {
        let found = detect_mtp();
        let music = if !found.1.is_empty() {
            found.1
        } else {
            found.0
        };
        assert!(!music.is_empty(), "expected MTP Music URI");
        let sample = format!("{music}/Phillip-Michael Scales/Sinner-Songwriter");
        let files = walk_files(&sample, true);
        assert!(
            files
                .iter()
                .any(|(rel, size, _)| rel.to_ascii_lowercase().contains(".flac") && *size > 1000),
            "expected flacs with sizes under {sample}, got {files:?}"
        );
    }

    /// A disk that takes a name only as it holds it, like a share.
    #[test]
    fn a_name_is_found_however_its_accents_are_written() {
        // written both ways in one name, as no rule would write it
        let mixed = "Zye\u{301} \u{e9}t\u{e9}.flac";
        let held = [
            "/m",
            "/m/Bokante\u{301}",
            "/m/Bokante\u{301}/01.flac",
            "/m/Bokante\u{301}/03 Le\u{300}.flac",
            "/m/Bokante\u{301}/04 L\u{e8}.flac",
            &format!("/m/Bokante\u{301}/{mixed}"),
        ];
        let there = |p: &Path| held.iter().any(|h| Path::new(h) == p);
        let names = |dir: &Path| {
            let dir = dir.to_string_lossy().replace('\\', "/");
            let inside = held.iter().filter_map(|h| h.strip_prefix(dir.as_str()));
            let names = inside.filter_map(|rest| rest.strip_prefix('/'));
            names.map(str::to_string).collect()
        };
        let find = |path: &str| {
            let found = spelled(Path::new(path), &there, &names);
            found.map(|p| p.to_string_lossy().replace('\\', "/"))
        };
        for want in &held[1..] {
            let ours: String = want.nfc().collect();
            assert_eq!(find(&ours).as_deref(), Some(*want), "{ours}");
        }
        assert_eq!(find("/m/Bokant\u{e9}/02.flac"), None);
        assert_eq!(find("/m/Bokant\u{e9}/05 L\u{e8}.flac"), None);
        assert_eq!(find("/n/\u{e9}.flac"), None);
    }

    /// Windows tells the two spellings apart; a Mac's own disk does not.
    #[test]
    fn a_file_named_with_loose_accents_is_read_and_copied() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Bokante\u{301}");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Le\u{300}.flac"), b"song").unwrap();
        let ours = dir.path().join("Bokant\u{e9}").join("L\u{e8}.flac");
        let ours = ours.to_str().unwrap();
        assert_eq!(fs::read(local_file(ours).unwrap()).unwrap(), b"song");
        let copy = dir.path().join("copy.flac");
        copy_file_progress(ours, copy.to_str().unwrap(), &mut |_| {}).unwrap();
        assert_eq!(fs::read(copy).unwrap(), b"song");
        // one that is not there is asked for by the name given
        let gone = dir.path().join("\u{e9}.flac");
        assert_eq!(on_disk(&gone), gone);
    }

    #[test]
    fn fold_rel_is_nfc_slash_and_casefold() {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "\u{00c9}".nfd().collect();
        let composed = fold_rel(&format!("Artist\\Album\\{nfd}.flac"));
        let other = fold_rel("artist/album/\u{00c9}.flac");
        assert_eq!(composed, other, "{composed} vs {other}");
        assert!(composed.contains('/'), "{composed}");
        assert!(!composed.contains('\\'), "{composed}");
        assert_eq!(display_rel(r"Artist\Album\01.flac"), "Artist/Album/01.flac");
    }

    #[test]
    fn unc_and_device_uris_are_network_filesystems() {
        assert!(is_network_fs(r"\\server\share\Music"));
        assert!(is_network_fs("//server/share/Music"));
        assert!(is_network_fs("adb://001045c585006296/sdcard/Music"));
        assert!(is_network_fs("mtp://WALKMAN/Music"));
    }
}
