//! The one check of where a sync may write. Whatever changes a player takes a
//! [`Target`], and only [`Guard::check`] and [`Guard::check_sync`] make one.
//! Every step makes its own, just before it writes: detection can be wrong, a
//! saved path can be old, and a drive can be swapped for another between two
//! steps.
//!
//! A folder that is not there now is not judged by its drive, only by its
//! path: a player that is unplugged keeps its saved folders.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::musicos::player;
use crate::storage::{self, is_synced_copy, volume, MANIFEST_NAME};

/// Why a folder is no place to sync to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// It is the library or playlist folder, or in it, or holds it.
    Library,
    /// It is on a network share.
    Network,
    /// It is on the drive the library is on. The user can allow this one.
    SameVolume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub reason: Reason,
    text: String,
}

impl Refusal {
    /// Whether no setting makes this folder right.
    pub fn is_final(&self) -> bool {
        self.reason != Reason::SameVolume
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// A folder on a player that was just found to be one that may be written to.
/// It says nothing about later: it is not kept past the step it was made for,
/// so it cannot be cloned.
///
/// Nothing else makes one, and nothing in `storage` writes without one:
///
/// ```compile_fail,E0451
/// media_ferry::storage::target::Target { folder: "/Volumes/WALKMAN/MUSIC".into() };
/// ```
/// ```compile_fail,E0603
/// media_ferry::storage::write_text("/Volumes/WALKMAN/MUSIC/a.m3u8", "");
/// ```
#[derive(Debug)]
pub struct Target {
    folder: String,
}

impl Target {
    /// The folder music goes to, or the player's address.
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The volume the folder is on: playlists and records go there too.
    pub fn root(&self) -> PathBuf {
        PathBuf::from(volume::volume_root(&self.folder))
    }

    /// Whether `path` is on the volume that was checked.
    pub fn holds(&self, path: &str) -> bool {
        let root = storage::fold_path(&self.root().to_string_lossy());
        let path = storage::fold_path(path);
        Path::new(&path).strip_prefix(root).is_ok_and(|rest| {
            // a name read from a record on the player may lead out of it
            !rest.components().any(|c| c == Component::ParentDir)
        })
    }

    fn mine(&self, path: &str) -> io::Result<()> {
        match self.holds(path) {
            true => Ok(()),
            false => Err(io::Error::other(format!(
                "{path} is not on the player that was checked"
            ))),
        }
    }

    pub fn write_text(&self, path: &str, body: &str) -> io::Result<()> {
        self.mine(path)?;
        storage::write_text(path, body)
    }

    pub fn remove(&self, path: &str) -> io::Result<()> {
        self.mine(path)?;
        storage::remove(path)
    }

    /// Copies `src`, from anywhere, to `dst`.
    pub fn copy(&self, src: &str, dst: &str, progress: &mut dyn FnMut(u64)) -> io::Result<u64> {
        self.mine(dst)?;
        storage::copy_file_progress(src, dst, progress)
    }

    /// Moves a file here from `other`, making the folder it goes to. `other`
    /// may be this one, or the player's other drive.
    pub fn take(&self, other: &Target, from: &str, to: &str) -> io::Result<()> {
        other.mine(from)?;
        self.mine(to)?;
        if storage::scheme(to) == storage::Scheme::MusicOs {
            return player::rename(from, to);
        }
        if let Some(parent) = Path::new(to).parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(from, to)
    }

    /// Marks the drive, so it is known again by its serial.
    pub fn mark_drive(&self) {
        if storage::isdir(&self.folder) {
            volume::ensure_fat_serial_marker(&self.folder);
        }
    }

    /// The iPod a test made at `root`.
    #[cfg(test)]
    pub(crate) fn ipod(root: &Path) -> Self {
        Self::at(&root.join("iPod_Control/Music"))
    }

    /// A test's own music folder.
    #[cfg(test)]
    pub(crate) fn at(folder: &Path) -> Self {
        Self {
            folder: folder.to_string_lossy().into_owned(),
        }
    }
}

const NOT_OVER_WIFI: &str = "Over Wi-Fi, only music, playlists and likes are synced. For this, plug in the Walkman's cable.";

/// What a target is checked against.
#[derive(Clone, Debug, Default)]
pub struct Guard {
    /// The library and playlist folders; empty ones are skipped.
    pub library: Vec<String>,
    /// The player's `allow_same_volume`.
    pub allow_same_volume: bool,
}

impl Guard {
    /// [`Self::check`] for the music, playlists and likes, which go to a Walkman
    /// on Wi-Fi too. Scrobbles and the like would look for files above its music
    /// folder, which cannot be reached.
    pub fn check_sync(&self, folder: &str) -> Result<Target, String> {
        if storage::scheme(folder) != storage::Scheme::MusicOs {
            return self.check(folder);
        }
        match player::refusal(folder) {
            Some(why) => Err(why),
            None => Ok(Target {
                folder: folder.to_string(),
            }),
        }
    }

    /// `folder` as a place to write to, or why it is none.
    pub fn check(&self, folder: &str) -> Result<Target, String> {
        if folder.trim().is_empty() {
            return Err("There is no folder on a player to write to.".into());
        }
        if storage::scheme(folder) == storage::Scheme::MusicOs {
            return Err(NOT_OVER_WIFI.into());
        }
        match self.refusal(folder) {
            Some(why) => Err(why.to_string()),
            None => Ok(Target {
                folder: folder.to_string(),
            }),
        }
    }

    /// Why nothing may be written to `target`, or `None` when it may. For what
    /// only reads or shows it; what writes needs [`Self::check`].
    /// `adb://`, `mtp://`, `zune://` and `musicos://` are players by their
    /// address.
    pub fn refusal(&self, target: &str) -> Option<Refusal> {
        let target = target.trim();
        if target.is_empty() || storage::is_remote(target) {
            return None;
        }
        let refuse = |reason, why: String| {
            let text = format!("Will not write to {target}: {why}.");
            Some(Refusal { reason, text })
        };
        let place = real(target);
        let library: Vec<(&String, PathBuf)> = self
            .library
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| (l, real(l)))
            .collect();
        for (typed, folder) in &library {
            let inside = within(&place, folder);
            let holds = within(folder, &place);
            let how = match (inside, holds) {
                (true, true) => "it is your music library or playlist folder",
                (true, false) => "it is inside your music library or playlist folder",
                (false, true) => "it holds your music library or playlist folder",
                (false, false) => continue,
            };
            return refuse(Reason::Library, format!("{how} ({typed})"));
        }
        // the volume is judged where it is mounted, not where it would be
        let there = existing(&place)
            .filter(|_| place.is_dir() || Path::new(&volume::volume_root(target)).is_dir())?;
        let shown = there.to_string_lossy();
        if storage::is_network_fs(target)
            || storage::is_network_fs(&shown)
            || on_linux_share(&shown)
        {
            return refuse(
                Reason::Network,
                format!(
                    "it is on a network share ({}), not on a player",
                    storage::label(&shown)
                ),
            );
        }
        if self.allow_same_volume {
            return None;
        }
        let (typed, _) = library
            .iter()
            .find(|(_, folder)| folder.is_dir() && same_volume(there, folder))?;
        refuse(
            Reason::SameVolume,
            format!(
                "it is on the same drive as your music library or playlist folder ({typed}). \
                 If that is what you want, switch on Settings > Player > Allow the library's own drive"
            ),
        )
    }
}

/// Folders in the library where a sync has written: copies, not the library.
/// Looked for where a sync puts music, as a whole walk would take long.
pub fn synced_copies(library: &str) -> Vec<PathBuf> {
    if library.is_empty() || storage::is_remote(library) {
        return Vec::new();
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for sub in ["", "MUSIC", "Music", "iPod_Control/Music"] {
        let dir = Path::new(library).join(sub);
        // MUSIC and Music are one folder on most drives
        if is_synced_copy(&dir) && !found.iter().any(|f| same(f, &dir)) {
            found.push(dir);
        }
    }
    found
}

/// What to say about [`synced_copies`].
pub fn synced_copy_warnings(library: &str) -> Vec<String> {
    let root = Path::new(library);
    synced_copies(library)
        .iter()
        .map(|dir| match dir.components().eq(root.components()) {
            true => format!(
                "Warning: a sync once wrote into your music library itself ({}): {MANIFEST_NAME} is there.",
                dir.display()
            ),
            false => format!(
                "Warning: {} is in your music library but was written by a sync ({MANIFEST_NAME} is there). It is left out of the library; nothing in it is deleted.",
                dir.display()
            ),
        })
        .collect()
}

/// `path` as the disk has it, links followed, as far as it exists.
fn real(path: &str) -> PathBuf {
    let path = Path::new(path);
    for at in path.ancestors() {
        let Ok(found) = fs::canonicalize(at) else {
            continue;
        };
        let mut found = match plain(&found.to_string_lossy()) {
            Some(path) => PathBuf::from(path),
            None => found,
        };
        for part in path.strip_prefix(at).unwrap_or(Path::new("")).components() {
            match part {
                Component::ParentDir => {
                    found.pop();
                }
                Component::Normal(name) => found.push(name),
                _ => {}
            }
        }
        return found;
    }
    path.to_path_buf()
}

/// `C:\Music` for `\\?\C:\Music`, as Windows gives a real path. Left so, it
/// would look like a share, whose paths start with two backslashes too.
fn plain(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    Some(match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => rest.to_string(),
    })
}

/// The nearest folder of `path` that is there.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

fn within(inner: &Path, outer: &Path) -> bool {
    inner.ancestors().any(|at| same(at, outer))
}

/// One folder? Two that exist are asked of the disk, which knows whether case
/// matters there. Otherwise by name, without case where that is usual.
fn same(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (file_id(a), file_id(b)) {
        (Some(a), Some(b)) => a == b,
        _ => cfg!(any(windows, target_os = "macos")) && caseless_path(a) == caseless_path(b),
    }
}

fn caseless_path(path: &Path) -> String {
    let name: String = path.to_string_lossy().nfc().collect();
    name.to_lowercase()
}

#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Windows gives no id without opening the folder; its real path has the case
/// the disk has.
#[cfg(not(unix))]
fn file_id(_: &Path) -> Option<(u64, u64)> {
    None
}

/// Both exist.
fn same_volume(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Some(a), Some(b)) => a.0 == b.0,
        _ => {
            let drive = |p: &Path| p.components().next().map(|c| caseless_path(Path::new(&c)));
            drive(a) == drive(b)
        }
    }
}

