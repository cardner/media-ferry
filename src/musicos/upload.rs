//! Sending a file. The player collects the pieces beside its music, checks the
//! checksum, and only then puts the file in place.
//!
//! This does not ask whether the app may write to the player. A sync asks that
//! with a `storage::target::Target`, through which `player` is called.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::client::{self, answer, text, Client, Kind, Result, Storage, Trouble};
use super::player::same_on_card;

/// The service takes no piece over 2 MB.
const LARGEST_PIECE: usize = 1024 * 1024;
const PIECE: usize = 256 * 1024;
const UPLOADS: &str = "/api/v1/uploads";

/// What is sent: read once for its checksum, and again to send it.
trait Source: Read + Seek {}
impl<T: Read + Seek> Source for T {}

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
    /// What the player has of it, when it was not told to [`drop_it`].
    pub left: Option<Box<Unfinished>>,
}

/// An upload that was cut off. The player waits 10 minutes for the rest, and in
/// that time takes no other file of that name, and only two uploads in all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unfinished {
    /// Its address on the player.
    upload: String,
    path: String,
    size: u64,
    sum: String,
    piece: usize,
    /// The player was told to put the file in place, and gave no answer.
    told: bool,
}

/// How an upload comes along.
pub enum Step<'a> {
    /// The player waits for the file now, or for the rest of it.
    Begun(&'a Unfinished),
    /// The player has this many bytes.
    Has(u64),
}

