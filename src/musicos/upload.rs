//! Sending a file. The player collects the pieces beside its music, checks the
//! checksum, and only then puts the file in place.
//!
//! This does not ask whether the app may write to the player. What calls it in
//! a sync has to, with a `storage::target::Target`, as every step that writes.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use serde_json::json;
use sha2::{Digest, Sha256};

use super::client::{self, answer, text, Client, Kind, Result, Storage, Trouble};

/// The service takes no piece over 2 MB.
const LARGEST_PIECE: usize = 1024 * 1024;
const PIECE: usize = 256 * 1024;

/// Where a file goes.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub storage: Storage,
    /// Its path in the music folder.
    pub rel: &'a str,
    /// Replace the file that is there. Without it, one that is there stays and
    /// the upload fails with [`Kind::Conflict`].
    pub replace: bool,
    /// The sync session it belongs to.
    pub session: Option<&'a str>,
}

/// An upload that did not work.
#[derive(Debug, PartialEq, Eq)]
pub struct Failed {
    pub why: Trouble,
    /// The new file may be in place all the same: the player was told to put it
    /// there, and gave no good answer.
    pub may_be_there: bool,
}

impl From<Trouble> for Failed {
    fn from(why: Trouble) -> Self {
        Self {
            why,
            may_be_there: false,
        }
    }
}

/// Sends the file `from`. `go_on` hears how many bytes the player has, and says
/// whether to go on; if not, nothing is left on the player.
pub fn send(
    player: &Client,
    from: &Path,
    to: Place,
    go_on: &mut dyn FnMut(u64) -> bool,
) -> std::result::Result<(), Failed> {
    let unread = |e: std::io::Error| {
        Trouble::new(Kind::Other, format!("cannot read {}: {e}", from.display()))
    };
    let path = to.storage.path(to.rel)?;
    let mut file = File::open(from).map_err(unread)?;
    // read twice, as the player wants the checksum first: this computer's disk
    // is far faster than the Wi-Fi
    let mut sum = Sha256::new();
    let size = std::io::copy(&mut file, &mut sum).map_err(unread)?;
    let sum = hex::encode(sum.finalize());
    file.rewind().map_err(unread)?;

    let mut ask = json!({ "path": path, "size": size, "sha256": sum, "overwrite": to.replace });
    if let Some(id) = to.session {
        ask["sync_id"] = json!(id);
    }
    let begin = "/api/v1/uploads";
    let begun = client::json(answer(begin, player.request("POST", begin).send_json(ask))?)?;
    let upload = format!("{begin}/{}", text(&begun, "upload_id")?);
    let piece = match begun["chunk_size"].as_u64() {
        None | Some(0) => PIECE,
        Some(n) => usize::try_from(n).map_or(LARGEST_PIECE, |n| n.min(LARGEST_PIECE)),
    };
    if let Err(why) = pieces(player, &upload, &mut file, size, piece, go_on, &unread) {
        // else the player drops it by itself after 10 minutes, and takes only
        // two uploads at a time
        let _ = player.request("DELETE", &upload).call();
        return Err(why.into());
    }

    let end = format!("{upload}/complete");
    // it reads the whole file for the checksum first
    let done = answer(&end, player.slow_request("POST", &end).call()).and_then(client::json);
    match done {
        Ok(done) if done["sha256"] == sum => Ok(()),
        Ok(_) => Err(Failed {
            why: Trouble::new(
                Kind::Other,
                format!("{} is not the same on the Walkman", to.rel),
            ),
            may_be_there: true,
        }),
        Err(why) => Err(Failed {
            why,
            may_be_there: true,
        }),
    }
}

