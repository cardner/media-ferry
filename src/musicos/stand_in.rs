//! A stand-in for the player's web service, for the tests. It answers as the
//! source of `musicos-webd` says (December 2026), with switches for what can go
//! wrong. `spikes/musicos-probe` did the same steps on a real NW-ZX300A.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::client::{Client, Found, Token};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    None,
    OtherApi,
    NotMusicOs,
    Redirect,
    /// No SD card is in the player.
    NoCard,
    /// Its files are in use by USB: it answers, and has no storage.
    NoStorage,
    /// The user refuses the app.
    Denied,
    /// The user does not answer.
    Undecided,
    /// The user allows less than was asked.
    FewerScopes,
    /// Signing out works, but its answer does not arrive whole.
    LostLogout,
    /// Signing out is answered well, and does nothing.
    NoLogout,
    /// The connection ends in the middle of the list.
    ListCut,
    ListTwice,
    /// The list has a file of the other storage.
    ListElsewhere,
    ListNoSize,
    /// The answer has no list.
    ListGone,
    /// A folder could not be read.
    ListRefused,
    /// The card is taken out while it is listed.
    CardOut,
    /// The card is away during the first list only, which half is missing from.
    CardBack,
    /// Another file is missing from each list.
    CardLoose,
    /// The connection ends in the middle of a file that is read.
    FileCut,
    /// The second piece of an upload is refused.
    Piece,
    /// The file gets into place, but no good answer comes.
    Complete,
    /// The file gets into place, and its checksum is said to be another.
    OtherSum,
    /// A piece arrives damaged.
    Damaged,
    /// The file gets into place, and the answer that says so is lost.
    LostComplete,
    /// Another sync session is open.
    Busy,
    /// Each session ends after two changes.
    ShortSessions,
    /// Every session has ended by the time it is used.
    NoSessions,
    /// It stops answering after four changes.
    Leaves,
    /// The SD card is taken out after two changes.
    CardLeaves,
    ReadOnly,
    /// It stops answering in the middle of the third file.
    LeavesMidway,
    /// It stops answering in the middle of a large file.
    LeavesInLarge,
    /// The same, for a few requests.
    Blinks,
    /// It stops answering for a few requests when it is to list its files.
    BlinksInList,
    /// It answers no more from then on.
    LeavesInList,
    /// The same, as it restarts: it forgets what was open, and its card takes a
    /// moment longer.
    Restarts,
    /// The same, and has another address then. Another player has the old one.
    Moves,
    /// It gets another address at the first removal, and a printer the old one.
    GivesWay,
    /// It forgets a large file halfway, and the session, but answers.
    Forgets,
    /// It stops answering when the session is to end.
    LeavesAtEnd,
    /// The answers to the first session and to the first question whose it is
    /// get lost.
    LosesBegin,
    /// It stops answering when the app's record is announced after a new song.
    LeavesInRecord,
    /// The answer to the announcement of the app's record gets lost.
    LosesRecord,
    /// The same, and has another card in then.
    OtherCard,
    /// USB takes its storage in the middle of a large file.
    UsbOn,
    /// The answer to the first change of each sort gets lost.
    LosesAnswers,
    /// The answer to the announcement of the first file gets lost.
    LosesUpload,
    /// Less is free than it wants to keep.
    FullCard,
    /// It never looks for new songs.
    NoLook,
    /// It refuses to twice, and then looks.
    LateLook,
    /// It was looking already when the session ended.
    OldLook,
    /// The same, and that look takes longer than the app waits for its own.
    LongLook,
    /// The same, and it goes on for good.
    EndlessLook,
    /// Its library shows half of the songs.
    HalfShown,
}

struct Upload {
    id: String,
    path: String,
    /// The app was paired anew since: it is not its own any more.
    foreign: bool,
    session: Option<String>,
    sum: String,
    data: Vec<u8>,
}

struct World {
    serial: String,
    fault: Fault,
    files: BTreeMap<String, Vec<u8>>,
    upload: Option<Upload>,
    /// Uploads that nobody knows of.
    orphans: Vec<String>,
    /// Open uploads besides the one it last heard of.
    parked: Vec<Upload>,
    uploads: u32,
    /// Bytes of files that arrived.
    received: usize,
    /// So many requests get no answer.
    away: u32,
    /// So many times it says that it has no storage.
    mounting: u32,
    /// Its card, by its size.
    card: u64,
    /// At which of its two addresses it answers.
    home: usize,
    /// What has its old address then is no Walkman.
    printer: bool,
    /// The sorts of changes whose answer got lost.
    unanswered: Vec<String>,
    looks: u32,
    wished: Value,
    signed_out: bool,
    saw_token: bool,
    asked: Vec<String>,
    /// The open sync session, and the changes made in it.
    session: Option<(String, u32)>,
    sessions: u32,
    /// What was said when each session was opened.
    begun: Vec<Value>,
    /// The sizes of the files that were uploaded in a session.
    counted: Vec<u64>,
    /// Uploads, moves and removals that were done.
    changes: u32,
    trashed: Vec<(String, u64)>,
    /// How often it still says that it looks for songs.
    looking: u32,
    /// When a look ends that began before the session did.
    old_look: Option<Instant>,
    asked_to_look: u32,
    /// The songs its library shows.
    shown: usize,
}

