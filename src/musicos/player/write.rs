//! Changing a Walkman on Wi-Fi. `storage` calls this for an address, once a
//! `storage::target::Target` allowed it.
//!
//! A sync opens a session first ([`begin`]) and ends it after ([`finish`]). When
//! something goes wrong that every later change would run into as well (no
//! answer, a refused token, a card that is gone), the session keeps that: the
//! changes after it fail at once, and the player is not asked again.
//!
//! No answer is waited out first ([`come_back`]): the Wi-Fi may be back in a
//! moment. Then the same change is made again, so each of them must be right
//! also when it was done the first time and only the answer was lost.
//!
//! What was changed is noted in the list and the record the app holds, so they
//! stay right without listing the card anew.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use unicode_normalization::is_nfc;

use super::left::{self, LeftOpen};
use super::{
    client, keep_rooms, known, parts, record, same_on_card, stop, walked, with, Read, FRESH,
};
use crate::musicos::change::{self, Look, Totals};
use crate::musicos::client::{Client, Kind, Result, Storage, Trouble};
use crate::musicos::listing::Listed;
use crate::musicos::names;
use crate::musicos::upload::{self, Failed, Place, Step, Unfinished};
use crate::storage::target::Target;
use crate::storage::{display_rel, fold_rel, is_audio, MANIFEST_NAME};
use crate::util::clock;

/// How often a session that the player ended early is opened again for one
/// change.
const SESSIONS: u32 = 3;
/// How long a sync waits for a player that does not answer any more: time to
/// come back into the Wi-Fi's reach, or to restart. A computer that slept goes
/// on by itself, as its clock stands still meanwhile.
const BACK: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 120_000 });
/// Between two looks for it.
pub(super) const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 2000 });
/// How often it is looked for when nothing is being changed: the user waits.
pub(super) const LOOKS: u32 = 3;
/// How often it may go away during one change.
const RETURNS: u32 = 5;

pub(super) struct Session {
    storage: Storage,
    /// `None` after the player ended it, until the next change.
    pub(super) id: Option<String>,
    changed: bool,
    /// Why no more changes can be made.
    lost: Option<Trouble>,
}

/// Ends what was left open, as far as the player answers. With `resume` the last
/// upload stays, as the next sync may go on with it: the player takes two. An
/// error when the session is still open.
fn close_left(client: &Client, serial: &str, resume: bool) -> Result<()> {
    let Some(left) = known().left_open.remove(serial) else {
        return Ok(());
    };
    // whatever else it says, asking again would not help
    let away = |ended: Result<()>| ended.is_err_and(|t| t.kind == Kind::Away);
    let mut uploads = left.uploads;
    let last = if resume { uploads.pop() } else { None };
    uploads.retain(|u| away(upload::drop_it(client, u)));
    uploads.extend(last);
    let session = left.session.filter(|id| away(change::cancel(client, id)));
    let still_open = session.is_some();
    if session.is_some() || left.maybe || !uploads.is_empty() {
        let left = LeftOpen {
            session,
            uploads,
            ..left
        };
        known().left_open.insert(serial.to_string(), left);
    }
    match still_open {
        true => Err(Trouble::new(Kind::Away, "the Walkman does not answer")),
        false => Ok(()),
    }
}

/// Ends what a sync left open when the app was gone before it could, so that
/// the player does not wait for it. It looks for new songs then, if there are.
pub(super) fn close_from_before(serial: &str) {
    if !left::take(serial, false) {
        return;
    }
    if let Ok(client) = client(serial) {
        let _ = close_left(&client, serial, true);
    }
    left::release(serial);
}

/// Drops the uploads that were kept to go on with, those that `which` picks: the
/// player keeps their names and two places for them. Gives how many.
fn let_go(client: &Client, serial: &str, which: &dyn Fn(&Unfinished) -> bool) -> Result<usize> {
    let (going, stay): (Vec<_>, Vec<_>) = {
        let mut known = known();
        let Some(left) = known.left_open.get_mut(serial) else {
            return Ok(0);
        };
        std::mem::take(&mut left.uploads)
            .into_iter()
            .partition(|u| which(u))
    };
    let (mut dropped, mut kept, mut away) = (0, stay, None);
    for upload in going {
        match upload::drop_it(client, &upload) {
            Err(t) if t.kind == Kind::Away => {
                kept.push(upload);
                away = Some(t);
            }
            // whatever else it says, asking again would not help
            Ok(()) | Err(_) => dropped += 1,
        }
    }
    if let Some(left) = known().left_open.get_mut(serial) {
        left.uploads = kept;
    }
    away.map_or(Ok(dropped), Err)
}

