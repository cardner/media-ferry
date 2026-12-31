//! A Walkman on Wi-Fi as a player the rest of the app can read: its folders have
//! addresses like `musicos://ab12cd/sd`, which `storage` hands over to here.
//!
//! Changes are made in `write`, and only a `storage::target::Target` leads there:
//! `Guard::check_sync` gives one for the music and playlists of a sync, and
//! `Guard::check`, which the rest of the app asks, gives none.
//!
//! `AppConfig::refresh_drives` connects ([`connect`]); from then on this keeps
//! the signed-in player by its serial, with what it said last. The questions a
//! screen may cause ([`present`], [`exists`]) are answered from that, without
//! the network.
//!
//! Chosen music defines what a sync leaves on the player, so a list with files
//! missing would make a wrong plan. [`walk`] therefore gives the whole list or an
//! error, and what the app's own record says is an error too when it cannot be
//! read ([`know_record`]).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::client::{Client, Found, Kind, Result, Room, Storage, Token, Trouble};
use super::find;
use super::listing::{self, Listed};
use super::upload::Unfinished;
use crate::storage::{display_rel, fold_rel, MANIFEST_NAME};
use crate::walkman::{DEST_INTERNAL, DEST_SD};

mod left;
mod stop;
mod write;

pub use super::change::Totals;
pub use left::forget_left;
#[cfg(test)]
pub use left::{crash, held_elsewhere};
pub use stop::{goes_on, stop, was_stopped, Syncing};

#[cfg(test)]
pub(crate) use write::WAITS;
pub use write::{
    ask_to_look, begin, finish, is_lost, look, refusal, remove, rename, send, size, songs,
    spelled_there, write_text, Finished,
};

pub const URI_PREFIX: &str = "musicos://";

/// How old an answer about its space gets before it is asked again. Each
/// question keeps the player's Wi-Fi awake.
const FRESH: Duration = Duration::from_secs(30);
/// How long "it is not there" stays true: a task looks for its player more than
/// once.
const AWAY: Duration = Duration::from_secs(5);
/// How long the list of a storage may be used again, when nothing shows that a
/// file was changed there ([`still_as_listed`]).
const LIST: Duration = Duration::from_secs(600);

/// The folders of a Walkman that is connected over Wi-Fi. Says so without
/// asking it, and is never saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub serial: String,
    /// Total bytes of each storage that is there.
    pub sd: Option<u64>,
    pub internal: Option<u64>,
}

impl Route {
    /// The address of a storage's music folder; empty when it is not there.
    pub fn folder(&self, storage: Storage) -> String {
        let there = match storage {
            Storage::Sd => self.sd,
            Storage::Internal => self.internal,
        };
        there.map_or_else(String::new, |_| address(&self.serial, storage))
    }

    /// Where music goes: by the same rule as `walkman::pick_dest`.
    pub fn dest(&self, choice: &str) -> String {
        self.folder(match choice {
            DEST_SD => Storage::Sd,
            DEST_INTERNAL => Storage::Internal,
            _ if self.sd > self.internal => Storage::Sd,
            _ => Storage::Internal,
        })
    }
}

/// The serials its drives have by cable, as far as the app saw them. With them
/// the catalog knows both ways as one player.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CableSerials {
    pub internal: String,
    pub sd: String,
}

struct Player {
    client: Arc<Client>,
    token: Token,
    /// Where it answers.
    at: String,
    model: String,
    cable: CableSerials,
    /// The storages there are, and when it said so. Empty after it did not answer.
    rooms: Vec<Room>,
    asked: Instant,
    /// What was read of each storage, by its name.
    read: BTreeMap<&'static str, Read>,
    /// Open while a sync changes it.
    session: Option<write::Session>,
}

#[derive(Default)]
struct Read {
    files: Option<Arc<Vec<Listed>>>,
    /// When it was listed, and its total and free bytes since then. `None` when
    /// the list may lack a change.
    seen: Option<(Instant, u64, u64)>,
    /// The app's record of its copies; `Some(None)` when there is none.
    record: Option<Option<String>>,
    /// The record that is being sent: it may be there by now.
    sending: Option<String>,
}

