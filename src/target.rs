//! The one check of where a sync may write. Every step that changes a player
//! asks [`Guard`] just before it does: detection can be wrong, a saved path
//! can be old, and a drive can be swapped for another between the two.
//!
//! A folder that is not there now is not judged by its drive, only by its
//! path: a player that is unplugged keeps its saved folders.

use std::fs;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::manifest::MANIFEST_NAME;
use crate::storage;
use crate::walkman;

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

/// What a target is checked against.
#[derive(Clone, Debug, Default)]
pub struct Guard {
    /// The library and playlist folders; empty ones are skipped.
    pub library: Vec<String>,
    /// The player's `allow_same_volume`.
    pub allow_same_volume: bool,
}

impl Guard {
    /// Why nothing may be written to `target`, or `None` when it may.
    /// `adb://`, `mtp://` and `zune://` are players by their address.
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
            .filter(|_| place.is_dir() || Path::new(&walkman::volume_root(target)).is_dir())?;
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

pub fn is_synced_copy(dir: &Path) -> bool {
    dir.join(MANIFEST_NAME).is_file()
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
    let entries = crate::eject::parse_proc_mounts(mounts);
    let Some(at) = crate::eject::find_mount(&entries, path) else {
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