impl Unfinished {
    /// Whether it is for this file, or for one in this folder. Capitals make no
    /// difference: neither do they to the player, which keeps the name for it.
    pub(super) fn is_for(&self, storage: Storage, rel: &str) -> bool {
        let ours = same_on_card(&self.path);
        storage.path(rel).is_ok_and(|path| {
            let rest = ours.strip_prefix(&same_on_card(&path));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    /// How much of it the player has; `None` when it forgot it, as it does when
    /// it restarts.
    fn has(&self, player: &Client) -> Result<Option<u64>> {
        let said = answer(&self.upload, player.request("GET", &self.upload).call());
        match said.and_then(client::json) {
            Ok(said) => Ok(said["offset"].as_u64().filter(|at| *at <= self.size)),
            // it is for another card, or was begun before the app was paired anew
            Err(t) if matches!(t.kind, Kind::NotFound | Kind::Conflict | Kind::Forbidden) => {
                Ok(None)
            }
            Err(t) => Err(t),
        }
    }
}

impl From<Trouble> for Failed {
    fn from(why: Trouble) -> Self {
        Self {
            why,
            may_be_there: false,
            left: None,
        }
    }
}

/// Sends the file `from`, and gives its size. `go_on` hears how it comes along,
/// and says whether to go on; if not, nothing is left on the player.
/// With what was `left` of an upload to this place it goes on from there, if it
/// is the same file.
pub fn send(
    player: &Client,
    from: &Path,
    to: Place,
    left: Option<Box<Unfinished>>,
    go_on: &mut dyn FnMut(Step) -> bool,
) -> std::result::Result<u64, Failed> {
    let unread = |e: std::io::Error| {
        Trouble::new(Kind::Other, format!("cannot read {}: {e}", from.display()))
    };
    let mut file = File::open(from).map_err(unread)?;
    send_from(player, &mut file, to, left, go_on, &unread)
}

/// Sends a text as a file.
pub fn send_text(
    player: &Client,
    body: &str,
    to: Place,
    left: Option<Box<Unfinished>>,
    go_on: &mut dyn FnMut(Step) -> bool,
) -> std::result::Result<u64, Failed> {
    let unread = |e: std::io::Error| Trouble::new(Kind::Other, e.to_string());
    let mut body = Cursor::new(body.as_bytes());
    send_from(player, &mut body, to, left, go_on, &unread)
}

fn send_from(
    player: &Client,
    mut file: &mut dyn Source,
    to: Place,
    left: Option<Box<Unfinished>>,
    go_on: &mut dyn FnMut(Step) -> bool,
    unread: &dyn Fn(std::io::Error) -> Trouble,
) -> std::result::Result<u64, Failed> {
    let path = to.storage.path(to.rel)?;
    // read twice, as the player wants the checksum first: this computer's disk
    // is far faster than the Wi-Fi
    let mut sum = Sha256::new();
    let size = std::io::copy(&mut file, &mut sum).map_err(unread)?;
    let sum = hex::encode(sum.finalize());
    let away = |t: &Trouble| t.kind == Kind::Away;
    let mut known = None;
    if let Some(left) = left {
        let failed = |why, left| Failed {
            why,
            may_be_there: false,
            left: Some(left),
        };
        let same = left.path == path && left.size == size && left.sum == sum;
        match left.has(player) {
            Ok(Some(at)) if same => known = Some((left, at)),
            Ok(Some(_)) => {
                if let Err(why) = drop_it(player, &left) {
                    return Err(failed(why, left));
                }
            }
            // it has forgotten it, or put it in place before its answer was lost
            Ok(None) if same && left.told => match is_there(player, &path, size, &sum) {
                Ok(true) => return Ok(size),
                Ok(false) => {}
                Err(why) => return Err(failed(why, left)),
            },
            Ok(None) => {}
            Err(why) => return Err(failed(why, left)),
        }
    }
    // It answers, but has forgotten the upload, as after this computer slept for
    // long. Then the file starts again, once.
    let mut again = false;
    let done = loop {
        let (upload, at) = match known.take() {
            Some(known) => known,
            None => match begin(player, &path, size, &sum, to)? {
                Some(upload) => (upload, 0),
                // the list left it out, as it does with one it cannot read
                None => return Ok(size),
            },
        };
        file.seek(SeekFrom::Start(at)).map_err(unread)?;
        let sent = match go_on(Step::Begun(&upload)) {
            true => pieces(player, &upload, file, at, go_on, unread),
            false => Err(stopped()),
        };
        if let Err(why) = sent {
            // one that does not answer cannot be told, and may be back in time
            if why.kind == Kind::NotFound && !again {
                again = true;
                continue;
            }
            let keep = away(&why) || drop_it(player, &upload).is_err();
            return Err(Failed {
                left: keep.then_some(upload),
                ..why.into()
            });
        }

        let end = format!("{}/complete", upload.upload);
        let done =
            answer(&end, player.file_request("POST", &end, size).call()).and_then(client::json);
        if done.as_ref().is_err_and(|t| t.kind == Kind::NotFound)
            && !again
            && !is_there(player, &path, size, &sum).unwrap_or(true)
        {
            again = true;
            continue;
        }
        break (done, upload);
    };
    let (done, mut upload) = done;
    match done {
        Ok(done) if done["sha256"] == sum => Ok(size),
        Ok(_) => Err(Failed {
            why: Trouble::new(
                Kind::Other,
                format!("{} is not the same on the Walkman", to.rel),
            ),
            may_be_there: true,
            left: None,
        }),
        Err(why) if away(&why) => {
            upload.told = true;
            Err(Failed {
                why,
                may_be_there: true,
                left: Some(upload),
            })
        }
        // only its answer may have been lost
        Err(_) if is_there(player, &path, size, &sum) == Ok(true) => Ok(size),
        // or it was never told, and has the upload still
        Err(why) => {
            upload.told = true;
            Err(Failed {
                why,
                may_be_there: true,
                left: drop_it(player, &upload).is_err().then_some(upload),
            })
        }
    }
}

fn stopped() -> Trouble {
    Trouble::new(Kind::Stopped, "you stopped it")
}

/// Announces a file. `None`: the player has this very one.
fn begin(
    player: &Client,
    path: &str,
    size: u64,
    sum: &str,
    to: Place,
) -> Result<Option<Box<Unfinished>>> {
    let mut ask = json!({ "path": path, "size": size, "sha256": sum, "overwrite": to.replace });
    if let Some(id) = to.session {
        ask["sync_id"] = json!(id);
    }
    // it reads a file of that name that is there, to compare the two
    let asked = player.file_request("POST", UPLOADS, size).send_json(ask);
    let begun = match answer(UPLOADS, asked) {
        Err(t) if t.kind == Kind::Duplicate => return Ok(None),
        begun => client::json(begun?)?,
    };
    Ok(Some(Box::new(Unfinished {
        upload: format!("{UPLOADS}/{}", text(&begun, "upload_id")?),
        path: path.to_string(),
        size,
        sum: sum.to_string(),
        piece: match begun["chunk_size"].as_u64() {
            None | Some(0) => PIECE,
            Some(n) => usize::try_from(n).map_or(LARGEST_PIECE, |n| n.min(LARGEST_PIECE)),
        },
        told: false,
    })))
}

/// Makes the player forget an unfinished upload. One it does not know is
/// forgotten already.
pub(super) fn drop_it(player: &Client, left: &Unfinished) -> Result<()> {
    match answer(&left.upload, player.request("DELETE", &left.upload).call()) {
        Err(t) if t.kind != Kind::NotFound => Err(t),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Whether the player has this very file: it refuses to take it once more.
fn is_there(player: &Client, path: &str, size: u64, sum: &str) -> Result<bool> {
    let ask = json!({ "path": path, "size": size, "sha256": sum, "overwrite": false });
    let asked = player.file_request("POST", UPLOADS, size).send_json(ask);
    match answer(UPLOADS, asked).and_then(client::json) {
        Err(t) if t.kind == Kind::Duplicate => Ok(true),
        Err(t) if t.kind == Kind::Away => Err(t),
        Err(_) => Ok(false),
        Ok(begun) => {
            if let Ok(id) = text(&begun, "upload_id") {
                let _ = player.request("DELETE", &format!("{UPLOADS}/{id}")).call();
            }
            Ok(false)
        }
    }
}

/// Sends what the player does not have: all from `at` on, where `file` is.
fn pieces(
    player: &Client,
    to: &Unfinished,
    mut file: &mut dyn Source,
    mut at: u64,
    go_on: &mut dyn FnMut(Step) -> bool,
    unread: &dyn Fn(std::io::Error) -> Trouble,
) -> Result<()> {
    let (upload, size, piece) = (to.upload.as_str(), to.size, to.piece);
    let mut part = Vec::with_capacity(piece);
    while at < size {
        part.clear();
        let want = (size - at).min(piece as u64);
        Read::by_ref(&mut file)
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
        if !go_on(Step::Has(at)) {
            return Err(stopped());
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
    fn sent(player: &StandIn, replace: bool) -> std::result::Result<u64, Failed> {
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), song_bytes()).unwrap();
        send(
            &player.client(),
            song.path(),
            place(replace),
            None,
            &mut |_| true,
        )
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
        send(
            &player.client(),
            song.path(),
            place(false),
            None,
            &mut |step| {
                if let Step::Has(at) = step {
                    heard.push(at);
                }
                true
            },
        )
        .unwrap();
        assert_eq!(there(&player), Some(song_bytes()));
        assert_eq!(heard, [256 * 1024, 512 * 1024, 700 * 1024]);
    }

    #[test]
    fn an_empty_file_arrives_too() {
        let player = StandIn::new(Fault::None);
        let empty = tempfile::NamedTempFile::new().unwrap();
        send(
            &player.client(),
            empty.path(),
            place(false),
            None,
            &mut |_| true,
        )
        .unwrap();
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
        let said = send(
            &player.client(),
            song.path(),
            place(false),
            None,
            &mut |_| false,
        );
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
    fn a_file_that_is_there_already_counts_as_sent() {
        // the answer was lost, or the player's list left the file out
        let player = StandIn::new(Fault::LostComplete);
        assert_eq!(sent(&player, false), Ok(700 * 1024));
        assert_eq!(sent(&player, false), Ok(700 * 1024));
        assert_eq!(there(&player), Some(song_bytes()));
        assert!(!player.upload_open());
    }

    #[test]
    fn a_text_arrives_too() {
        let player = StandIn::new(Fault::None);
        send_text(
            &player.client(),
            "Zo\u{eb}\n",
            place(true),
            None,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(there(&player), Some("Zo\u{eb}\n".into()));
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
        let failed = send(&player.client(), song.path(), to, None, &mut |_| true).unwrap_err();
        assert_eq!(failed.why.kind, Kind::NoSession);
    }

    #[test]
    fn a_path_outside_the_music_folder_is_not_sent() {
        let player = StandIn::new(Fault::None);
        let song = tempfile::NamedTempFile::new().unwrap();
        let mut to = place(true);
        to.rel = "../../etc/passwd";
        assert!(send(&player.client(), song.path(), to, None, &mut |_| true).is_err());
        assert!(player.changed_nothing());
    }

    /// Without asking first, a file that replaces another would be sent again.
    #[test]
    fn a_file_in_place_whose_answer_was_lost_is_not_sent_again() {
        let player = StandIn::new(Fault::LosesAnswers);
        player.put(&format!("/sd/{REL}"), b"old");
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), song_bytes()).unwrap();
        let mut left = None;
        for _ in 0..3 {
            let client = player.client();
            match send(&client, song.path(), place(true), left, &mut |_| true) {
                Ok(_) => break,
                Err(failed) => left = Some(failed.left.expect("it can go on")),
            }
            assert!(left.is_some());
        }
        assert_eq!(there(&player), Some(song_bytes()));
        assert_eq!(player.received(), song_bytes().len());
        assert!(!player.upload_open());
    }
}