#[derive(Default)]
struct Known {
    players: BTreeMap<String, Player>,
    /// Those that could not be reached: when, and why.
    away: BTreeMap<String, (Instant, Trouble)>,
    /// The addresses of storages that have another SD card in than the one the
    /// app knows from the cable ([`compare_card`]).
    other_cards: BTreeSet<String>,
    /// What a sync that was cut off left open on a player.
    left_open: BTreeMap<String, left::LeftOpen>,
    /// The file each player waits for now.
    sending: BTreeMap<String, Unfinished>,
    /// The notes of what is open, held while a sync runs.
    notes: BTreeMap<String, File>,
    /// The players a sync runs with, and whether it is to end.
    syncing: BTreeMap<String, stop::Stop>,
    /// The players that a sync waits for, as they went away.
    waited_for: BTreeSet<String>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
    players: BTreeMap::new(),
    away: BTreeMap::new(),
    other_cards: BTreeSet::new(),
    left_open: BTreeMap::new(),
    sending: BTreeMap::new(),
    notes: BTreeMap::new(),
    syncing: BTreeMap::new(),
    waited_for: BTreeSet::new(),
});

/// Never held during a request.
fn known() -> MutexGuard<'static, Known> {
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn is_address(path: &str) -> bool {
    path.starts_with(URI_PREFIX)
}

pub fn address(serial: &str, storage: Storage) -> String {
    format!("{URI_PREFIX}{serial}/{}", storage.name())
}

/// Serial, storage, and the path in its music folder (empty for the folder).
fn parts(path: &str) -> Option<(&str, Storage, &str)> {
    let rest = path.strip_prefix(URI_PREFIX)?.trim_end_matches('/');
    let (serial, rest) = rest.split_once('/')?;
    let (name, rel) = rest.split_once('/').unwrap_or((rest, ""));
    let storage = [Storage::Sd, Storage::Internal]
        .into_iter()
        .find(|s| s.name() == name)?;
    Some((serial, storage, rel))
}

/// Finds a paired player and signs in, or checks that the one connected still
/// answers. Gives where it is, too. Can take seconds.
pub fn connect(
    serial: &str,
    last: &str,
    token: Token,
    cable: CableSerials,
) -> Result<(Route, String)> {
    if let Some((at, why)) = known().away.get(serial) {
        if at.elapsed() < AWAY {
            return Err(why.clone());
        }
    }
    let route = |rooms: &[Room]| {
        let total = |s| rooms.iter().find(|r| r.storage == s).map(|r| r.total);
        Route {
            serial: serial.to_string(),
            sd: total(Storage::Sd),
            internal: total(Storage::Internal),
        }
    };
    let held = {
        let mut known = known();
        let same = known.players.get_mut(serial).filter(|p| p.token == token);
        same.map(|p| {
            p.cable = cable.clone();
            (Arc::clone(&p.client), p.at.clone())
        })
    };
    if let Some((client, at)) = held {
        if let Ok(rooms) = still_there(serial, &at).and_then(|()| client.storages()) {
            let route = route(&rooms);
            keep_rooms(serial, rooms);
            return Ok((route, at));
        }
    }
    // it may have another address now
    known().players.remove(serial);
    let entered = find::locate_soon(serial, last).and_then(|found| {
        let (at, model) = (found.address.clone(), found.model.clone());
        let client = found.sign_in(serial, token.clone())?;
        let rooms = client.storages()?;
        Ok((at, model, client, rooms))
    });
    let mut known = known();
    match entered {
        Ok((at, model, client, rooms)) => {
            let route = route(&rooms);
            known.away.remove(serial);
            let player = Player {
                client: Arc::new(client),
                token,
                at: at.clone(),
                model,
                cable,
                rooms,
                asked: Instant::now(),
                read: BTreeMap::new(),
                session: None,
            };
            known.players.insert(serial.to_string(), player);
            drop(known);
            write::close_from_before(serial);
            Ok((route, at))
        }
        Err(why) => {
            let away = (Instant::now(), why.clone());
            known.away.insert(serial.to_string(), away);
            Err(why)
        }
    }
}

/// Two paths for which this is the same are one file on a card: it does not tell
/// capitals apart, those with accents neither (as `fold_rel` does).
pub fn same_on_card(rel: &str) -> String {
    display_rel(rel).to_lowercase()
}

/// The next [`connect`] looks for the player at once, as it was just paired.
pub fn expect(serial: &str) {
    known().away.remove(serial);
}

