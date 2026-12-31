//! What a sync left open on a player, also when the app could not end it: it
//! crashed, or its window was closed. The player would keep the next sync out
//! until it gives up waiting, so a note on this computer says what is open.
//!
//! The app holds the note while it syncs. One that another copy of the app
//! holds is about a sync that still runs, and is left alone.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{known, Known};
use crate::musicos::upload::Unfinished;
use crate::paths;

/// What a player still has open after a sync that was cut off. It keeps the next
/// one out for 5 minutes, and a file of the same name for 10.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct LeftOpen {
    pub(super) session: Option<String>,
    /// A session was asked for, and the answer never came.
    pub(super) maybe: bool,
    pub(super) uploads: Vec<Unfinished>,
}

/// A serial is plain letters and digits, with dashes.
fn path(serial: &str) -> PathBuf {
    let folder = paths::data_root().join(".sony-sync").join("unsaved");
    folder.join(format!("{serial}.open.json"))
}

/// Opens the note for this copy of the app alone; `None` when another has it.
/// The system lets go of it when the app ends, however it does.
fn hold(path: &PathBuf, create: bool) -> Option<File> {
    let mut how = OpenOptions::new();
    how.read(true).write(true).create(create).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        how.share_mode(0);
    }
    let file = how.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the file is open, and the call touches no memory of ours
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if held != 0 {
            return None;
        }
    }
    Some(file)
}

/// Holds the note of a player from now on, and takes in what it says. Without
/// `create` only one that is there. Whether it was taken now.
pub(super) fn take(serial: &str, create: bool) -> bool {
    let mut known = known();
    if known.notes.contains_key(serial) {
        return false;
    }
    let path = path(serial);
    if create {
        let _ = path.parent().map(fs::create_dir_all);
    }
    let Some(mut file) = hold(&path, create) else {
        return false;
    };
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    // one that was not written whole says nothing: the player gives up by itself
    if let Ok(left) = serde_json::from_str::<LeftOpen>(&text) {
        // what this run of the app knows itself is newer
        known.left_open.entry(serial.to_string()).or_insert(left);
    }
    known.notes.insert(serial.to_string(), file);
    true
}

/// Writes down what is open now. Without the note only a crash costs the user
/// the wait: no reason to stop a sync.
pub(super) fn write(serial: &str) {
    let mut known = known();
    let open = open_now(&known, serial);
    let Some(file) = known.notes.get_mut(serial) else {
        return;
    };
    let text = match open == LeftOpen::default() {
        true => String::new(),
        false => serde_json::to_string(&open).unwrap_or_default(),
    };
    let _ = file
        .set_len(0)
        .and_then(|()| file.seek(SeekFrom::Start(0)))
        .and_then(|_| file.write_all(text.as_bytes()));
}

fn open_now(known: &Known, serial: &str) -> LeftOpen {
    let mut open = known.left_open.get(serial).cloned().unwrap_or_default();
    let session = known.players.get(serial).and_then(|p| p.session.as_ref());
    if let Some(id) = session.and_then(|s| s.id.clone()) {
        open.session = Some(id);
    }
    open.uploads.extend(known.sending.get(serial).cloned());
    open
}

/// Lets go of the note, with what is still open.
pub(super) fn release(serial: &str) {
    write(serial);
    known().notes.remove(serial);
}

/// The player is forgotten, and so is what was open on it.
pub fn forget_left(serial: &str) {
    let mut known = known();
    known.left_open.remove(serial);
    known.notes.remove(serial);
    let _ = fs::remove_file(path(serial));
}

/// As if the app had crashed: nothing it knew is left but its files.
#[cfg(test)]
pub fn crash(serial: &str) {
    let mut known = known();
    known.players.remove(serial);
    known.left_open.remove(serial);
    known.sending.remove(serial);
    known.notes.remove(serial);
}

/// Another copy of the app that syncs with this player.
#[cfg(test)]
pub fn held_elsewhere(serial: &str) -> File {
    hold(&path(serial), false).expect("a note that nobody holds")
}
