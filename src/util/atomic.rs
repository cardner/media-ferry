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