/// It is plugged in: what was read over Wi-Fi may no longer be true.
pub fn forget(serial: &str) {
    let mut known = known();
    known.players.remove(serial);
    known.other_cards.remove(&address(serial, Storage::Sd));
}

fn keep_rooms(serial: &str, rooms: Vec<Room>) {
    if let Some(player) = known().players.get_mut(serial) {
        player.rooms = rooms;
        player.asked = Instant::now();
    }
}

fn not_connected() -> Trouble {
    Trouble::new(Kind::Gone, "the Walkman is not connected over Wi-Fi")
}

/// Asks who answers at an address, without the token: since the last question
/// the network may have given it to another device.
fn still_there(serial: &str, at: &str) -> Result<()> {
    let other = |what: String| Err(Trouble::new(Kind::OtherPlayer, what));
    match Found::at(at) {
        Ok(found) if found.serial == serial => Ok(()),
        Ok(_) => other(format!("another Walkman answers at {at} now")),
        Err(t) if t.kind == Kind::Away => Err(t),
        // whatever a printer says there, it is not about the Walkman's files
        Err(t) => other(format!("something else answers at {at} now ({t})")),
    }
}

/// Whether a sync waits for this player to answer again.
pub fn is_waited_for(serial: &str) -> bool {
    known().waited_for.contains(serial)
}

/// The connected player, to be asked with its token now.
fn client(serial: &str) -> Result<Arc<Client>> {
    let (client, at) = {
        let known = known();
        let player = known.players.get(serial).ok_or_else(not_connected)?;
        (Arc::clone(&player.client), player.at.clone())
    };
    still_there(serial, &at)?;
    Ok(client)
}

fn with<T>(path: &str, get: impl FnOnce(&Player, Storage, &str) -> Option<T>) -> Option<T> {
    let (serial, storage, rel) = parts(path)?;
    get(known().players.get(serial)?, storage, rel)
}

/// Whether this is a music folder that was there when the player last answered.
pub fn present(path: &str) -> bool {
    with(path, |p, storage, rel| {
        Some(rel.is_empty() && p.rooms.iter().any(|r| r.storage == storage))
    })
    .unwrap_or(false)
}

/// Whether this is there, as far as it was read.
pub fn exists(path: &str) -> bool {
    present(path)
        || with(path, |p, storage, rel| {
            let read = p.read.get(storage.name())?;
            Some(match rel {
                MANIFEST_NAME => matches!(read.record, Some(Some(_))),
                _ => {
                    let files = read.files.as_ref()?;
                    files.iter().any(|f| f.rel == rel) || {
                        let rel = same_on_card(rel);
                        files.iter().any(|f| same_on_card(&f.rel) == rel)
                    }
                }
            })
        })
        .unwrap_or(false)
}

/// Total and free bytes. Asks the player when the last answer is old.
pub fn disk_usage(path: &str) -> Option<(u64, u64)> {
    let (serial, _, _) = parts(path)?;
    let old = with(path, |p, _, _| Some(p.asked.elapsed() >= FRESH))?;
    if old {
        // a player that does not answer has no storages until it does
        let rooms = client(serial).and_then(|c| c.storages());
        // but a sync waits for it, and compares what is there then
        let in_sync = with(path, |p, _, _| p.session.as_ref().map(|_| ())).is_some();
        match rooms {
            Err(_) if in_sync => {}
            rooms => keep_rooms(serial, rooms.unwrap_or_default()),
        }
    }
    with(path, |p, storage, _| {
        let room = p.rooms.iter().find(|r| r.storage == storage)?;
        Some((room.total, room.free))
    })
}

/// The next [`disk_usage`] asks the player.
pub fn invalidate_disk_usage(path: &str) {
    let Some((serial, _, _)) = parts(path) else {
        return;
    };
    if let Some(player) = known().players.get_mut(serial) {
        if let Some(old) = Instant::now().checked_sub(FRESH) {
            player.asked = old;
        }
    }
}

/// What the catalog knows this storage by: its serial by cable, if it was seen.
pub fn volume_serial(path: &str) -> String {
    let Some((serial, storage, _)) = parts(path) else {
        return String::new();
    };
    let cable = with(path, |p, storage, _| {
        Some(match storage {
            Storage::Sd => p.cable.sd.clone(),
            Storage::Internal => p.cable.internal.clone(),
        })
    });
    cable
        .filter(|s| !s.is_empty() && !has_other_card(path))
        .unwrap_or_else(|| format!("musicos-{serial}-{}", storage.name()))
}