/// How a session ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Finished {
    Unchanged,
    /// `looking`: the player looks for new songs now, with all changes made.
    Changed {
        looking: bool,
    },
    /// Why not all changes were made.
    Lost(String),
}

/// Where a path is, or an error for one that is no address.
fn place(path: &str) -> io::Result<(&str, Storage, &str)> {
    parts(path).ok_or_else(|| io::Error::other("bad address"))
}

/// Why nothing can be written to this folder, by what the player said last.
pub fn refusal(folder: &str) -> Option<String> {
    let writable = with(folder, |p, storage, _| {
        let room = p.rooms.iter().find(|r| r.storage == storage)?;
        Some((room.writable, storage.shown()))
    });
    match writable {
        Some((true, _)) => None,
        Some((false, what)) => Some(format!("The Walkman's {what} is read-only.")),
        None => Some("The Walkman is not connected over Wi-Fi any more.".into()),
    }
}

/// Whether an error says that nothing more can be changed for now.
pub fn is_lost(e: &io::Error) -> bool {
    let trouble = e.get_ref().and_then(|e| e.downcast_ref::<Trouble>());
    trouble.is_some_and(|t| change::ends_all(t.kind))
}

/// Opens a session, if the storage is still as it was listed. The player shows
/// how much of the `totals` it has, if they are known.
pub fn begin(on: &Target, totals: Option<Totals>) -> io::Result<()> {
    let (serial, storage, _) = place(on.folder())?;
    stop::check(serial).map_err(io::Error::other)?;
    left::take(serial, true);
    let opened = patiently(serial, storage, &mut |c| {
        close_left(c, serial, true)?;
        open(c, serial, storage, totals)
    });
    let id = opened.map_err(|t| {
        left::release(serial);
        io::Error::other(t)
    })?;
    if let Some(player) = known().players.get_mut(serial) {
        player.session = Some(Session {
            storage,
            id: Some(id),
            changed: false,
            lost: None,
        });
    }
    left::write(serial);
    Ok(())
}

fn open(client: &Client, serial: &str, storage: Storage, totals: Option<Totals>) -> Result<String> {
    is_same(client, serial, storage)?;
    let maybe_ours = |now: Option<bool>| {
        let mut known = known();
        let left = known.left_open.entry(serial.to_string()).or_default();
        left.maybe = now.unwrap_or(left.maybe);
        left.maybe
    };
    let mut begun = change::begin(client, storage, totals);
    if begun.as_ref().is_err_and(|t| t.kind == Kind::Conflict) && maybe_ours(None) {
        // it is the one whose answer was lost, if the player lets this app end it
        if let Some(id) = change::ours(client)? {
            match change::cancel(client, &id) {
                Err(t) if t.kind == Kind::Away => return Err(t),
                Ok(()) | Err(_) => begun = change::begin(client, storage, totals),
            }
        }
    }
    match &begun {
        Err(t) if t.kind == Kind::Away => maybe_ours(Some(true)),
        // still in doubt after anything else but a session of its own
        Err(_) => maybe_ours(None),
        Ok(_) => maybe_ours(Some(false)),
    };
    begun.map_err(|t| match t.kind {
        Kind::Conflict => Trouble::new(
            Kind::Conflict,
            "another sync with the Walkman is open, or one that was cut off. It ends by itself after 5 minutes without a change; try again then",
        ),
        _ => t,
    })
}

/// The plan is for the files that were listed. A card put in since then has
/// other ones: it differs in its size, or in the app's record on it.
fn is_same(client: &Client, serial: &str, storage: Storage) -> Result<()> {
    let rooms = client.storages()?;
    let now = rooms.iter().find(|r| r.storage == storage);
    let now = now.ok_or_else(|| gone(storage))?.total;
    let before = {
        let known = known();
        let player = known.players.get(serial);
        let room = player.and_then(|p| p.rooms.iter().find(|r| r.storage == storage));
        let read = player.and_then(|p| p.read.get(storage.name()));
        room.map(|r| {
            let record = read.and_then(|r| r.record.clone());
            (r.total, record, read.and_then(|r| r.sending.clone()))
        })
    };
    let same = match before {
        Some((total, Some(before), sending)) => {
            total == now && {
                let there = record(client, storage)?;
                there == before || (sending.is_some() && there == sending)
            }
        }
        Some((total, None, _)) => total == now,
        // it did not answer when it was asked last
        None => false,
    };
    if !same {
        return Err(Trouble::new(
            Kind::Gone,
            format!(
                "its {} changed since it was looked at; look again first",
                storage.shown()
            ),
        ));
    }
    keep_rooms(serial, rooms);
    Ok(())
}

