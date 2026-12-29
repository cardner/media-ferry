//! A stand-in for the player's web service, for the tests. It answers as the
//! source of `musicos-webd` says (December 2026), with switches for what can go
//! wrong. `spikes/musicos-probe` did the same steps on a real NW-ZX300A.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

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
}

struct Upload {
    path: String,
    sum: String,
    data: Vec<u8>,
}

struct World {
    serial: String,
    fault: Fault,
    files: BTreeMap<String, Vec<u8>>,
    upload: Option<Upload>,
    looks: u32,
    wished: Value,
    signed_out: bool,
    saw_token: bool,
    asked: Vec<String>,
}

pub struct StandIn {
    pub serial: String,
    pub address: String,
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
            looks: 0,
            wished: Value::Null,
            signed_out: false,
            saw_token: false,
            asked: vec![],
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shared = world.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, &shared);
            }
        });
        Self {
            serial,
            address,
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

    /// Another player has its address from now on.
    pub fn becomes(&self, serial: &str) {
        self.world.lock().unwrap().serial = serial.into();
    }

    pub fn upload_open(&self) -> bool {
        self.world.lock().unwrap().upload.is_some()
    }

    pub fn wished(&self) -> Value {
        self.world.lock().unwrap().wished.clone()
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
    match asked {
        "GET /api/v1/storage" => {
            let root = |there: bool| {
                json!({ "mounted": there, "writable": there,
                "total_bytes": 1u64 << 32, "available_bytes": 1u64 << 30 })
            };
            let listed = w.asked.iter().any(|a| a.ends_with("/plan"));
            let any = w.fault != Fault::NoStorage;
            let card = any && w.fault != Fault::NoCard && !(w.fault == Fault::CardOut && listed);
            ok(
                200,
                json!({ "roots": { "sd": root(card), "internal": root(any) } }),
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
        "POST /api/v1/uploads" => {
            let asked = sent_json();
            if !asked["sync_id"].is_null() {
                return error(404, "not_found");
            }
            let path = asked["path"].as_str().unwrap().to_string();
            if w.files.contains_key(&path) && asked["overwrite"] != true {
                return error(409, "conflict");
            }
            w.upload = Some(Upload {
                path,
                sum: asked["sha256"].as_str().unwrap().into(),
                data: vec![],
            });
            ok(201, json!({ "upload_id": "u1", "chunk_size": 256 * 1024 }))
        }
        "PATCH /api/v1/uploads/u1" => {
            let data = &mut w.upload.as_mut().unwrap().data;
            let at: usize = head("upload-offset").parse().unwrap();
            if at != data.len() || (at > 0 && w.fault == Fault::Piece) {
                return error(409, "conflict");
            }
            data.extend(sent);
            if w.fault == Fault::Damaged {
                data[at] ^= 1;
            }
            ok(200, json!({ "offset": data.len() }))
        }
        "DELETE /api/v1/uploads/u1" => {
            w.upload = None;
            ok(200, json!({ "ok": true }))
        }
        "POST /api/v1/uploads/u1/complete" => {
            // the real one leaves a body unread, which breaks the connection
            assert!(sent.is_empty());
            let Upload { path, sum, data } = w.upload.take().unwrap();
            let got = hex::encode(Sha256::digest(&data));
            if got != sum {
                return error(422, "checksum_mismatch");
            }
            w.files.insert(path, data);
            match w.fault {
                Fault::Complete => error(500, "io_error"),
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
        _ if asked.starts_with(FILES) => match w.files.get(&from_url(&asked[FILES.len()..])) {
            Some(data) => (200, data.clone()),
            None => error(404, "not_found"),
        },
        _ => panic!("the stand-in does not know {asked}"),
    }
}

const FILES: &str = "GET /api/v1/files";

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

fn serve(stream: TcpStream, world: &Mutex<World>) {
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
        world.asked.push(asked.clone());
        (reply(&mut world, &asked, &head, &sent), world.fault)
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
        _ => body.len(),
    };
    let _ = out.write_all(&body[..whole]);
}