/// The serial by cable of the SD card that is usually in, to look up what the
/// catalog has of it. `None` for anything but a card that was seen by cable.
pub fn usual_card(path: &str) -> Option<String> {
    let card = |p: &Player, storage, _: &str| match storage {
        Storage::Sd => Some(p.cable.sd.clone()),
        Storage::Internal => None,
    };
    with(path, card).filter(|s| !s.is_empty())
}

/// Works out whether the usual card is in, from the files the catalog has of
/// that one (`usual`, folded) and the list [`walk`] just made: musicOS says
/// nothing that tells cards apart. With less than half of them there it is
/// taken for another card, which the catalog then keeps apart.
pub fn compare_card(path: &str, usual: &HashSet<String>) {
    let Some((serial, storage, _)) = parts(path) else {
        return;
    };
    let listed = walked(path);
    let there: HashSet<String> = listed.iter().map(|f| fold_rel(&f.rel)).collect();
    let same = usual.intersection(&there).count() * 2 >= usual.len();
    let address = address(serial, storage);
    let mut known = known();
    match same {
        true => known.other_cards.remove(&address),
        false => known.other_cards.insert(address),
    };
}

/// Whether another SD card is in than the one the app knows from the cable, as
/// of the last list.
pub fn has_other_card(path: &str) -> bool {
    parts(path).is_some_and(|(serial, storage, _)| {
        let address = address(serial, storage);
        known().other_cards.contains(&address)
    })
}

/// `SD card of the NW-ZX300A, over Wi-Fi`.
pub fn label(path: &str) -> String {
    let Some((_, storage, _)) = parts(path) else {
        return String::new();
    };
    let what = match storage {
        Storage::Sd => "SD card",
        Storage::Internal => "Internal storage",
    };
    let model = with(path, |p, _, _| Some(p.model.clone()));
    let model = model.unwrap_or_else(|| "Walkman".into());
    format!("{what} of the {model}, over Wi-Fi")
}

/// Lists a storage now: every file on it, or why there is no such list.
pub fn walk(path: &str) -> io::Result<Arc<Vec<Listed>>> {
    let (serial, storage, _) = parts(path).ok_or_else(|| io::Error::other("bad address"))?;
    let listed = once_more(serial, &mut || list(serial, storage));
    listed.map_err(io::Error::other)
}

/// Asks something outside of a sync, and again when the player went away for a
/// moment: its Wi-Fi comes and goes just after it was switched on.
fn once_more<T>(serial: &str, ask: &mut dyn FnMut() -> Result<T>) -> Result<T> {
    let mut said = ask();
    for _ in 0..write::LOOKS {
        match &said {
            Err(t) if write::is_away(t.kind) => {}
            _ => return said,
        }
        std::thread::sleep(write::PAUSE);
        if reconnect(serial).is_ok() {
            said = ask();
        }
    }
    said
}

/// Looks for a player that was connected, there or at another address.
fn reconnect(serial: &str) -> Result<Arc<Client>> {
    let (last, token) = {
        let known = known();
        let player = known.players.get(serial).ok_or_else(not_connected)?;
        (player.at.clone(), player.token.clone())
    };
    let found = find::locate_soon(serial, &last)?;
    let at = found.address.clone();
    let client = Arc::new(found.sign_in(serial, token)?);
    if let Some(player) = known().players.get_mut(serial) {
        (player.client, player.at) = (Arc::clone(&client), at);
    }
    Ok(client)
}

