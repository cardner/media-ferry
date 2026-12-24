//! Replaces a file in one step.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// Replaces `path` with `bytes`, so that a crash, a pulled cable or a full
/// drive leaves the old file or the new one, never half of one. The bytes are
/// on the drive before the name points at them, and a failure leaves nothing
/// behind. The folder must be there.
///
/// Not for files only their owner may read (`private_file`), music
/// (`copy`), or RockWheel's cover inbox, whose temporary name matters.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("media-ferry-new");
    let written = write_whole(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    // through the handle that wrote it: Windows refuses a read-only one
    settle(file.sync_all(), || plain_flush(&file))
}

/// `sync_all` on a Mac also empties the drive's own cache. A network share cannot
/// be asked that, and says so: `plain` hands the bytes to the server instead.
fn settle(full: io::Result<()>, plain: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    match full {
        Err(e) if cfg!(target_os = "macos") && e.raw_os_error() == Some(ENOTSUP) => plain(),
        done => done,
    }
}

/// "Operation not supported" on a Mac.
const ENOTSUP: i32 = 45;

#[cfg(target_os = "macos")]
fn plain_flush(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is borrowed.
    match unsafe { libc::fsync(file.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn plain_flush(file: &File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn it_replaces_the_file_and_leaves_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("iTunesDB");
        write(&file, b"one, and longer").unwrap();
        write(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        assert_eq!(names(dir.path()), ["iTunesDB"]);
    }

    #[test]
    fn a_share_that_cannot_empty_its_drive_cache_is_flushed_plainly() {
        let refused = |code| Err(io::Error::from_raw_os_error(code));
        let mut plain = 0;
        let settled = settle(refused(ENOTSUP), || {
            plain += 1;
            Ok(())
        });
        // only a Mac asks for it
        assert_eq!(settled.is_ok(), cfg!(target_os = "macos"));
        assert_eq!(plain, i32::from(cfg!(target_os = "macos")));

        // any other failure is one, and a flush that worked is not repeated
        assert!(settle(refused(28), || unreachable!()).is_err());
        assert!(settle(Ok(()), || unreachable!()).is_ok());

        let dir = tempfile::tempdir().unwrap();
        plain_flush(&File::create(dir.path().join("a")).unwrap()).unwrap();
    }

    /// Writes, replaces and removes one small file of its own.
    #[test]
    #[ignore = "writes to the folder in SONY_SYNC_SHARE, on a network share"]
    fn it_replaces_a_file_on_a_share() {
        let share = std::env::var("SONY_SYNC_SHARE").unwrap();
        let file = Path::new(&share).join(".media-ferry-test.m3u8");
        write(&file, &[b'x'; 9000]).unwrap();
        write(&file, b"short").unwrap();
        let read = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(read, b"short");
    }

    #[test]
    fn a_failure_leaves_what_was_there() {
        let dir = tempfile::tempdir().unwrap();
        // a folder with something in it cannot be replaced by a file
        let taken = dir.path().join("Mix.m3u8");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("x"), "x").unwrap();
        assert!(write(&taken, b"new").is_err());
        assert_eq!(names(dir.path()), ["Mix.m3u8"]);
        assert_eq!(names(&taken), ["x"]);

        assert!(write(&dir.path().join("no folder/a"), b"new").is_err());
        assert_eq!(names(dir.path()), ["Mix.m3u8"]);
    }
}
