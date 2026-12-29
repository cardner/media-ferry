//! A Walkman on Wi-Fi as a player the rest of the app can read: its folders have
//! addresses like `musicos://ab12cd/sd`, which `storage` hands over to here.
//!
//! **Only reading.** Nothing in here changes the player, and
//! `storage::target::Guard::check` lets nobody write to such an address.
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

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::client::{Client, Kind, Result, Room, Storage, Token, Trouble};
use super::find;
use super::listing::{self, Listed};
use crate::storage::MANIFEST_NAME;
use crate::walkman::{DEST_INTERNAL, DEST_SD};

pub const URI_PREFIX: &str = "musicos://";

/// How old an answer about its space gets before it is asked again. Each
/// question keeps the player's Wi-Fi awake.
const FRESH: Duration = Duration::from_secs(30);
/// How long "it is not there" stays true: a task looks for its player more than
/// once.
const AWAY: Duration = Duration::from_secs(5);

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
}

#[derive(Default)]
struct Read {
    files: Option<Arc<Vec<Listed>>>,
    /// The app's record of its copies; `Some(None)` when there is none.
    record: Option<Option<String>>,
}

#[derive(Default)]
struct Known {
    players: BTreeMap<String, Player>,
    /// Those that could not be reached: when, and why.
    away: BTreeMap<String, (Instant, Trouble)>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
    players: BTreeMap::new(),
    away: BTreeMap::new(),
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
        if let Ok(rooms) = client.storages() {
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
            };
            known.players.insert(serial.to_string(), player);
            Ok((route, at))
        }
        Err(why) => {
            let away = (Instant::now(), why.clone());
            known.away.insert(serial.to_string(), away);
            Err(why)
        }
    }
}

/// The next [`connect`] looks for the player at once, as it was just paired.
pub fn expect(serial: &str) {
    known().away.remove(serial);
}

/// It is plugged in: what was read over Wi-Fi may no longer be true.
pub fn forget(serial: &str) {
    known().players.remove(serial);
}

fn keep_rooms(serial: &str, rooms: Vec<Room>) {
    if let Some(player) = known().players.get_mut(serial) {
        player.rooms = rooms;
        player.asked = Instant::now();
    }
}

fn not_connected() -> Trouble {
    Trouble::new(Kind::Away, "the Walkman is not connected over Wi-Fi")
}

fn client(serial: &str) -> Result<Arc<Client>> {
    let known = known();
    let player = known.players.get(serial).ok_or_else(not_connected)?;
    Ok(Arc::clone(&player.client))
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
                _ => read.files.as_ref()?.iter().any(|f| f.rel == rel),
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
        keep_rooms(serial, rooms.unwrap_or_default());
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
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("musicos-{serial}-{}", storage.name()))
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
    let listed = list(serial, storage);
    listed.map_err(io::Error::other)
}

fn list(serial: &str, storage: Storage) -> Result<Arc<Vec<Listed>>> {
    let client = client(serial)?;
    // read again too: a sync by cable may have written it since
    let record = record(&client, storage)?;
    let files = listing::everything(&client, storage)?;
    // The service takes a folder that is gone for an empty one. So a card that
    // was taken out meanwhile gives a short list, and no error.
    let rooms = client.storages()?;
    if !rooms.iter().any(|r| r.storage == storage) {
        return Err(Trouble::new(
            Kind::Away,
            format!("its {} went away while it was listed", storage.shown()),
        ));
    }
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
            record: Some(record),
        },
    );
    Ok(files)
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
    let record = client(serial)
        .and_then(|c| record(&c, storage))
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
    let text = client(serial).and_then(|c| c.read_text(storage, rel));
    text.map_err(|t| match t.kind {
        Kind::NotFound => io::Error::new(io::ErrorKind::NotFound, t),
        _ => io::Error::other(t),
    })
}

/// Bytes in the trash of this storage: replaced and removed files stay there,
/// and take space, until the user empties it.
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
        player.put("/sd/A/B/notes?#.txt", "ü".as_bytes());
        let route = enter(&player);
        let sd = route.folder(Storage::Sd);
        assert!(places::isdir(&sd) && !places::isdir(&places::join(&sd, &["A"])));
        assert_eq!(places::disk_usage(&sd), Some((1 << 32, 1 << 30)));
        let songs = places::walk_player(&sd).unwrap();
        let rel: Vec<&str> = vec!["A", "B", "1 & 2%.flac"];
        let rel = rel.join(std::path::MAIN_SEPARATOR_STR);
        assert_eq!(songs, [(rel, 4, StandIn::MTIME as f64)]);
        assert_eq!(places::walk_dest_unwanted(&sd).len(), 2);
        let text = places::join(&sd, &["A/B/notes?#.txt"]);
        assert_eq!(places::read_text(&text).unwrap(), "ü");
        assert!(player.changed_nothing());
    }

    #[test]
    fn nothing_can_be_written_there() {
        let player = StandIn::own(Fault::None);
        player.put("/sd/A/1.flac", b"song");
        let sd = enter(&player).folder(Storage::Sd);
        let guard = Guard::default();
        let why = guard.check(&sd).expect_err("refused");
        assert!(why.contains("cable"), "{why}");
        // it may be read and shown
        assert!(guard.refusal(&sd).is_none());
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