fn list(serial: &str, storage: Storage) -> Result<Arc<Vec<Listed>>> {
    let client = self::client(serial)?;
    // read again too: a sync by cable may have written it since
    let record = record(&client, storage)?;
    let before = client.storages()?;
    let mut files = listing::everything(&client, storage)?;
    // The service takes a folder that is gone for an empty one. So a card that
    // went away meanwhile gives a short list, and no error. One that came back
    // by the end shows only in what is missing: files that were removed for
    // good are missing the second time too.
    if lacks_copies(&files, record.as_deref()) {
        let again = listing::everything(&client, storage)?;
        if again != files && lacks_copies(&again, record.as_deref()) {
            return Err(Trouble::new(
                Kind::Gone,
                format!(
                    "its {} gave two different lists: it seems to come and go",
                    storage.shown()
                ),
            ));
        }
        files = again;
    }
    let rooms = self::client(serial)?.storages()?;
    if !rooms.iter().any(|r| r.storage == storage) {
        return Err(Trouble::new(
            Kind::Gone,
            format!("its {} went away while it was listed", storage.shown()),
        ));
    }
    // else a file was changed while they were listed
    let room = |rooms: &[Room]| rooms.iter().find(|r| r.storage == storage).cloned();
    let seen = room(&rooms).filter(|now| room(&before).as_ref() == Some(now));
    let seen = seen.map(|r| (Instant::now(), r.total, r.free));
    keep_rooms(serial, rooms);
    let copies = record.as_deref().map_or(0, |r| r.lines().skip(1).count());
    if files.is_empty() && copies > 0 {
        return Err(Trouble::new(
            Kind::Other,
            format!("it lists no files, but the app copied {copies} there"),
        ));
    }
    let files = Arc::new(files);
    let mut known = known();
    let player = known.players.get_mut(serial).ok_or_else(not_connected)?;
    player.read.insert(
        storage.name(),
        Read {
            files: Some(Arc::clone(&files)),
            seen,
            record: Some(record),
            sending: None,
        },
    );
    Ok(files)
}

/// Whether the list the app has still fits the storage, by its free space and
/// its top folder. Listing a full card takes 20 seconds or more, this one or two.
///
/// It does not show a file deeper down that was renamed, replaced by one of about
/// its size, or removed: that goes to the trash and frees nothing. Whoever draws
/// conclusions from a file still being there asks [`are_as_listed`] too.
fn still_as_listed(serial: &str, storage: Storage) -> Result<bool> {
    let held = {
        let known = known();
        let read = known.players.get(serial);
        let read = read.and_then(|p| p.read.get(storage.name()));
        read.and_then(|r| Some((r.files.clone()?, r.seen?)))
    };
    let Some((files, (at, total, free))) = held else {
        return Ok(false);
    };
    if at.elapsed() >= LIST {
        return Ok(false);
    }
    let client = client(serial)?;
    let rooms = client.storages()?;
    let room = rooms.iter().find(|r| r.storage == storage);
    let same = room.is_some_and(|r| (r.total, r.free) == (total, free));
    keep_rooms(serial, rooms);
    if !same {
        return Ok(false);
    }
    let top = listing::top(&client, storage)?;
    let mut folders = files.iter().filter_map(|f| f.rel.split_once('/'));
    if !folders.all(|(folder, _)| top.folders.contains(folder)) {
        return Ok(false);
    }
    // playlists are there: one can be new, or have another name
    let deeper = files.iter().filter(|f| f.rel.contains('/')).cloned();
    let files = deeper.chain(top.files).collect();
    if let Some(player) = known().players.get_mut(serial) {
        player.read.entry(storage.name()).or_default().files = Some(Arc::new(files));
    }
    Ok(true)
}

/// Whether these files, which the list has, are on the player with that size.
pub fn are_as_listed(folder: &str, rels: &[String]) -> io::Result<bool> {
    let (serial, storage, _) = parts(folder).ok_or_else(|| io::Error::other("bad address"))?;
    let wanted: HashSet<String> = rels.iter().map(|r| same_on_card(r)).collect();
    let files = walked(folder);
    // a sync keeps its list right
    if with(folder, |p, _, _| p.session.as_ref().map(|_| ())).is_some() {
        return Ok(true);
    }
    let files: Vec<&Listed> = files
        .iter()
        .filter(|f| wanted.contains(&same_on_card(&f.rel)))
        .collect();
    let asked = once_more(serial, &mut || {
        let client = client(serial)?;
        for file in &files {
            if client.size(storage, &file.rel)? != Some(file.size) {
                return Ok(false);
            }
        }
        Ok(true)
    });
    asked.map_err(io::Error::other)
}

/// The list fits the storage as it is now, after changes that the app made.
fn seen_changed(serial: &str, storage: Storage) {
    let rooms = client(serial).and_then(|c| c.storages());
    let room = rooms.iter().flatten().find(|r| r.storage == storage);
    let room = room.map(|r| (r.total, r.free));
    if let Some(player) = known().players.get_mut(serial) {
        if let Some(read) = player.read.get_mut(storage.name()) {
            read.seen = read
                .seen
                .zip(room)
                .map(|((at, ..), (total, free))| (at, total, free));
        }
    }
}