impl World {
    /// Whether a session it is asked to use is open.
    fn has_session(&self, id: &str) -> bool {
        self.session.as_ref().is_some_and(|(open, _)| open == id)
    }

    fn has_card(&self) -> bool {
        self.fault != Fault::CardLeaves || self.changes < 2
    }

    /// Whether an upload is open for this path: nothing else changes it then.
    fn is_locked(&self, path: &str) -> bool {
        let lower = path.to_lowercase();
        let open = self.upload.iter().chain(&self.parked).map(|u| &u.path);
        open.chain(&self.orphans).any(|p| p.to_lowercase() == lower)
    }

    /// Goes away as the fault says, once.
    fn goes_away(&mut self, asked: &str) {
        match self.fault {
            Fault::GivesWay if asked.starts_with(REMOVE) => {
                (self.home, self.away, self.printer) = (1, 1, true);
                self.fault = Fault::None;
                return;
            }
            Fault::BlinksInList if asked == "POST /api/v1/sync/plan" => {
                (self.fault, self.away) = (Fault::None, 3);
                return;
            }
            Fault::LeavesInList if asked == "POST /api/v1/sync/plan" => {
                (self.fault, self.changes) = (Fault::Leaves, 100);
                return;
            }
            Fault::LeavesAtEnd if asked.ends_with("/commit") => {
                (self.fault, self.changes) = (Fault::Leaves, 100);
                return;
            }
            _ => {}
        }
        let large = self.upload.as_ref().is_some_and(|u| u.data.len() > 500_000);
        if !large {
            return;
        }
        self.away = 4;
        match self.fault {
            Fault::Blinks => {}
            Fault::Restarts => {
                (self.session, self.upload, self.mounting) = (None, None, 2);
                self.parked.clear();
            }
            Fault::Forgets => (self.session, self.upload, self.away) = (None, None, 0),
            Fault::Moves => self.home = 1,
            Fault::OtherCard => self.card += 1,
            Fault::UsbOn => {
                (self.session, self.upload, self.away) = (None, None, 0);
                self.fault = Fault::NoStorage;
                return;
            }
            _ => {
                self.away = 0;
                return;
            }
        }
        self.fault = Fault::None;
    }

    /// Whether the answer to this gets lost.
    fn loses(&mut self, asked: &str) -> bool {
        let sort = match asked.split('/').collect::<Vec<_>>()[..] {
            [_, _, _, "uploads"] => "announce",
            [_, _, _, "uploads", _, "complete"] => "complete",
            [_, _, _, "sync", "begin"] => "begin",
            [_, _, _, "sync", "status"] => "status",
            [_, _, _, "sync", _, "commit"] => "commit",
            [_, _, _, "files", "move"] => "move",
            ["PATCH ", ..] => "piece",
            ["DELETE ", _, _, "files", ..] => "remove",
            _ => return false,
        };
        let fits = match self.fault {
            Fault::LosesAnswers => sort != "announce",
            Fault::LosesBegin => matches!(sort, "begin" | "status"),
            Fault::LosesRecord => {
                let record = |u: &Upload| u.path.contains("sync-manifest");
                sort == "announce" && self.upload.as_ref().is_some_and(record)
            }
            Fault::LosesUpload => {
                let song = |u: &Upload| u.path.contains("/Large/");
                sort == "announce" && self.upload.as_ref().is_some_and(song)
            }
            _ => false,
        };
        let first = !self.unanswered.iter().any(|s| s == sort);
        if fits && first {
            self.unanswered.push(sort.into());
            if sort == "announce" {
                self.orphans.extend(self.upload.take().map(|u| u.path));
            }
        }
        fits && first
    }