fn gone(storage: Storage) -> Trouble {
    Trouble::new(
        Kind::Gone,
        format!("the Walkman's {} is not there any more", storage.shown()),
    )
}

/// Ends the session of this storage.
pub fn finish(on: &Target) -> Finished {
    let Ok((serial, storage, _)) = place(on.folder()) else {
        return Finished::Unchanged;
    };
    let finished = end(serial, storage);
    left::release(serial);
    finished
}

fn end(serial: &str, storage: Storage) -> Finished {
    let session = known()
        .players
        .get_mut(serial)
        .and_then(|p| p.session.take());
    let Some(session) = session else {
        return Finished::Lost("the Walkman was connected anew meanwhile".into());
    };
    if let Some(why) = session.lost {
        // a change whose answer was lost is not in the list
        if let Some(player) = known().players.get_mut(serial) {
            player.read.values_mut().for_each(|r| r.seen = None);
        }
        known()
            .left_open
            .entry(serial.to_string())
            .or_default()
            .session = session.id;
        // it may be back, or never have been away
        if let Ok(client) = client(serial) {
            let _ = close_left(&client, serial, true);
        }
        return Finished::Lost(why.text);
    }
    if let Ok(client) = client(serial) {
        let _ = close_left(&client, serial, false);
    }
    let ended = match (&session.id, session.changed) {
        (Some(id), false) => client(serial)
            .and_then(|c| change::cancel(&c, id))
            .map(|()| false),
        (None, _) => Ok(false),
        // when its answer was lost, the session is not found the next time
        (Some(id), true) => patiently(serial, storage, &mut |client| {
            // one that runs already may have passed the new songs
            let old = change::look(client).is_ok_and(|l| l.running);
            // a commit would be shown as a sync that is finished
            let looks = match stop::was_stopped(serial) {
                true => change::cancel(client, id).map(|()| true)?,
                false => change::commit(client, id)?,
            };
            Ok(looks && !old)
        }),
    };
    if let (Some(id), Err(t)) = (session.id, &ended) {
        if is_away(t.kind) {
            // the next sync ends it, else it would be kept out
            let mut known = known();
            let left = known.left_open.entry(serial.to_string()).or_default();
            left.session = Some(id);
        }
    }
    if session.changed {
        super::seen_changed(serial, storage);
    }
    match (session.changed, ended) {
        // it ends by itself
        (false, _) => Finished::Unchanged,
        (true, Ok(looking)) => Finished::Changed { looking },
        (true, Err(t)) if change::ends_all(t.kind) => Finished::Lost(t.text),
        (true, Err(_)) => Finished::Changed { looking: false },
    }
}

/// Makes a change, in the session if there is one.
fn change<T>(
    serial: &str,
    storage: Storage,
    make: &mut dyn FnMut(&Client, Option<&str>) -> Result<T>,
) -> Result<T> {
    let made = try_change(serial, storage, make);
    let mut known = known();
    let session = known
        .players
        .get_mut(serial)
        .and_then(|p| p.session.as_mut());
    if let Some(session) = session.filter(|s| s.storage == storage) {
        match &made {
            Ok(_) => session.changed = true,
            // the record of what was done is still to be saved
            Err(why) if why.kind == Kind::Stopped => {}
            Err(why) if change::ends_all(why.kind) => session.lost = Some(why.clone()),
            Err(_) => {}
        }
    }
    made
}

fn try_change<T>(
    serial: &str,
    storage: Storage,
    make: &mut dyn FnMut(&Client, Option<&str>) -> Result<T>,
) -> Result<T> {
    let (mut sessions, mut returns) = (0, 0);
    loop {
        match change_once(serial, storage, make) {
            Err(t) if t.kind == Kind::NoSession => {
                keep_session(serial, None);
                sessions += 1;
                if sessions == SESSIONS {
                    return Err(Trouble::new(
                        Kind::Gone,
                        "the Walkman ended the sync several times",
                    ));
                }
            }
            // not once it was given up, which is said of each change after it
            Err(t) if is_away(t.kind) && returns < RETURNS && !is_given_up(serial, storage) => {
                returns += 1;
                come_back(serial, storage)?;
            }
            made => return made,
        }
    }
}