/// Makes sure that a storage is listed as it is now, for those who look at
/// [`walked`]. True when it was listed anew. In a sync the list is kept right by
/// what the sync does; at other times the Walkman, or another computer, may have
/// changed its files since.
pub fn listed(path: &str) -> io::Result<bool> {
    let known = with(path, |p, storage, _| {
        p.session.as_ref()?;
        p.read.get(storage.name())?.files.as_ref().map(|_| ())
    });
    match known {
        Some(()) => Ok(false),
        None => {
            let same = parts(path).is_some_and(|(serial, storage, _)| {
                // a list made anew says what is wrong
                still_as_listed(serial, storage).unwrap_or(false)
            });
            match same {
                true => Ok(false),
                false => walk(path).map(|_| true),
            }
        }
    }
}

/// Whether more than one in 50 of the files the app copied there is not listed.
fn lacks_copies(files: &[Listed], record: Option<&str>) -> bool {
    let lines = record.unwrap_or_default().lines().skip(1);
    let copied: Vec<String> = lines
        .filter_map(|line| line.split('\t').next())
        .map(fold_rel)
        .collect();
    let there: HashSet<String> = files.iter().map(|f| fold_rel(&f.rel)).collect();
    let missing = copied.iter().filter(|rel| !there.contains(*rel)).count();
    missing * 50 > copied.len()
}

/// The list that [`walk`] made last; empty before it.
pub fn walked(path: &str) -> Arc<Vec<Listed>> {
    with(path, |p, storage, _| {
        p.read.get(storage.name())?.files.clone()
    })
    .unwrap_or_default()
}

/// The app's record of what it copied there; `None` when it has none.
fn record(client: &Client, storage: Storage) -> Result<Option<String>> {
    match client.read_text(storage, MANIFEST_NAME) {
        Ok(text) => Ok(Some(text)),
        Err(t) if t.kind == Kind::NotFound => Ok(None),
        Err(t) => Err(Trouble::new(
            t.kind,
            format!("the app's record on it cannot be read: {t}"),
        )),
    }
}

/// Makes sure that the record is known, or known to be missing. Without it, all
/// that was synced would seem to be the user's own.
pub fn know_record(path: &str) -> io::Result<()> {
    let (serial, storage, _) = parts(path).ok_or_else(|| io::Error::other("bad address"))?;
    let read = |p: &Player| Some(p.read.get(storage.name())?.record.is_some());
    if with(path, |p, _, _| read(p)).unwrap_or(false) {
        return Ok(());
    }
    let mut ask = || client(serial).and_then(|c| record(&c, storage));
    let in_sync = with(path, |p, _, _| p.session.as_ref().map(|_| ())).is_some();
    let record = match in_sync {
        true => ask(),
        false => once_more(serial, &mut ask),
    }
    .map_err(io::Error::other)?;
    if let Some(player) = known().players.get_mut(serial) {
        player.read.entry(storage.name()).or_default().record = Some(record);
    }
    Ok(())
}

pub fn read_text(path: &str) -> io::Result<String> {
    let (serial, storage, rel) = parts(path).ok_or_else(|| io::Error::other("bad address"))?;
    if rel == MANIFEST_NAME {
        know_record(path)?;
        let record = with(path, |p, _, _| p.read.get(storage.name())?.record.clone());
        return record.flatten().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no sync has written there yet")
        });
    }
    let there = write::name_there(path, rel);
    let rel = there.as_deref().unwrap_or(rel);
    let in_sync = with(path, |p, _, _| p.session.as_ref().map(|_| ())).is_some();
    let text = match in_sync {
        true => write::patiently(serial, storage, &mut |c| c.read_text(storage, rel)),
        false => once_more(serial, &mut || {
            client(serial).and_then(|c| c.read_text(storage, rel))
        }),
    };
    text.map_err(|t| match t.kind {
        Kind::NotFound => io::Error::new(io::ErrorKind::NotFound, t),
        _ => io::Error::other(t),
    })
}