    fn is_gone(&self) -> bool {
        let large = self.upload.as_ref().is_some_and(|u| u.data.len() > 500_000);
        let midway = self.upload.as_ref().is_some_and(|u| !u.data.is_empty());
        match self.fault {
            Fault::Leaves => self.changes >= 4,
            Fault::LeavesInLarge => large,
            Fault::LeavesInRecord => {
                let record = |u: &Upload| u.path.contains("sync-manifest");
                self.files.contains_key("/sd/New/Album/1.flac")
                    && self.upload.as_ref().is_some_and(record)
            }
            Fault::LeavesMidway => self.changes >= 2 && midway,
            _ => false,
        }
    }

    fn change(&mut self, session: Option<&str>) {
        self.changes += 1;
        if let Some((_, done)) = self.session.as_mut().filter(|_| session.is_some()) {
            *done += 1;
            if *done == 2 && self.fault == Fault::ShortSessions {
                self.session = None;
            }
        }
    }

    fn look(&mut self) {
        self.looking = 2;
        let song = |path: &&String| path.ends_with(".flac") && !path.contains("/.");
        let songs = self.files.keys().filter(song).count();
        self.shown = match self.fault {
            Fault::HalfShown => songs / 2,
            _ => songs,
        };
    }

    /// Names a card cannot hold, and any change to a full one.
    fn refuses(&self, path: &str) -> Option<(u16, Vec<u8>)> {
        let odd = |part: &str| {
            part.ends_with(['.', ' ']) || part.contains(['"', '*', ':', '<', '>', '?', '|'])
        };
        if path.split('/').any(odd) {
            return Some(error(400, "invalid_path"));
        }
        (self.fault == Fault::FullCard).then(|| error(507, "disk_full"))
    }

    /// A file whose name differs from this one only in capitals.
    fn in_the_way(&self, path: &str) -> bool {
        let lower = path.to_lowercase();
        self.files
            .keys()
            .any(|f| f != path && f.to_lowercase() == lower)
    }
}

pub struct StandIn {
    pub serial: String,
    pub address: String,
    /// Where it answers once it moved.
    pub next: String,
    world: Arc<Mutex<World>>,
}

const TOKEN: &str = "wmk_a_b";

impl StandIn {
    pub const SERIAL: &'static str = "ab12cd";
    pub const MTIME: u64 = 1_766_000_000;

    pub fn new(fault: Fault) -> Self {
        Self::with(fault, Self::SERIAL.into())
    }

    /// With a serial no other has: connected players are kept by it, for all
    /// tests of a run.
    pub fn own(fault: Fault) -> Self {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        Self::with(fault, format!("own{number}"))
    }

    fn with(fault: Fault, serial: String) -> Self {
        let world = Arc::new(Mutex::new(World {
            serial: serial.clone(),
            fault,
            files: BTreeMap::new(),
            upload: None,
            orphans: vec![],
            parked: vec![],
            uploads: 0,
            received: 0,
            away: 0,
            mounting: 0,
            card: 1 << 32,
            home: 0,
            printer: false,
            unanswered: vec![],
            looks: 0,
            wished: Value::Null,
            signed_out: false,
            saw_token: false,
            asked: vec![],
            session: None,
            sessions: 0,
            begun: vec![],
            counted: vec![],
            changes: 0,
            trashed: vec![],
            looking: 0,
            old_look: None,
            asked_to_look: 0,
            shown: 0,
        }));
        let listen = |home| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let shared = world.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    serve(stream, &shared, home);
                }
            });
            address
        };
        let (address, next) = (listen(0), listen(1));
        if matches!(fault, Fault::Moves | Fault::GivesWay) {
            let mut moved = super::find::tests::MOVED.lock().unwrap();
            moved.insert(serial.clone(), next.clone());
        }
        Self {
            serial,
            address,
            next,
            world,
        }
    }

    pub fn token() -> Token {
        Token::new(TOKEN)
    }

    /// Signed in, without pairing first.
    pub fn client(&self) -> Client {
        Found::at(&self.address)
            .unwrap()
            .sign_in(&self.serial, Self::token())
            .unwrap()
    }

    pub fn put(&self, path: &str, data: &[u8]) {
        let files = &mut self.world.lock().unwrap().files;
        files.insert(path.into(), data.to_vec());
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.world.lock().unwrap().files.get(path).cloned()
    }

    pub fn remove(&self, path: &str) {
        self.world.lock().unwrap().files.remove(path);
    }

    /// Removes a file as the Walkman's web page does: its space is not free then.
    pub fn trash(&self, path: &str) {
        let mut world = self.world.lock().unwrap();
        let data = world.files.remove(path).expect(path);
        world.trashed.push((path.into(), data.len() as u64));
    }

    /// Another player has its address from now on.
    pub fn becomes(&self, serial: &str) {
        self.world.lock().unwrap().serial = serial.into();
    }

    /// What goes wrong from now on. What went wrong before is over, but what was
    /// left open stays so.
    pub fn now(&self, fault: Fault) {
        let mut world = self.world.lock().unwrap();
        (world.fault, world.changes) = (fault, 0);
    }

    /// The app was paired anew: what it left open is not its own any more.
    pub fn pair_anew(&self) {
        let mut world = self.world.lock().unwrap();
        let mut open = world.upload.take();
        open.iter_mut().for_each(|u| u.foreign = true);
        world.upload = open;
    }

    /// Somebody else sends a file, and does not go on.
    pub fn hold(&self, path: &str) {
        self.world.lock().unwrap().orphans.push(path.into());
    }

    pub fn session_open(&self) -> bool {
        self.world.lock().unwrap().session.is_some()
    }

    /// The paths of the files, without the trash.
    pub fn files(&self) -> Vec<String> {
        self.world.lock().unwrap().files.keys().cloned().collect()
    }

    pub fn trashed(&self) -> Vec<String> {
        let world = self.world.lock().unwrap();
        world.trashed.iter().map(|(path, _)| path.clone()).collect()
    }

    /// Bytes of files that arrived, also those that were sent again.
    pub fn received(&self) -> usize {
        self.world.lock().unwrap().received
    }

    pub fn upload_open(&self) -> bool {
        let world = self.world.lock().unwrap();
        world.upload.is_some() || !world.parked.is_empty()
    }

    pub fn wished(&self) -> Value {
        self.world.lock().unwrap().wished.clone()
    }

    /// What was said when each session was opened.
    pub fn begun(&self) -> Vec<Value> {
        self.world.lock().unwrap().begun.clone()
    }

    /// How many files the player counted in its sessions, and their bytes.
    pub fn counted(&self) -> (u64, u64) {
        let world = self.world.lock().unwrap();
        (world.counted.len() as u64, world.counted.iter().sum())
    }

    pub fn saw_token(&self) -> bool {
        self.world.lock().unwrap().saw_token
    }

    pub fn asked(&self) -> Vec<String> {
        self.world.lock().unwrap().asked.clone()
    }

    /// Whether every request so far only read.
    pub fn changed_nothing(&self) -> bool {
        self.asked()
            .iter()
            .all(|a| a.starts_with("GET ") || a == "POST /api/v1/sync/plan")
    }
}