fn is_given_up(serial: &str, storage: Storage) -> bool {
    let known = known();
    let session = known.players.get(serial).and_then(|p| p.session.as_ref());
    session.is_none_or(|s| s.storage != storage || s.lost.is_some())
}

fn change_once<T>(
    serial: &str,
    storage: Storage,
    make: &mut dyn FnMut(&Client, Option<&str>) -> Result<T>,
) -> Result<T> {
    let session = {
        let known = known();
        let session = known.players.get(serial).and_then(|p| p.session.as_ref());
        match session.filter(|s| s.storage == storage) {
            Some(Session { lost: Some(t), .. }) => return Err(t.clone()),
            session => session.map(|s| s.id.clone()),
        }
    };
    let client = client(serial)?;
    let id = match session {
        None => None,
        Some(Some(id)) => Some(id),
        Some(None) => {
            // refused now, it would be for every file after this one
            // it counts from nothing again, and what is left is not known here
            let id = open(&client, serial, storage, None).map_err(|t| match is_away(t.kind) {
                true => t,
                false => Trouble::new(Kind::Gone, t.text),
            })?;
            keep_session(serial, Some(id.clone()));
            Some(id)
        }
    };
    match make(&client, id.as_deref()) {
        Err(t) if t.kind == Kind::NoSession || change::ends_all(t.kind) => Err(t),
        // a card that went away is a file not found, or something else
        Err(t) => match client.storages()?.iter().any(|r| r.storage == storage) {
            true => Err(t),
            false => Err(gone(storage)),
        },
        made => made,
    }
}

/// Asks the player something, and once more when it went away and came back.
/// What `ask` does must do no harm the second time. A sync that has waited for
/// the player in vain does not wait again for each of its questions.
pub(super) fn patiently<T>(
    serial: &str,
    storage: Storage,
    ask: &mut dyn FnMut(&Client) -> Result<T>,
) -> Result<T> {
    let given_up = {
        let known = known();
        let session = known.players.get(serial).and_then(|p| p.session.as_ref());
        // away with one storage, it is with the other too
        session.and_then(|s| s.lost.clone())
    };
    if let Some(why) = given_up.filter(|t| is_away(t.kind)) {
        return Err(why);
    }
    let mut returns = 0;
    loop {
        match client(serial).and_then(|c| ask(&c)) {
            Err(t) if is_away(t.kind) && returns < RETURNS => {
                returns += 1;
                come_back(serial, storage)?;
            }
            said => return said,
        }
    }
}

/// Whether the player may answer again later, there or at another address. One
/// that has its address meanwhile is not asked anything else.
pub(super) fn is_away(kind: Kind) -> bool {
    matches!(kind, Kind::Away | Kind::OtherPlayer)
}

/// Whom was waited for, each time.
#[cfg(test)]
pub(crate) static WAITS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Waits until the player answers again with the storage as it was.
fn come_back(serial: &str, storage: Storage) -> Result<()> {
    #[cfg(test)]
    WAITS.lock().unwrap().push(serial.to_string());
    known().waited_for.insert(serial.to_string());
    let began = Instant::now();
    let back = loop {
        match look_for(serial, storage) {
            // the user waits for the end
            Err(t) if is_away(t.kind) && stop::is_wanted(serial) => break Err(t),
            Err(t) if is_away(t.kind) && began.elapsed() < BACK => std::thread::sleep(PAUSE),
            Err(t) if is_away(t.kind) => {
                break Err(Trouble::new(
                    Kind::Away,
                    format!(
                        "the Walkman went away, and was not back after {} minutes ({t})",
                        BACK.as_secs() / 60
                    ),
                ))
            }
            back => break back,
        }
    };
    known().waited_for.remove(serial);
    back
}

/// Finds a player that went away, at the address it has now.
fn look_for(serial: &str, storage: Storage) -> Result<()> {
    let client = match client(serial) {
        Ok(client) => client,
        Err(t) if !is_away(t.kind) => return Err(t),
        Err(_) => super::reconnect(serial)?,
    };
    // one that restarts answers before its card is in place
    if !client.storages()?.iter().any(|r| r.storage == storage) {
        return Err(Trouble::new(Kind::Away, gone(storage).text));
    }
    is_same(&client, serial, storage)
}

fn keep_session(serial: &str, id: Option<String>) {
    let mut known = known();
    let player = known.players.get_mut(serial);
    if let Some(session) = player.and_then(|p| p.session.as_mut()) {
        session.id = id;
    }
    drop(known);
    left::write(serial);
}