/// Bytes in the trash of this storage: removed files stay there, and take space,
/// until the user empties it. Replaced ones do not go there.
pub fn in_trash(path: &str) -> Option<u64> {
    let (serial, storage, _) = parts(path)?;
    client(serial).ok()?.in_trash(storage).ok()
}

#[cfg(test)]
mod tests {
    use super::super::stand_in::{Fault, StandIn};
    use super::*;
    use crate::storage as places;
    use crate::storage::target::Guard;

    fn enter(player: &StandIn) -> Route {
        let cable = CableSerials::default();
        connect(&player.serial, &player.address, StandIn::token(), cable)
            .unwrap()
            .0
    }

    #[test]
    fn an_address_names_a_player_and_a_storage() {
        let sd = address("ab12cd", Storage::Sd);
        assert_eq!(parts(&sd), Some(("ab12cd", Storage::Sd, "")));
        let song = places::join(&sd, &["A", "1.flac"]);
        assert_eq!(parts(&song), Some(("ab12cd", Storage::Sd, "A/1.flac")));
        for odd in ["musicos://ab12cd", "musicos://ab12cd/etc", "/sd", ""] {
            assert_eq!(parts(odd), None, "{odd}");
        }
    }

    #[test]
    fn music_goes_where_it_would_by_cable() {
        let route = |sd, internal| Route {
            serial: "x".into(),
            sd,
            internal,
        };
        let (sd, internal) = ("musicos://x/sd", "musicos://x/internal");
        assert_eq!(route(Some(2), Some(1)).dest("auto"), sd);
        assert_eq!(route(Some(1), Some(2)).dest("auto"), internal);
        assert_eq!(route(None, Some(2)).dest("auto"), internal);
        assert_eq!(route(None, Some(2)).dest(DEST_SD), "", "no card is in");
        assert_eq!(route(Some(2), Some(1)).dest(DEST_INTERNAL), internal);
    }

    #[test]
    fn a_player_is_read_through_storage() {
        let player = StandIn::own(Fault::None);
        player.put("/sd/A/B/1 & 2%.flac", b"song");
        player.put("/sd/A/B/cover.jpg", b"picture");
        player.put("/sd/A/B/notes%#.txt", "ü".as_bytes());
        let route = enter(&player);
        let sd = route.folder(Storage::Sd);
        assert!(places::isdir(&sd) && !places::isdir(&places::join(&sd, &["A"])));
        assert_eq!(places::disk_usage(&sd), Some((1 << 32, (1 << 30) - 13)));
        let songs = places::walk_player(&sd).unwrap();
        let rel: Vec<&str> = vec!["A", "B", "1 & 2%.flac"];
        let rel = rel.join(std::path::MAIN_SEPARATOR_STR);
        assert_eq!(songs, [(rel, 4, StandIn::MTIME as f64)]);
        assert_eq!(places::walk_dest_unwanted(&sd).len(), 2);
        let text = places::join(&sd, &["A/B/notes%#.txt"]);
        assert_eq!(places::read_text(&text).unwrap(), "ü");
        assert!(player.changed_nothing());
    }

    #[test]
    fn only_a_sync_may_write_there() {
        let player = StandIn::own(Fault::None);
        player.put("/sd/A/1.flac", b"song");
        let sd = enter(&player).folder(Storage::Sd);
        let guard = Guard::default();
        let why = guard.check(&sd).expect_err("refused");
        assert!(why.contains("cable"), "{why}");
        // it may be read and shown
        assert!(guard.refusal(&sd).is_none());
        assert_eq!(guard.check_sync(&sd).unwrap().folder(), sd);
        let nobody = address("nobody", Storage::Sd);
        assert!(guard.check_sync(&nobody).is_err());
        assert!(player.changed_nothing());
    }

    #[test]
    fn a_list_that_is_not_whole_is_no_list() {
        for fault in [
            Fault::ListCut,
            Fault::ListRefused,
            Fault::ListTwice,
            Fault::CardOut,
            Fault::FileCut,
        ] {
            let player = StandIn::own(fault);
            player.put("/sd/A/1.flac", b"song");
            player.put("/sd/.sony-sync-manifest.tsv", b"head\nA/1.flac\t4\t0\t4\n");
            let sd = enter(&player).folder(Storage::Sd);
            assert!(places::walk_player(&sd).is_err(), "{fault:?}");
        }
    }