fn error(status: u16, code: &str) -> (u16, Vec<u8>) {
    let said = json!({ "error": { "code": code, "message": "no" } });
    (status, said.to_string().into_bytes())
}

fn no_session() -> (u16, Vec<u8>) {
    let said = json!({ "error": { "code": "not_found", "message": "sync session not found" } });
    (404, said.to_string().into_bytes())
}

fn ok(status: u16, said: Value) -> (u16, Vec<u8>) {
    (status, said.to_string().into_bytes())
}

fn reply(
    w: &mut World,
    asked: &str,
    head: &HashMap<String, String>,
    sent: &[u8],
) -> (u16, Vec<u8>) {
    let head = |name: &str| head.get(name).map(String::as_str).unwrap_or("");
    let sent_json = || serde_json::from_slice::<Value>(sent).unwrap();
    match asked {
        "GET /api/v1/status" if w.fault == Fault::Redirect => return (302, vec![]),
        "GET /api/v1/status" => {
            let api = if w.fault == Fault::OtherApi { 2 } else { 1 };
            let name = match w.fault {
                Fault::NotMusicOs => "printer",
                _ => "musicOS",
            };
            return ok(
                200,
                json!({ "api": api, "name": name, "model": "NW-ZX300A",
                    "serial": w.serial, "mode": "lan" }),
            );
        }
        "POST /api/v1/auth/agent/request" => {
            w.wished = sent_json()["scopes"].clone();
            return ok(
                201,
                json!({ "request_id": "r1", "user_code": "12345678",
                    "poll_secret": "s1", "expires_in": 300 }),
            );
        }
        "GET /api/v1/auth/agent/request/r1" => {
            assert_eq!(head("x-poll-secret"), "s1");
            w.looks += 1;
            let scopes = match w.fault {
                Fault::FewerScopes => json!(["read", "write"]),
                _ => json!(["read", "write", "delete", "control"]),
            };
            return match (w.looks, w.fault) {
                (1, _) | (_, Fault::Undecided) => ok(202, json!({ "status": "pending" })),
                (_, Fault::Denied) => error(403, "denied"),
                _ => ok(200, json!({ "token": TOKEN, "scopes": scopes })),
            };
        }
        _ => {}
    }
    w.saw_token |= !head("authorization").is_empty();
    if head("authorization") != format!("Bearer {TOKEN}") || w.signed_out {
        return error(401, "pairing_required");
    }
    if w.fault == Fault::NoStorage && asked != "GET /api/v1/storage" {
        return error(503, "storage_busy");
    }
    // an upload has a new name each time
    let upload = asked.split_once("/uploads/").map(|(start, rest)| {
        let (id, end) = rest
            .split_once('/')
            .map_or((rest, ""), |(id, _)| (id, "/complete"));
        if let Some(at) = w.parked.iter().position(|u| u.id == id) {
            let asked_for = w.parked.remove(at);
            let parked = w.upload.replace(asked_for);
            w.parked.extend(parked);
        }
        let known = w.upload.as_ref().filter(|u| u.id == id);
        known.map(|u| (u.foreign, format!("{start}/uploads/ID{end}")))
    });
    let asked = match &upload {
        Some(None) => return error(404, "not_found"),
        Some(Some((true, _))) => return error(403, "denied"),
        Some(Some((false, known))) => known,
        None => asked,
    };
    match asked {
        "GET /api/v1/storage" => {
            let writable = w.fault != Fault::ReadOnly;
            // what is in the trash takes its space still
            let here = w.files.iter().map(|(path, data)| (path, data.len() as u64));
            let used: Vec<_> = here.chain(w.trashed.iter().map(|(p, n)| (p, *n))).collect();
            let root = |name: &str, there: bool| {
                let on_it = used.iter().filter(|(path, _)| path.starts_with(name));
                let free = (1u64 << 30) - on_it.map(|(_, size)| size).sum::<u64>();
                json!({ "mounted": there, "writable": there && writable,
                "total_bytes": w.card, "available_bytes": free })
            };
            let listed = w.asked.iter().any(|a| a.ends_with("/plan"));
            let any = w.fault != Fault::NoStorage && w.mounting == 0;
            w.mounting = w.mounting.saturating_sub(1);
            let card = any
                && w.has_card()
                && w.fault != Fault::NoCard
                && !(w.fault == Fault::CardOut && listed);
            ok(
                200,
                json!({ "roots": { "sd": root("/sd/", card), "internal": root("/internal/", any) } }),
            )
        }
        "GET /api/v1/trash" => ok(
            200,
            json!({ "items": [
                { "root": "sd", "original_path": "/sd/old.flac", "size": 1u64 << 31 },
                { "root": "internal", "original_path": "/internal/x.flac", "size": 5 },
            ] }),
        ),
        "POST /api/v1/sync/plan" => list(w, &sent_json()),
        // it saves its own paths in a playlist, whatever was in it before
        "GET /api/v1/playlists/Liked%20Songs" | "PUT /api/v1/playlists/Liked%20Songs" => {
            let name = |root: &str| format!("/{root}/Liked Songs.m3u");
            let there = ["sd", "internal"].map(name);
            let there = there.into_iter().find(|p| w.files.contains_key(p));
            let path = there.expect("the real one makes it in a folder of its own");
            if asked.starts_with("GET") {
                return ok(200, json!({ "path": path }));
            }
            let asked = sent_json();
            let mut body = String::from("#EXTM3U\n");
            for track in asked["tracks"].as_array().unwrap() {
                let track = track.as_str().unwrap();
                body += &match track.strip_prefix("/sd/") {
                    Some(rel) => format!("/contents_ext/MUSIC/{rel}\n"),
                    None => track.replacen("/internal/", "/contents/Music/", 1) + "\n",
                };
            }
            w.files.insert(path.clone(), body.into_bytes());
            ok(200, json!({ "path": path }))
        }
        "POST /api/v1/uploads" => {
            let asked = sent_json();
            let session = asked["sync_id"].as_str().map(str::to_string);
            if session.as_ref().is_some_and(|id| !w.has_session(id)) {
                return no_session();
            }
            let path = asked["path"].as_str().unwrap().to_string();
            if let Some(refused) = w.refuses(&path) {
                return refused;
            }
            if path.starts_with("/sd/") && !w.has_card() {
                return error(404, "not_found");
            }
            let parked = w.upload.take();
            w.parked.extend(parked);
            if w.is_locked(&path) {
                return error(409, "upload_exists");
            }
            if w.orphans.len() + w.parked.len() >= 2 {
                let why = "maximum concurrent uploads (2) reached";
                let said = json!({ "error": { "code": "upload_exists", "message": why } });
                return (409, said.to_string().into_bytes());
            }
            if w.in_the_way(&path) {
                return error(409, "conflict");
            }
            if let Some(old) = w.files.get(&path).filter(|_| asked["overwrite"] != true) {
                let same = hex::encode(Sha256::digest(old)) == asked["sha256"];
                return error(409, if same { "duplicate" } else { "conflict" });
            }
            w.uploads += 1;
            let id = format!("u{}", w.uploads);
            w.upload = Some(Upload {
                id: id.clone(),
                path,
                foreign: false,
                session,
                sum: asked["sha256"].as_str().unwrap().into(),
                data: vec![],
            });
            ok(201, json!({ "upload_id": id, "chunk_size": 256 * 1024 }))
        }
        "PATCH /api/v1/uploads/ID" => {
            let data = &mut w.upload.as_mut().unwrap().data;
            let at: usize = head("upload-offset").parse().unwrap();
            if at != data.len() || (at > 0 && w.fault == Fault::Piece) {
                return error(409, "conflict");
            }
            data.extend(sent);
            w.received += sent.len();
            if w.fault == Fault::Damaged {
                data[at] ^= 1;
            }
            ok(200, json!({ "offset": data.len() }))
        }
        "GET /api/v1/uploads/ID" => ok(
            200,
            json!({ "offset": w.upload.as_ref().unwrap().data.len() }),
        ),
        "GET /api/v1/sync/status" => {
            let open = w.session.as_ref();
            let open = open.map(|(id, _)| json!({ "sync_id": id, "label": "media-ferry" }));
            ok(200, json!({ "active_session": open }))
        }
        "DELETE /api/v1/uploads/ID" => {
            w.upload = None;
            ok(200, json!({ "ok": true }))
        }
        "POST /api/v1/uploads/ID/complete" => {
            // the real one leaves a body unread, which breaks the connection
            assert!(sent.is_empty());
            let Upload {
                path,
                session,
                sum,
                data,
                ..
            } = w.upload.take().unwrap();
            let got = hex::encode(Sha256::digest(&data));
            if got != sum {
                return error(422, "checksum_mismatch");
            }
            // `Complete`: something else is there by now
            let data = if w.fault == Fault::Complete {
                vec![0]
            } else {
                data
            };
            if session.is_some() {
                w.counted.push(data.len() as u64);
            }
            w.files.insert(path, data);
            w.change(session.as_deref());
            match w.fault {
                Fault::Complete | Fault::LostComplete => error(500, "io_error"),
                Fault::OtherSum => ok(200, json!({ "sha256": "0" })),
                _ => ok(200, json!({ "sha256": got })),
            }
        }
        "POST /api/v1/auth/logout" => {
            assert!(sent.is_empty());
            w.signed_out = w.fault != Fault::NoLogout;
            match w.fault {
                Fault::LostLogout => (200, vec![]),
                _ => ok(200, json!({ "ok": true })),
            }
        }
        "POST /api/v1/sync/begin" => {
            let asked = sent_json();
            assert!(asked["root"] == "sd" || asked["root"] == "internal");
            if w.fault == Fault::Busy || w.session.is_some() {
                return error(409, "conflict");
            }
            w.begun.push(asked.clone());
            w.sessions += 1;
            let id = format!("y{}", w.sessions);
            if w.fault != Fault::NoSessions {
                w.session = Some((id.clone(), 0));
            }
            ok(201, json!({ "sync_id": id }))
        }
        "POST /api/v1/files/move" => {
            let asked = sent_json();
            let session = asked["sync_id"].as_str();
            if session.is_some_and(|id| !w.has_session(id)) {
                return no_session();
            }
            let path = |field: &str| asked[field].as_str().unwrap().to_string();
            let (from, to) = (path("from"), path("to"));
            if let Some(refused) = w.refuses(&from).or_else(|| w.refuses(&to)) {
                return refused;
            }
            // a file, or all in a folder
            let within = |path: &str, of: &str| {
                let rest = path.strip_prefix(of);
                rest.is_some_and(|r| r.is_empty() || r.starts_with('/'))
            };
            let all: Vec<String> = w.files.keys().cloned().collect();
            let moved: Vec<&String> = all.iter().filter(|f| within(f, &from)).collect();
            if moved.is_empty() {
                return error(404, "not_found");
            }
            if w.is_locked(&to) {
                return error(409, "upload_exists");
            }
            let lower = to.to_lowercase();
            if asked["overwrite"] != true && all.iter().any(|f| within(&f.to_lowercase(), &lower)) {
                return error(409, "conflict");
            }
            for old in moved {
                let data = w.files.remove(old).unwrap();
                w.files.insert(format!("{to}{}", &old[from.len()..]), data);
            }
            w.change(session);
            ok(200, json!({ "from": from, "to": to }))
        }
        "GET /api/v1/jobs/library-scan" => {
            let old = w.old_look.is_some_and(|ends| Instant::now() < ends);
            let running = old || w.looking > 0;
            w.looking = w.looking.saturating_sub(1);
            let status = if running { "running" } else { "idle" };
            ok(
                200,
                json!({ "status": status, "done": w.shown, "total": w.shown, "tracks": w.shown }),
            )
        }
        "POST /api/v1/library/scan" => {
            assert!(sent.is_empty());
            w.asked_to_look += 1;
            match w.fault {
                Fault::NoLook => return error(503, "player_offline"),
                Fault::LateLook if w.asked_to_look < 3 => return error(503, "player_offline"),
                _ => w.look(),
            }
            ok(202, json!({ "status": "started" }))
        }
        _ if asked.starts_with(SESSION) => {
            assert!(sent.is_empty());
            let id = asked[SESSION.len()..].trim_end_matches("/commit");
            if !w.has_session(id) {
                return no_session();
            }
            let (_, changed) = w.session.take().unwrap();
            let started = !matches!(w.fault, Fault::NoLook | Fault::LateLook | Fault::OldLook)
                && w.old_look.is_none();
            if started {
                w.look();
            }
            // it says so also when it did not
            ok(
                200,
                json!({ "mutated_files": changed, "scan_triggered": true,
                    "scan": { "started": started } }),
            )
        }
        _ if asked.starts_with(END) => {
            let id = &asked[END.len()..];
            if !w.has_session(id) {
                return no_session();
            }
            let (_, changed) = w.session.take().unwrap();
            let busy = matches!(w.fault, Fault::NoLook | Fault::LateLook | Fault::OldLook)
                || w.old_look.is_some();
            if changed > 0 && !busy {
                w.look();
            }
            ok(200, json!({ "ok": true, "mutated_files": changed }))
        }
        _ if asked.starts_with(REMOVE) => {
            let (path, id) = match asked[REMOVE.len()..].split_once("?sync_id=") {
                Some((path, id)) => (path, Some(id)),
                None => (&asked[REMOVE.len()..], None),
            };
            if id.is_some_and(|id| !w.has_session(id)) {
                return no_session();
            }
            let path = from_url(path);
            if let Some(refused) = w.refuses(&path) {
                return refused;
            }
            if w.is_locked(&path) {
                return error(409, "upload_exists");
            }
            let there = w.has_card().then(|| w.files.remove(&path)).flatten();
            match there {
                Some(data) => {
                    w.trashed.push((path, data.len() as u64));
                    w.change(id);
                    ok(200, json!({ "trashed": { "id": "t" } }))
                }
                None => error(404, "not_found"),
            }
        }
        _ if asked.starts_with(HEAD) => {
            let path = from_url(&asked[HEAD.len()..]);
            let inside = format!("{path}/");
            match w.files.get(&path) {
                // only its size is sent
                Some(data) => (200, data.clone()),
                None if w.files.keys().any(|f| f.starts_with(&inside)) => (200, vec![]),
                None => error(404, "not_found"),
            }
        }
        _ if asked.starts_with(FOLDER) => folder(w, &asked[FOLDER.len()..]),
        _ if asked.starts_with(FILES) => match w.files.get(&from_url(&asked[FILES.len()..])) {
            Some(data) => (200, data.clone()),
            None => error(404, "not_found"),
        },
        _ => panic!("the stand-in does not know {asked}"),
    }
}