/// A path as the player spells it, and whether a file has it. The service tells
/// capitals apart where the app and the card do not, so a file keeps the name it
/// has, and a new one goes to the folder that is there.
fn spelled(files: &[Listed], rel: &str) -> Result<(String, bool)> {
    let rel = display_rel(rel);
    let found = if files.iter().any(|f| f.rel == rel) {
        (rel, true)
    } else {
        let wanted = same_on_card(&rel);
        let wanted: Vec<&str> = wanted.split('/').collect();
        let (mut folders, mut like) = (0, None);
        for file in files {
            let folded = same_on_card(&file.rel);
            let shared = folded.split('/').zip(&wanted);
            let shared = shared.take_while(|(a, b)| a == *b).count();
            if shared > folders {
                (folders, like) = (shared, Some(&file.rel));
            }
        }
        let there = like.into_iter().flat_map(|l| l.split('/').take(folders));
        let own = rel.split('/').skip(folders);
        let name: Vec<&str> = there.chain(own).collect();
        (name.join("/"), folders == wanted.len())
    };
    // the service writes accents one way, and finds no file that has the other
    if !is_nfc(&found.0) {
        return Err(Trouble::new(
            Kind::Other,
            "its name is stored in a way that cannot be reached over Wi-Fi; sync it by cable",
        ));
    }
    Ok(found)
}

/// The name of a listed file that differs in its capitals only.
pub(super) fn name_there(folder: &str, rel: &str) -> Option<String> {
    let (there, whole) = spelled(&walked(folder), rel).ok()?;
    whole.then_some(there)
}

/// A library path as the player has it, for a playlist on it.
pub fn spelled_there(folder: &str, rel: &str) -> String {
    let rel = spelled(&walked(folder), rel).map_or_else(|_| display_rel(rel), |(rel, _)| rel);
    names::on_card(&rel)
}

/// [`spelled`] for a file that is to be written. The app takes "Émile" and
/// "émile" for two folders, which the card does not have room for. So one that
/// is there gets the new name first, else each sync would see it as another.
fn settled(serial: &str, storage: Storage, folder: &str, rel: &str) -> Result<(String, bool)> {
    loop {
        let (there, whole) = spelled(&walked(folder), rel)?;
        let wanted = display_rel(rel);
        let mut parts = there.split('/').zip(wanted.split('/'));
        let Some(at) = parts.position(|(a, b)| fold_rel(a) != fold_rel(b)) else {
            return Ok((there, whole));
        };
        let upto = |path: &str| -> Vec<String> {
            path.split('/').take(at + 1).map(str::to_string).collect()
        };
        let old = upto(&there).join("/");
        let mut new = upto(&there);
        new[at] = upto(&wanted)[at].clone();
        // the card takes the two names for one, so it goes by way of a third
        let mut between = new.clone();
        between[at] = format!("renaming {}", new[at]);
        let (new, between) = (new.join("/"), between.join("/"));
        let go = |from: &str, to: &str| {
            rename_on(serial, storage, from, to, false)?;
            note_moved(serial, storage, from, to);
            Ok(())
        };
        go(&old, &between)?;
        if let Err(why) = go(&between, &new) {
            let _ = go(&between, &old);
            return Err(why);
        }
    }
}

/// The size a file had when it was listed or sent.
pub fn size(path: &str) -> Option<u64> {
    let (_, _, rel) = parts(path)?;
    let rel = same_on_card(rel);
    let files = walked(path);
    let file = files.iter().find(|f| same_on_card(&f.rel) == rel)?;
    Some(file.size)
}

/// Sends a file of this computer. `progress` hears how much the player has.
pub fn send(from: &str, to: &str, progress: &mut dyn FnMut(u64)) -> io::Result<u64> {
    let (serial, storage, rel) = place(to)?;
    stop::check(serial).map_err(io::Error::other)?;
    let sent = settled(serial, storage, to, rel).and_then(|(rel, there)| {
        let mut go_on = |step: Step| {
            match step {
                Step::Begun(upload) => note_upload(serial, upload),
                Step::Has(bytes) => progress(bytes),
            }
            stop::goes_on(serial)
        };
        let size = upload_to(serial, storage, &rel, there, &mut |client, place, left| {
            upload::send(client, Path::new(from), place, left, &mut go_on)
        })?;
        note(serial, storage, &rel, Some(size));
        Ok(size)
    });
    sent.map_err(io::Error::other)
}