    /// Four songs, all in the app's record.
    fn recorded(fault: Fault) -> (StandIn, String) {
        let player = StandIn::own(fault);
        let mut record = String::from("head\n");
        for n in 1..=4 {
            player.put(&format!("/sd/A/{n}.flac"), b"song");
            record += &format!("A/{n}.flac\t4\t0\t4\n");
        }
        player.put("/sd/.sony-sync-manifest.tsv", record.as_bytes());
        let sd = enter(&player).folder(Storage::Sd);
        (player, sd)
    }

    #[test]
    fn a_card_that_went_away_and_came_back_is_listed_again() {
        let (_player, sd) = recorded(Fault::CardBack);
        assert_eq!(places::walk_player(&sd).unwrap().len(), 4);
        let (_player, sd) = recorded(Fault::CardLoose);
        let why = places::walk_player(&sd).unwrap_err().to_string();
        assert!(why.contains("two different lists"), "{why}");
        // songs the user removed are missing each time, which is no fault
        let (player, sd) = recorded(Fault::None);
        player.remove("/sd/A/1.flac");
        assert_eq!(places::walk_player(&sd).unwrap().len(), 3);
    }

    #[test]
    fn another_device_at_the_old_address_gets_no_token() {
        let player = StandIn::own(Fault::None);
        let sd = enter(&player).folder(Storage::Sd);
        let before = player.asked().len();
        player.becomes("other1");
        places::invalidate_disk_usage(&sd);
        assert_eq!(places::disk_usage(&sd), None);
        assert!(places::walk_player(&sd).is_err());
        assert!(places::in_trash(&sd).is_none());
        let cable = CableSerials::default();
        assert!(connect(&player.serial, &player.address, StandIn::token(), cable).is_err());
        let asked = player.asked().split_off(before);
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|a| a == "GET /api/v1/status"), "{asked:?}");
    }

    #[test]
    fn another_card_is_not_taken_for_the_usual_one() {
        let player = StandIn::own(Fault::None);
        player.put("/sd/A/1.flac", b"song");
        player.put("/sd/A/2.flac", b"song");
        let cable = CableSerials {
            sd: "882c".into(),
            ..CableSerials::default()
        };
        let (route, _) = connect(&player.serial, &player.address, StandIn::token(), cable).unwrap();
        let sd = route.folder(Storage::Sd);
        places::walk_player(&sd).unwrap();
        let usual = |rels: &[&str]| rels.iter().map(|r| r.to_string()).collect::<HashSet<_>>();
        compare_card(&sd, &usual(&["b/1.flac", "b/2.flac", "a/1.flac"]));
        assert!(has_other_card(&sd));
        assert_eq!(places::serial(&sd), format!("musicos-{}-sd", player.serial));
        for same in [&["a/1.flac", "a/3.flac"][..], &[]] {
            compare_card(&sd, &usual(same));
            assert_eq!(places::serial(&sd), "882c", "{same:?}");
        }
    }

    #[test]
    fn an_empty_list_is_believed_only_without_a_record() {
        let player = StandIn::own(Fault::None);
        let sd = enter(&player).folder(Storage::Sd);
        assert!(places::walk_player(&sd).unwrap().is_empty());
        player.put("/sd/.sony-sync-manifest.tsv", b"head\nA/1.flac\t4\t0\t4\n");
        let why = places::walk_player(&sd).unwrap_err().to_string();
        assert!(why.contains("lists no files"), "{why}");
    }

    #[test]
    fn the_catalog_knows_it_by_its_cable_serial() {
        let player = StandIn::own(Fault::None);
        let sd = enter(&player).folder(Storage::Sd);
        assert_eq!(places::serial(&sd), format!("musicos-{}-sd", player.serial));
        let cable = CableSerials {
            sd: "882c".into(),
            ..CableSerials::default()
        };
        connect(&player.serial, "", StandIn::token(), cable).unwrap();
        assert_eq!(places::serial(&sd), "882c");
    }

    #[test]
    fn a_player_that_refuses_the_token_is_not_there() {
        let player = StandIn::own(Fault::None);
        let old = Token::new("wmk_old");
        let why = connect(
            &player.serial,
            &player.address,
            old,
            CableSerials::default(),
        );
        assert_eq!(why.unwrap_err().kind, Kind::SignedOut);
        assert!(!places::isdir(&address(&player.serial, Storage::Sd)));
    }
}