const HEAD: &str = "HEAD /api/v1/files";
const FILES: &str = "GET /api/v1/files";
const FOLDER: &str = "GET /api/v1/files?path=";
const REMOVE: &str = "DELETE /api/v1/files";
const END: &str = "DELETE /api/v1/sync/";
const SESSION: &str = "POST /api/v1/sync/";

fn from_url(path: &str) -> String {
    let mut bytes = path.bytes();
    let mut plain = Vec::new();
    while let Some(byte) = bytes.next() {
        plain.push(match byte {
            b'%' => {
                let code = [bytes.next().unwrap(), bytes.next().unwrap()];
                hex::decode(code).unwrap()[0]
            }
            _ => byte,
        });
    }
    String::from_utf8(plain).unwrap()
}

/// Compares a list of files with those there. Only an empty one is known here.
fn list(w: &World, asked: &Value) -> (u16, Vec<u8>) {
    assert_eq!(asked["files"], json!([]));
    assert_eq!(asked["include_extra"], true);
    let root = format!("/{}/", asked["root"].as_str().unwrap());
    let mut extra: Vec<Value> = w
        .files
        .iter()
        .filter(|(path, _)| path.starts_with(&root) && !path.contains("/."))
        .map(|(path, data)| json!({ "path": path, "size": data.len(), "mtime": StandIn::MTIME }))
        .collect();
    let lists = w.asked.iter().filter(|a| a.ends_with("/plan")).count();
    match w.fault {
        Fault::CardBack if lists == 1 => extra.truncate(extra.len() / 2),
        Fault::CardLoose => {
            extra.remove(lists % extra.len());
        }
        Fault::ListRefused => return error(500, "io_error"),
        Fault::ListGone => return ok(200, json!({ "missing": [] })),
        Fault::ListTwice => extra.push(extra[0].clone()),
        Fault::ListElsewhere => {
            extra.push(json!({ "path": "/internal/x.mp3", "size": 1, "mtime": 1 }))
        }
        Fault::ListNoSize => extra.push(json!({ "path": format!("{root}x.mp3"), "mtime": 1 })),
        _ => {}
    }
    ok(200, json!({ "missing": [], "changed": [], "extra": extra }))
}