/// `storage::is_network_fs` cannot tell on Linux.
fn on_linux_share(path: &str) -> bool {
    cfg!(target_os = "linux")
        && fs::read_to_string("/proc/mounts").is_ok_and(|m| on_share(&m, path))
}

/// Whether `/proc/mounts` says `path` is on a network share.
fn on_share(mounts: &str, path: &str) -> bool {
    const SHARES: &[&str] = &[
        "cifs",
        "smb3",
        "smbfs",
        "nfs",
        "nfs4",
        "9p",
        "afs",
        "ceph",
        "davfs",
        "fuse.sshfs",
        "fuse.rclone",
        "fuse.davfs2",
    ];
    let entries = volume::parse_proc_mounts(mounts);
    let Some(at) = volume::find_mount(&entries, path) else {
        return false;
    };
    mounts
        .lines()
        .zip(&entries)
        // the last mount on a folder is the one seen
        .filter(|(_, e)| e.mount == at.mount)
        .last()
        .and_then(|(line, _)| line.split_whitespace().nth(2))
        .is_some_and(|kind| SHARES.contains(&kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn guard(library: &Path) -> Guard {
        Guard {
            library: vec![text(library), String::new()],
            allow_same_volume: true,
        }
    }

    fn reason(guard: &Guard, target: &Path) -> Option<Reason> {
        guard.refusal(&text(target)).map(|r| r.reason)
    }

    /// What is refused gives nothing to write with, and neither does no folder.
    #[test]
    fn only_a_folder_that_is_allowed_becomes_a_target() {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("library");
        fs::create_dir_all(library.join("MUSIC")).unwrap();
        let g = guard(&library);
        let why = g.check(&text(&library.join("MUSIC"))).unwrap_err();
        assert!(why.contains("inside your music library"), "{why}");
        for nowhere in ["", "  "] {
            assert!(g.check(nowhere).unwrap_err().contains("no folder"));
        }
        let music = text(&tmp.path().join("player/MUSIC"));
        assert_eq!(g.check(&music).unwrap().folder(), music);
    }

    /// A path made for another drive, or read from a record on the player,
    /// is not written to because this player was checked.
    #[test]
    fn a_target_writes_only_on_its_own_player() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |rel: &str| text(&tmp.path().join(rel));
        for dir in ["player/MUSIC", "player 2", "library"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        let on = guard(Path::new(&at("library")))
            .check(&at("player/MUSIC"))
            .unwrap();
        on.write_text(&at("player/MUSIC/a.m3u8"), "a").unwrap();
        // records are kept beside the music folder
        on.write_text(&at("player/.walkman-sync/r.json"), "r")
            .unwrap();
        on.take(
            &on,
            &at("player/MUSIC/a.m3u8"),
            &at("player/MUSIC/B/b.m3u8"),
        )
        .unwrap();
        on.copy(&at("player/MUSIC/B/b.m3u8"), &at("player/c"), &mut |_| {})
            .unwrap();
        on.remove(&at("player/c")).unwrap();
        assert!(!tmp.path().join("player/c").exists());

        fs::write(tmp.path().join("library/song"), "song").unwrap();
        let song = at("library/song");
        let mine = at("player/MUSIC/B/b.m3u8");
        for away in [
            song.clone(),
            at("player 2/song"),
            at("player/MUSIC/../../library/song"),
        ] {
            assert!(on.write_text(&away, "x").is_err(), "{away}");
            assert!(on.remove(&away).is_err(), "{away}");
            assert!(on.copy(&mine, &away, &mut |_| {}).is_err(), "{away}");
            assert!(on.take(&on, &mine, &away).is_err(), "{away}");
            assert!(on.take(&on, &away, &at("player/x")).is_err(), "{away}");
        }
        assert_eq!(fs::read_to_string(song).unwrap(), "song");
        assert_eq!(fs::read_to_string(mine).unwrap(), "a");
        assert_eq!(
            fs::read_dir(tmp.path().join("player 2")).unwrap().count(),
            0
        );

        let on = Guard::default().check("adb://1/storage/0/Music").unwrap();
        assert!(on.holds("adb://1/storage/0/.scrobbler.log"));
        assert!(!on.holds("adb://2/storage/0/Music/a.mp3"));
        #[cfg(windows)]
        {
            let on = Guard::default().check(r"E:\MUSIC").unwrap();
            assert!(on.holds(r"e:/music\a.mp3") && on.holds(r"E:\.scrobbler.log"));
            assert!(!on.holds(r"D:\MUSIC\a.mp3"));
        }
    }

    #[test]
    fn a_target_never_touches_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("Share/Library");
        fs::create_dir_all(lib.join("Artist")).unwrap();
        fs::create_dir_all(tmp.path().join("Player/MUSIC")).unwrap();
        let g = guard(&lib);
        for bad in [
            lib.clone(),
            lib.join("Artist"),
            // as in December 2026: not there yet, made by the sync
            lib.join("MUSIC"),
            tmp.path().join("Share"),
            tmp.path().to_path_buf(),
            tmp.path().join("Player/../Share/Library/MUSIC"),
            tmp.path().join("none/../Share/Library/MUSIC"),
        ] {
            assert_eq!(reason(&g, &bad), Some(Reason::Library), "{bad:?}");
        }
        for good in ["Player/MUSIC", "Share/Library 2", "Share/Lib"] {
            assert_eq!(reason(&g, &tmp.path().join(good)), None, "{good}");
        }
        // the playlist folder counts as well
        let lists = Guard {
            library: vec![String::new(), text(&lib)],
            allow_same_volume: true,
        };
        assert_eq!(reason(&lists, &lib.join("MUSIC")), Some(Reason::Library));
    }

    #[test]
    fn a_share_that_is_away_is_still_known_as_the_library() {
        let lib = Path::new("/Volumes/no such share");
        assert_eq!(
            reason(&guard(lib), &lib.join("MUSIC")),
            Some(Reason::Library)
        );
        // an unplugged player is not judged by the drive its folder would be on
        let g = Guard {
            library: vec![text(&std::env::temp_dir())],
            allow_same_volume: false,
        };
        assert_eq!(reason(&g, Path::new("/Volumes/no such player/MUSIC")), None);
    }

    #[cfg(unix)]
    #[test]
    fn links_lead_to_the_library_too() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("Library");
        fs::create_dir_all(&lib).unwrap();
        let link = tmp.path().join("SD");
        std::os::unix::fs::symlink(&lib, &link).unwrap();
        assert_eq!(reason(&guard(&lib), &link), Some(Reason::Library));
        assert_eq!(
            reason(&guard(&lib), &link.join("MUSIC")),
            Some(Reason::Library)
        );
        // and the library itself may be the link
        assert_eq!(
            reason(&guard(&link), &lib.join("MUSIC")),
            Some(Reason::Library)
        );
    }

    #[test]
    fn case_matters_only_where_the_disk_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("Library")).unwrap();
        let other = tmp.path().join("LIBRARY");
        let one_folder = other.is_dir();
        fs::create_dir_all(&other).unwrap();
        let g = guard(&tmp.path().join("Library"));
        let expected = one_folder.then_some(Reason::Library);
        assert_eq!(reason(&g, &other), expected);
        assert_eq!(reason(&g, &other.join("MUSIC")), expected);
    }

    #[test]
    fn the_librarys_own_drive_needs_a_yes() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("Library");
        let player = tmp.path().join("Player/MUSIC");
        fs::create_dir_all(&lib).unwrap();
        // the folder may be missing on a new card; the card is there
        fs::create_dir_all(player.parent().unwrap()).unwrap();
        let mut g = guard(&lib);
        g.allow_same_volume = false;
        let refusal = g.refusal(&text(&player)).unwrap();
        assert_eq!(refusal.reason, Reason::SameVolume);
        assert!(!refusal.is_final());
        g.allow_same_volume = true;
        assert_eq!(reason(&g, &player), None);
    }

    #[test]
    fn a_network_share_is_refused_and_addresses_of_players_are_not() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("Share");
        fs::create_dir_all(&share).unwrap();
        storage::set_network_prefix_for_test(Some(text(&share)));
        let g = guard(&tmp.path().join("Library"));
        assert_eq!(reason(&g, &share), Some(Reason::Network));
        assert_eq!(reason(&g, &share.join("MUSIC")), Some(Reason::Network));
        storage::set_network_prefix_for_test(None);
        for player in [
            "adb://X/sdcard/Music",
            "mtp://WALKMAN/SD/Music",
            "zune://1",
            "",
        ] {
            assert_eq!(g.refusal(player), None, "{player}");
        }
    }

    #[test]
    fn a_windows_drive_is_not_taken_for_a_share() {
        assert_eq!(plain(r"\\?\E:\MUSIC").as_deref(), Some(r"E:\MUSIC"));
        assert_eq!(plain(r"\\?\UNC\nas\Music").as_deref(), Some(r"\\nas\Music"));
        assert_eq!(plain("/Volumes/WALKMAN"), None);
    }

    #[test]
    fn linux_shares_are_known_by_their_mount() {
        let mounts = "/dev/sda1 / ext4 rw 0 0\n\
                      //nas/Music /mnt/My\\040Music cifs rw 0 0\n\
                      /dev/sdb1 /media/me/WALKMAN vfat rw 0 0\n";
        assert!(on_share(mounts, "/mnt/My Music/MUSIC"));
        assert!(!on_share(mounts, "/media/me/WALKMAN/MUSIC"));
        assert!(!on_share(mounts, "/home/me"));
    }

    #[test]
    fn a_synced_folder_in_the_library_is_pointed_out_once() {
        let tmp = tempfile::tempdir().unwrap();
        let copy = tmp.path().join("MUSIC");
        fs::create_dir_all(&copy).unwrap();
        assert!(synced_copies(&text(tmp.path())).is_empty());
        fs::write(copy.join(MANIFEST_NAME), "#\n").unwrap();
        assert_eq!(synced_copies(&text(tmp.path())), [copy]);
        let said = synced_copy_warnings(&text(tmp.path()));
        assert!(said[0].contains("left out"), "{said:?}");
    }
}