/// The app may end before the upload does.
fn note_upload(serial: &str, upload: &Unfinished) {
    known().sending.insert(serial.to_string(), upload.clone());
    left::write(serial);
}

type Upload<'a> =
    dyn FnMut(&Client, Place, Option<Box<Unfinished>>) -> std::result::Result<u64, Failed> + 'a;

/// Sends a file with `send`. After the player went away, that goes on with what
/// it has: also with what an earlier sync left there.
fn upload_to(
    serial: &str,
    storage: Storage,
    rel: &str,
    replace: bool,
    send: &mut Upload,
) -> Result<u64> {
    let mut left = {
        let mut known = known();
        let uploads = known.left_open.get_mut(serial).map(|l| &mut l.uploads);
        uploads.and_then(|u| {
            let at = u.iter().position(|u| u.is_for(storage, rel))?;
            Some(Box::new(u.remove(at)))
        })
    };
    let sent = change(serial, storage, &mut |client, session| {
        let place = Place {
            storage,
            rel,
            replace,
            session,
        };
        let mut sent = send(client, place, left.clone());
        if sent.as_ref().is_err_and(|f| f.why.kind == Kind::Stuck)
            && let_go(client, serial, &|_| true)? > 0
        {
            // it takes two files at a time, and one was kept for a later song
            sent = send(client, place, None);
        }
        sent.map_err(|failed| {
            left = failed.left;
            match failed.may_be_there {
                false => failed.why,
                true => Trouble::new(
                    failed.why.kind,
                    format!(
                        "{}. It may be on the Walkman all the same",
                        failed.why.text.trim_end_matches('.')
                    ),
                ),
            }
        })
    });
    let mut known = known();
    known.sending.remove(serial);
    if let (Err(_), Some(left)) = (&sent, left) {
        let open = known.left_open.entry(serial.to_string()).or_default();
        open.uploads.push(*left);
    }
    sent
}

/// Writes a text file, in place of one that is there.
pub fn write_text(path: &str, body: &str) -> io::Result<()> {
    let (serial, storage, rel) = place(path)?;
    if !rel.starts_with('.') {
        stop::check(serial).map_err(io::Error::other)?;
    }
    if rel == MANIFEST_NAME {
        if let Some(player) = known().players.get_mut(serial) {
            let read = player.read.entry(storage.name()).or_default();
            read.sending = Some(body.to_string());
        }
    }
    let written = settled(serial, storage, path, rel).and_then(|(rel, _)| {
        let write = |rel: &str| {
            upload_to(serial, storage, rel, true, &mut |client, place, left| {
                upload::send_text(client, body, place, left, &mut |step| {
                    if let Step::Begun(upload) = step {
                        note_upload(serial, upload);
                    }
                    true
                })
            })
        };
        if !rel.starts_with('.') {
            let size = write(&rel)?;
            note(serial, storage, &rel, Some(size));
            return Ok(());
        }
        // One of the app's records. When the answer to an upload's announcement
        // is lost, the player keeps that name for 10 minutes, and a sync without
        // its record would leave a wrong one. So it gets there by another name,
        // of which there are two.
        let [first, second] = [1, 2].map(|n| format!("{rel}.new{n}"));
        let between = match write(&first) {
            Err(t) if t.kind == Kind::Conflict => write(&second).map(|_| second)?,
            written => written.map(|_| first)?,
        };
        rename_on(serial, storage, &between, &rel, true)
    });
    written.map_err(io::Error::other)?;
    if rel == MANIFEST_NAME {
        if let Some(player) = known().players.get_mut(serial) {
            let read = player.read.entry(storage.name()).or_default();
            read.record = Some(Some(body.to_string()));
        }
    }
    Ok(())
}

/// Moves a file to the player's trash. One that is not there is removed already.
pub fn remove(path: &str) -> io::Result<()> {
    let (serial, storage, rel) = place(path)?;
    stop::check(serial).map_err(io::Error::other)?;
    let removed = spelled(&walked(path), rel).and_then(|(rel, _)| {
        let removed = change(serial, storage, &mut |client, session| {
            let_go(client, serial, &|u| u.is_for(storage, &rel))?;
            change::trash(client, storage, &rel, session)
        });
        match removed {
            Err(t) if t.kind != Kind::NotFound => return Err(t),
            Ok(()) | Err(_) => note(serial, storage, &rel, None),
        }
        Ok(())
    });
    removed.map_err(io::Error::other)
}