/// What is in one folder: folders first, and so many of them at once.
fn folder(w: &World, asked: &str) -> (u16, Vec<u8>) {
    let mut asked = asked.split('&');
    let start = format!("{}/", from_url(asked.next().unwrap()));
    let mut number = |name: &str| -> usize {
        let value = asked.next().unwrap().strip_prefix(name).unwrap();
        value.parse().unwrap()
    };
    let (offset, limit) = (number("offset="), number("limit="));
    let mut entries = BTreeMap::new();
    for (path, data) in &w.files {
        let Some(rel) = path.strip_prefix(&start).filter(|r| !r.starts_with('.')) else {
            continue;
        };
        let (name, kind, size) = match rel.split_once('/') {
            Some((name, _)) => (name, "dir", 0),
            None => (rel, "file", data.len()),
        };
        let entry = json!({ "name": name, "path": format!("{start}{name}"), "kind": kind,
            "size": size, "mtime": StandIn::MTIME });
        entries.insert((kind, name), entry);
    }
    let page: Vec<_> = entries
        .values()
        .skip(offset)
        .take(limit.min(1000))
        .collect();
    ok(200, json!({ "entries": page, "total": entries.len() }))
}

fn serve(stream: TcpStream, world: &Mutex<World>, home: usize) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let asked = line.rsplit_once(' ').unwrap().0.to_string();
    let mut head = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        head.insert(name.to_lowercase(), value.trim().to_string());
    }
    let length = head.get("content-length").map_or(0, |n| n.parse().unwrap());
    let mut sent = vec![0; length];
    reader.read_exact(&mut sent).unwrap();
    let ((status, body), fault) = {
        let mut world = world.lock().unwrap();
        if world.home != home {
            // another player: it must not get the token
            assert!(!head.contains_key("authorization"));
            if world.printer {
                let mut out = reader.into_inner();
                let _ = write!(out, "HTTP/1.1 404 X\r\nContent-Length: 0\r\n\r\n");
                return;
            }
            let mut other = json!({ "api": 1, "name": "musicOS", "model": "NW-A105" });
            other["serial"] = json!("someone");
            let said = other.to_string();
            let mut out = reader.into_inner();
            let length = said.len();
            let _ = write!(
                out,
                "HTTP/1.1 200 X\r\nContent-Length: {length}\r\n\r\n{said}"
            );
            return;
        }
        world.asked.push(asked.clone());
        world.goes_away(&asked);
        if world.away > 0 {
            world.away -= 1;
            return;
        }
        if world.is_gone() {
            return;
        }
        // one that runs when the session is opened
        if world.fault == Fault::OldLook && asked.ends_with("/begin") {
            world.looking = 1000;
        }
        if asked.ends_with("/begin") {
            let lasts = match world.fault {
                Fault::LongLook => Some(1500),
                Fault::EndlessLook => Some(600_000),
                _ => None,
            };
            world.old_look = lasts.map(|ms| Instant::now() + Duration::from_millis(ms));
        }
        if world.fault == Fault::OldLook && asked.ends_with("/commit") {
            world.looking = 3;
        }
        let said = reply(&mut world, &asked, &head, &sent);
        if world.loses(&asked) {
            return;
        }
        (said, world.fault)
    };
    let to = match status {
        302 => "Location: /elsewhere\r\n",
        _ => "",
    };
    let mut out = reader.into_inner();
    let _ = write!(
        out,
        "HTTP/1.1 {status} X\r\n{to}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let whole = match fault {
        Fault::ListCut if asked.ends_with("/plan") => body.len() / 2,
        Fault::FileCut if asked.starts_with(FILES) => body.len() / 2,
        _ if asked.starts_with("HEAD ") => 0,
        _ => body.len(),
    };
    let _ = out.write_all(&body[..whole]);
}