fn pieces(
    player: &Client,
    upload: &str,
    file: &mut File,
    size: u64,
    piece: usize,
    go_on: &mut dyn FnMut(u64) -> bool,
    unread: &dyn Fn(std::io::Error) -> Trouble,
) -> Result<()> {
    let mut at = 0;
    let mut part = Vec::with_capacity(piece);
    while at < size {
        part.clear();
        let want = (size - at).min(piece as u64);
        Read::by_ref(file)
            .take(want)
            .read_to_end(&mut part)
            .map_err(unread)?;
        if part.len() as u64 != want {
            return Err(Trouble::new(
                Kind::Other,
                "the file changed while it was sent",
            ));
        }
        let request = player
            .request("PATCH", upload)
            .set("Upload-Offset", &at.to_string())
            .set("Content-Type", "application/octet-stream");
        let said = client::json(answer(upload, request.send_bytes(&part))?)?;
        at += want;
        if said["offset"] != at {
            return Err(Trouble::new(
                Kind::Other,
                format!("sent {at} bytes, and the Walkman has {}", said["offset"]),
            ));
        }
        if !go_on(at) {
            return Err(Trouble::new(Kind::Other, "stopped"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::stand_in::{Fault, StandIn};
    use super::*;

    const REL: &str = "Tëst/02 100% & #2.flac";

    fn place(replace: bool) -> Place<'static> {
        Place {
            storage: Storage::Sd,
            rel: REL,
            replace,
            session: None,
        }
    }

    /// Sends a song of 700 KB, in three pieces.
    fn sent(player: &StandIn, replace: bool) -> std::result::Result<(), Failed> {
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), song_bytes()).unwrap();
        send(&player.client(), song.path(), place(replace), &mut |_| true)
    }

    fn song_bytes() -> Vec<u8> {
        (0..700 * 1024u32).map(|n| (n % 251) as u8).collect()
    }

    fn there(player: &StandIn) -> Option<Vec<u8>> {
        player.file(&format!("/sd/{REL}"))
    }

    #[test]
    fn a_file_arrives_as_it_is() {
        let player = StandIn::new(Fault::None);
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), song_bytes()).unwrap();
        let mut heard = vec![];
        send(&player.client(), song.path(), place(false), &mut |at| {
            heard.push(at);
            true
        })
        .unwrap();
        assert_eq!(there(&player), Some(song_bytes()));
        assert_eq!(heard, [256 * 1024, 512 * 1024, 700 * 1024]);
    }

    #[test]
    fn an_empty_file_arrives_too() {
        let player = StandIn::new(Fault::None);
        let empty = tempfile::NamedTempFile::new().unwrap();
        send(&player.client(), empty.path(), place(false), &mut |_| true).unwrap();
        assert_eq!(there(&player), Some(vec![]));
    }

    #[test]
    fn a_file_that_is_there_is_replaced_only_when_asked() {
        let player = StandIn::new(Fault::None);
        player.put(&format!("/sd/{REL}"), b"old");
        let failed = sent(&player, false).unwrap_err();
        assert_eq!(failed.why.kind, Kind::Conflict);
        assert!(!failed.may_be_there);
        assert_eq!(there(&player), Some(b"old".to_vec()));
        sent(&player, true).unwrap();
        assert_eq!(there(&player), Some(song_bytes()));
    }

    #[test]
    fn a_refused_piece_leaves_nothing() {
        let player = StandIn::new(Fault::Piece);
        let failed = sent(&player, false).unwrap_err();
        assert!(!failed.may_be_there);
        assert_eq!(there(&player), None);
        assert!(!player.upload_open());
    }

    #[test]
    fn stopping_leaves_nothing() {
        let player = StandIn::new(Fault::None);
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), song_bytes()).unwrap();
        let said = send(&player.client(), song.path(), place(false), &mut |_| false);
        assert!(!said.unwrap_err().may_be_there);
        assert_eq!(there(&player), None);
        assert!(!player.upload_open());
    }

    #[test]
    fn a_file_that_may_be_there_is_told() {
        for fault in [Fault::Complete, Fault::OtherSum] {
            let failed = sent(&StandIn::new(fault), false).unwrap_err();
            assert!(failed.may_be_there, "{fault:?}");
        }
    }

    #[test]
    fn a_damaged_file_is_not_put_in_place() {
        let player = StandIn::new(Fault::Damaged);
        assert!(sent(&player, false).is_err());
        assert_eq!(there(&player), None);
    }

    #[test]
    fn a_session_that_ended_is_told() {
        let player = StandIn::new(Fault::None);
        let song = tempfile::NamedTempFile::new().unwrap();
        let mut to = place(false);
        to.session = Some("gone");
        let failed = send(&player.client(), song.path(), to, &mut |_| true).unwrap_err();
        assert_eq!(failed.why.kind, Kind::NotFound);
    }

    #[test]
    fn a_path_outside_the_music_folder_is_not_sent() {
        let player = StandIn::new(Fault::None);
        let song = tempfile::NamedTempFile::new().unwrap();
        let mut to = place(true);
        to.rel = "../../etc/passwd";
        assert!(send(&player.client(), song.path(), to, &mut |_| true).is_err());
        assert!(player.changed_nothing());
    }
}