/// Gives a file another place on the same storage.
pub fn rename(from: &str, to: &str) -> io::Result<()> {
    let ((serial, storage, old), (other, there, new)) = (place(from)?, place(to)?);
    if (serial, storage) != (other, there) {
        return Err(io::Error::other(
            "files cannot be moved between the storages over Wi-Fi",
        ));
    }
    stop::check(serial).map_err(io::Error::other)?;
    let size = size(from).unwrap_or_default();
    let moved = (|| {
        let (new, _) = settled(serial, storage, to, new)?;
        let (old, _) = spelled(&walked(from), old)?;
        if old == new {
            return Ok(());
        }
        rename_on(serial, storage, &old, &new, false)?;
        note(serial, storage, &old, None);
        note(serial, storage, &new, Some(size));
        Ok(())
    })();
    moved.map_err(|t: Trouble| io::Error::other(t))
}

fn rename_on(serial: &str, storage: Storage, from: &str, to: &str, replace: bool) -> Result<()> {
    let mut asked = false;
    change(serial, storage, &mut |client, session| {
        let_go(client, serial, &|u| {
            u.is_for(storage, from) || u.is_for(storage, to)
        })?;
        match change::rename(client, storage, from, to, replace, session) {
            // it was done the first time, and the answer got lost
            Err(t)
                if asked
                    && matches!(t.kind, Kind::NotFound | Kind::Conflict)
                    && client.has(storage, to)?
                    && !client.has(storage, from)? =>
            {
                Ok(())
            }
            renamed => {
                asked = true;
                renamed
            }
        }
    })
}

/// Puts a change into the list: a file of this size, or none.
fn note(serial: &str, storage: Storage, rel: &str, size: Option<u64>) {
    let mut known = known();
    let Some(player) = known.players.get_mut(serial) else {
        return;
    };
    // its free space is another now
    if let Some(old) = std::time::Instant::now().checked_sub(FRESH) {
        player.asked = old;
    }
    let read = player.read.get_mut(storage.name());
    let Some(Read {
        files: Some(files), ..
    }) = read
    else {
        return;
    };
    let files = Arc::make_mut(files);
    // the player lists no file whose name begins with a dot
    files.retain(|f| f.rel != rel);
    if let Some(size) = size.filter(|_| !rel.starts_with('.') && !rel.contains("/.")) {
        files.push(Listed {
            rel: rel.to_string(),
            size,
            mtime: clock::now().as_secs(),
        });
    }
}

/// Puts the new name of a file or a folder into the list.
fn note_moved(serial: &str, storage: Storage, from: &str, to: &str) {
    let mut known = known();
    let player = known.players.get_mut(serial);
    let read = player.and_then(|p| p.read.get_mut(storage.name()));
    let Some(files) = read.and_then(|r| r.files.as_mut()) else {
        return;
    };
    for file in Arc::make_mut(files) {
        let rest = file.rel.strip_prefix(from);
        if let Some(rest) = rest.filter(|r| r.is_empty() || r.starts_with('/')) {
            file.rel = format!("{to}{rest}");
        }
    }
}

/// How the player's look for new songs is doing.
pub fn look(on: &Target) -> Result<Look> {
    let (serial, storage, _) = parts(on.folder()).ok_or_else(super::not_connected)?;
    patiently(serial, storage, &mut |c| change::look(c))
}

pub fn ask_to_look(on: &Target) -> Result<()> {
    let (serial, ..) = parts(on.folder()).ok_or_else(super::not_connected)?;
    change::ask_to_look(&*client(serial)?)
}

/// The songs on the player, as far as its storages were listed.
pub fn songs(on: &Target) -> usize {
    with(on.folder(), |p, _, _| {
        let lists = p.read.values().filter_map(|r| r.files.as_ref());
        let song = |f: &&Listed| is_audio(f.rel.rsplit('/').next().unwrap_or(&f.rel));
        Some(lists.map(|l| l.iter().filter(song).count()).sum())
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::super::{connect, CableSerials};
    use super::*;
    use crate::musicos::stand_in::{Fault, StandIn};
    use crate::storage::target::Guard;
    use crate::storage::{join, walk_player};

    /// A listed player, and its card to write to.
    fn listed(fault: Fault, files: &[&str]) -> (StandIn, Target) {
        let player = StandIn::own(fault);
        for file in files {
            player.put(&format!("/sd/{file}"), b"song");
        }
        let cable = CableSerials::default();
        let (route, _) = connect(&player.serial, &player.address, StandIn::token(), cable).unwrap();
        let sd = route.folder(Storage::Sd);
        walk_player(&sd).unwrap();
        (player, Guard::default().check_sync(&sd).unwrap())
    }

    fn at(on: &Target, rel: &str) -> String {
        join(on.folder(), &[rel])
    }

    #[test]
    fn a_file_keeps_the_name_the_player_has_for_it() {
        let (player, on) = listed(Fault::None, &["The Band/One/1.flac"]);
        on.write_text(&at(&on, "the band/one/1.FLAC"), "new")
            .unwrap();
        on.write_text(&at(&on, "the band/two/1.flac"), "new")
            .unwrap();
        let files = ["/sd/The Band/One/1.flac", "/sd/The Band/two/1.flac"];
        assert_eq!(player.files(), files);
        on.remove(&at(&on, "THE BAND/One/1.flac")).unwrap();
        assert_eq!(player.files(), files[1..]);
        assert_eq!(walked(on.folder()).len(), 1, "the list goes along");
    }

    /// The service writes accents as one character only.
    #[test]
    fn a_name_it_cannot_reach_is_said_and_not_taken_for_removed() {
        let (player, on) = listed(Fault::None, &["Cafe\u{301}/1.flac"]);
        let file = at(&on, "Caf\u{e9}/1.flac");
        for done in [on.remove(&file), on.write_text(&file, "x")] {
            let why = done.unwrap_err();
            assert!(why.to_string().contains("by cable"), "{why}");
            assert!(!is_lost(&why));
        }
        assert_eq!(player.files().len(), 1);
    }

    #[test]
    fn what_is_gone_already_counts_as_removed() {
        let (player, on) = listed(Fault::None, &["A/1.flac", "A/2.flac"]);
        player.remove("/sd/A/1.flac");
        on.remove(&at(&on, "A/1.flac")).unwrap();
        // but not while the card is away
        player.now(Fault::NoStorage);
        player.remove("/sd/A/2.flac");
        let why = on.remove(&at(&on, "A/2.flac")).unwrap_err();
        assert!(is_lost(&why), "{why}");
    }

    #[test]
    fn a_card_changed_since_it_was_listed_gets_nothing() {
        let (player, on) = listed(Fault::None, &["A/1.flac"]);
        player.put(
            &format!("/sd/{MANIFEST_NAME}"),
            b"head\nB/1.flac\t4\t0\t4\n",
        );
        let why = begin(&on, None).unwrap_err().to_string();
        assert!(why.contains("look again"), "{why}");
        assert!(!player.session_open() && player.changed_nothing());
    }

    #[test]
    fn another_player_at_its_address_gets_nothing() {
        let (player, on) = listed(Fault::None, &["A/1.flac"]);
        begin(&on, None).unwrap();
        player.becomes("other2");
        assert!(is_lost(&on.remove(&at(&on, "A/1.flac")).unwrap_err()));
        let asked = player.asked().len();
        assert!(on.write_text(&at(&on, "A/2.flac"), "x").is_err());
        assert_eq!(player.asked().len(), asked, "it is not asked again");
        assert!(matches!(finish(&on), Finished::Lost(_)));
        assert_eq!(player.files(), ["/sd/A/1.flac"]);
    }

    #[test]
    fn a_file_the_list_left_out_is_not_replaced() {
        let (player, on) = listed(Fault::None, &["A/1.flac"]);
        player.put("/sd/A/2.flac", b"other");
        let song = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(song.path(), b"song").unwrap();
        let from = song.path().to_string_lossy();
        let sent = on.copy(&from, &at(&on, "A/2.flac"), &mut |_| {});
        assert!(!is_lost(&sent.unwrap_err()));
        assert_eq!(player.file("/sd/A/2.flac"), Some(b"other".to_vec()));
        // the same file counts as sent
        player.put("/sd/A/3.flac", b"song");
        assert_eq!(
            on.copy(&from, &at(&on, "A/3.flac"), &mut |_| {}).unwrap(),
            4
        );
    }

    #[test]
    fn nothing_is_moved_between_the_storages() {
        let (player, on) = listed(Fault::None, &["A/1.flac"]);
        let internal = super::super::address(&player.serial, Storage::Internal);
        let there = join(&internal, &["A/1.flac"]);
        assert!(rename(&at(&on, "A/1.flac"), &there).is_err());
        assert!(player.changed_nothing());
    }
}
