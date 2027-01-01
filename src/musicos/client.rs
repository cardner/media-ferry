//! Requests to a musicOS player, and what can go wrong with them.

use std::fmt;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

use super::names;
use crate::util::http;

/// The version of the service's API this was written for.
const API: u64 = 1;
const PORT: u16 = 8080;

/// Listing a card of 25,000 songs took 28 seconds, comparing one 52, and in that
/// time nothing arrives.
const PATIENT: Duration = Duration::from_secs(300);

/// No answer is larger. A list of 25,000 files has about 5 MB.
const MOST: u64 = 128 * 1024 * 1024;

/// No text file the app reads is larger: its record of 25,000 songs has 5 MB.
const TEXT: u64 = 64 * 1024 * 1024;

/// A request that did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub kind: Kind,
    /// For the user and the log. Never holds the token.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// No answer: Wi-Fi is off, the player sleeps, or the address is another's.
    Away,
    /// The token is not, or no longer, valid: pair again.
    SignedOut,
    /// The user did not allow this.
    Forbidden,
    NotFound,
    /// Something is in the way: a file of that name, or another sync.
    Conflict,
    /// The very file that was to be sent is there already.
    Duplicate,
    /// The sync session has ended: open another.
    NoSession,
    /// Another musicOS player than the one expected.
    OtherPlayer,
    /// It answers, but what was looked at is not there any more: another card is
    /// in, or none, or USB has the storages. Look again.
    Gone,
    /// There is no room for a file. A smaller one may fit.
    Full,
    /// So little is free that the player lets nothing be removed or moved.
    Stuck,
    /// The user ended the sync.
    Stopped,
    Other,
}

impl Trouble {
    pub fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }

    /// The API is young: say what is not as it was.
    pub(super) fn changed(what: &str) -> Self {
        Self::new(
            Kind::Other,
            format!("the Walkman's answer has no {what}; its software may be too new"),
        )
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Trouble {}

pub type Result<T> = std::result::Result<T, Trouble>;

/// What the player gives once the user approved. Shows itself nowhere.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// To save it, with the app's other secrets.
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hidden)")
    }
}

/// One of the player's two places for music.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Sd,
    Internal,
}

impl Storage {
    pub fn name(self) -> &'static str {
        match self {
            Storage::Sd => "sd",
            Storage::Internal => "internal",
        }
    }

    /// In a sentence.
    pub(super) fn shown(self) -> &'static str {
        match self {
            Storage::Sd => "SD card",
            Storage::Internal => "internal storage",
        }
    }

    /// The player's path of a file in this storage's music folder, spelled so
    /// that its card can hold it (`names`).
    pub(super) fn path(self, rel: &str) -> Result<String> {
        let odd = |part: &str| part.is_empty() || part == "." || part == "..";
        if rel.contains(['\\', '\0']) || rel.split('/').any(odd) {
            return Err(Trouble::new(
                Kind::Other,
                format!("{rel} is not a path in the music folder"),
            ));
        }
        Ok(format!("/{}/{}", self.name(), names::on_card(rel)))
    }
}

/// How a storage is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub storage: Storage,
    pub writable: bool,
    pub total: u64,
    pub free: u64,
}

/// How requests reach the player: one address, looked up once.
#[derive(Clone)]
struct Line {
    quick: ureq::Agent,
    patient: ureq::Agent,
    base: String,
    /// The number behind the name, which can be another tomorrow.
    address: SocketAddr,
}

impl Line {
    fn to(address: &str) -> Result<Self> {
        let host = address.strip_prefix("http://").unwrap_or(address);
        let host = host.trim_end_matches('/');
        if host.is_empty() || host.contains(['/', '@', '?', '#', ' ']) {
            return Err(Trouble::new(
                Kind::Other,
                format!("{address} is not an address such as 192.168.1.20"),
            ));
        }
        let host = match host.contains(':') {
            true => host.to_string(),
            false => format!("{host}:{PORT}"),
        };
        // a name would be asked for on the network
        if cfg!(test) && host.parse::<SocketAddr>().is_err() {
            return Err(Trouble::new(Kind::Away, "tests look up no names"));
        }
        let found: Vec<SocketAddr> = host
            .to_socket_addrs()
            .map_err(|e| Trouble::new(Kind::Away, format!("cannot find {host}: {e}")))?
            // the service listens on IPv4 only
            .filter(SocketAddr::is_ipv4)
            .collect();
        if found.is_empty() {
            return Err(Trouble::new(
                Kind::Away,
                format!("{host} has no IPv4 address"),
            ));
        }
        if let Some(far) = found.iter().find(|a| !allowed(a.ip())) {
            return Err(Trouble::new(
                Kind::Other,
                format!(
                    "{} is not on a home network, and the connection is not encrypted",
                    far.ip()
                ),
            ));
        }
        let address = found[0];
        let agent = || {
            let found = found.clone();
            http::agent(None)
                // the token goes nowhere else, also when the name changes hands
                .redirects(0)
                .resolver(move |_: &str| Ok(found.clone()))
        };
        Ok(Self {
            quick: agent().build(),
            patient: agent().timeout_read(PATIENT).build(),
            base: format!("http://{host}"),
            address,
        })
    }
}

/// Tests stay on this computer: a real player once answered one.
fn allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) if cfg!(test) => ip.is_loopback(),
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(_) => false,
    }
}

/// A musicOS player that answered, and was sent no token.
#[derive(Clone)]
pub struct Found {
    line: Line,
    /// Such as `NW-ZX300A`.
    pub model: String,
    /// What tells players apart, whatever their address.
    pub serial: String,
    /// Where it was found, as numbers, to try first the next time.
    pub address: String,
}

impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} at {}", self.model, self.serial, self.address)
    }
}

/// Whether this can be a serial. It becomes part of a host name and of names in
/// the app's files, and any device can claim to be a player.
fn is_serial(text: &str) -> bool {
    let fits = |c: char| c.is_ascii_alphanumeric() || c == '-';
    (1..=40).contains(&text.len()) && text.chars().all(fits)
}

/// Whether this can be a model, to show and to save.
fn is_model(text: &str) -> bool {
    let fits = |c: char| c.is_ascii_graphic() || c == ' ';
    (1..=40).contains(&text.len()) && text.chars().all(fits)
}

impl Found {
    /// Asks what is at an address, such as `192.168.1.20` or
    /// `walkman-ab12cd.local`.
    pub fn at(address: &str) -> Result<Self> {
        let line = Line::to(address)?;
        let path = "/api/v1/status";
        let request = line.quick.get(&format!("{}{path}", line.base));
        let status = json(answer(path, request.call())?)?;
        if status["name"] != "musicOS" {
            return Err(Trouble::new(
                Kind::Other,
                format!("what answers at {address} is not musicOS"),
            ));
        }
        if status["api"] != API {
            return Err(Trouble::new(
                Kind::Other,
                "this version of musicOS is not known to the app yet",
            ));
        }
        let (model, serial) = (text(&status, "model")?, text(&status, "serial")?);
        if !is_model(&model) || !is_serial(&serial) {
            return Err(Trouble::new(
                Kind::Other,
                format!("what answers at {address} gives an odd model or serial"),
            ));
        }
        let address = match line.address.port() {
            PORT => line.address.ip().to_string(),
            _ => line.address.to_string(),
        };
        Ok(Self {
            model,
            serial,
            address,
            line,
        })
    }

    /// For a picture of a screen: nothing answers there. Those are compared on
    /// macOS only.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn made_up(model: &str, serial: &str, address: &str) -> Self {
        Self {
            line: Line::to("127.0.0.1").unwrap(),
            model: model.into(),
            serial: serial.into(),
            address: address.into(),
        }
    }

    /// The address of a page on the player.
    pub(super) fn page(&self, path: &str) -> String {
        format!("{}{path}", self.line.base)
    }

    pub(super) fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.line.quick.request(method, &self.page(path))
    }

    /// Uses a token that the player with this serial gave. Nothing is sent when
    /// it is another player.
    pub fn sign_in(self, serial: &str, token: Token) -> Result<Client> {
        if self.serial != serial {
            return Err(Trouble::new(
                Kind::OtherPlayer,
                format!(
                    "another Walkman answers there: {} {}, not {serial}",
                    self.model, self.serial
                ),
            ));
        }
        Ok(Client {
            line: self.line,
            token,
        })
    }
}

/// A player that is asked with a token.
pub struct Client {
    line: Line,
    token: Token,
}

impl Client {
    fn with(&self, agent: &ureq::Agent, method: &str, path: &str) -> ureq::Request {
        agent
            .request(method, &format!("{}{path}", self.line.base))
            .set("Authorization", &format!("Bearer {}", self.token.0))
    }

    pub(super) fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.with(&self.line.quick, method, path)
    }

    /// For what keeps the player busy a while before it answers.
    pub(super) fn slow_request(&self, method: &str, path: &str) -> ureq::Request {
        self.with(&self.line.patient, method, path)
    }

    /// For what makes it read or write a whole file of `size` bytes. It needs
    /// longer for a large one, but a lost connection should not take as long to
    /// be noticed as the longest list.
    pub(super) fn file_request(&self, method: &str, path: &str, size: u64) -> ureq::Request {
        let time = Duration::from_secs(60 + size / 2_000_000);
        self.slow_request(method, path).timeout(time)
    }

    /// Whether a file or a folder of this name is there.
    pub(super) fn has(&self, storage: Storage, rel: &str) -> Result<bool> {
        let path = format!("/api/v1/files{}", in_url(&storage.path(rel)?));
        match answer(&path, self.request("HEAD", &path).call()) {
            Ok(_) => Ok(true),
            Err(t) if t.kind == Kind::NotFound => Ok(false),
            Err(t) => Err(t),
        }
    }

    /// Bytes of a file; `None` when it is not there.
    pub(super) fn size(&self, storage: Storage, rel: &str) -> Result<Option<u64>> {
        let path = format!("/api/v1/files{}", in_url(&storage.path(rel)?));
        match answer(&path, self.request("HEAD", &path).call()) {
            Ok(said) => {
                let size = said.header("Content-Length").and_then(|n| n.parse().ok());
                size.map(Some).ok_or_else(|| Trouble::changed("size"))
            }
            Err(t) if t.kind == Kind::NotFound => Ok(None),
            Err(t) => Err(t),
        }
    }

    /// The storages that are there.
    pub fn storages(&self) -> Result<Vec<Room>> {
        let path = "/api/v1/storage";
        let said = json(answer(path, self.request("GET", path).call())?)?;
        let mut rooms = Vec::new();
        for storage in [Storage::Sd, Storage::Internal] {
            let root = &said["roots"][storage.name()];
            if root["mounted"]
                .as_bool()
                .ok_or_else(|| Trouble::changed("\"mounted\""))?
            {
                let bytes = |field: &str| {
                    let bytes = root[field].as_u64();
                    bytes.ok_or_else(|| Trouble::changed(&format!("{field:?}")))
                };
                rooms.push(Room {
                    storage,
                    writable: root["writable"] == true,
                    total: bytes("total_bytes")?,
                    free: bytes("available_bytes")?,
                });
            }
        }
        Ok(rooms)
    }

    /// A small text file, whole or not at all.
    pub fn read_text(&self, storage: Storage, rel: &str) -> Result<String> {
        let path = format!("/api/v1/files{}", in_url(&storage.path(rel)?));
        let response = answer(&path, self.request("GET", &path).call())?;
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(TEXT + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Trouble::new(Kind::Away, format!("{rel} did not arrive whole: {e}")))?;
        if bytes.len() as u64 > TEXT {
            return Err(Trouble::new(Kind::Other, format!("{rel} is too large")));
        }
        String::from_utf8(bytes)
            .map_err(|_| Trouble::new(Kind::Other, format!("{rel} is not a text file")))
    }

    /// Bytes of the files in a storage's trash.
    pub fn in_trash(&self, storage: Storage) -> Result<u64> {
        let path = "/api/v1/trash";
        let said = json(answer(path, self.request("GET", path).call())?)?;
        let items = said["items"].as_array();
        let items = items.ok_or_else(|| Trouble::changed("\"items\""))?;
        let here = items.iter().filter(|i| i["root"] == storage.name());
        Ok(here.filter_map(|i| i["size"].as_u64()).sum())
    }

    /// Gives the token up, and makes sure that it no longer works.
    pub fn sign_out(self) -> Result<()> {
        let path = "/api/v1/auth/logout";
        // no body: the service leaves one unread, and the answer gets lost
        let left = answer(path, self.request("POST", path).call());
        // the token itself tells, also when the answer got lost
        match (self.storages(), left) {
            (Err(t), _) if t.kind == Kind::SignedOut => Ok(()),
            (_, Err(t)) | (Err(t), _) => Err(t),
            _ => Err(Trouble::new(Kind::Other, "the token still works")),
        }
    }
}

/// A path as part of a URL: song names can have `?`, `#` and `%` in them.
pub(super) fn in_url(path: &str) -> String {
    let mut url = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'/' | b'.' | b'-' | b'_' | b'~' => url.push(byte as char),
            _ if byte.is_ascii_alphanumeric() => url.push(byte as char),
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

#[allow(clippy::result_large_err)] // ureq's own type
pub(super) fn answer(
    path: &str,
    result: std::result::Result<ureq::Response, ureq::Error>,
) -> Result<ureq::Response> {
    match result {
        Ok(response) if response.status() < 300 => Ok(response),
        Ok(response) => Err(Trouble::new(
            Kind::Other,
            format!("{path}: unexpected HTTP {}", response.status()),
        )),
        Err(ureq::Error::Status(status, response)) => {
            let said = json(response).unwrap_or_default();
            let code = said["error"]["code"].as_str().unwrap_or("");
            let message = said["error"]["message"].as_str().unwrap_or("");
            let kind = match status {
                401 => Kind::SignedOut,
                403 => Kind::Forbidden,
                // the service has no code of its own for it
                404 if message == "sync session not found" => Kind::NoSession,
                404 => Kind::NotFound,
                409 if code == "duplicate" => Kind::Duplicate,
                // a file that was cut off frees its place after 10 minutes
                409 if message.contains("maximum concurrent") => {
                    return Err(Trouble::new(
                        Kind::Stuck,
                        "the Walkman still waits for files that were cut off. Try again in 10 minutes",
                    ));
                }
                409 if code == "upload_exists" => {
                    return Err(Trouble::new(
                        Kind::Conflict,
                        "the Walkman still waits for the rest of it, as it was cut off. Sync again in 10 minutes",
                    ));
                }
                409 => Kind::Conflict,
                503 if code == "storage_busy" => {
                    return Err(Trouble::new(
                        Kind::Gone,
                        "the Walkman's storage is in use by USB, or its card is being taken out",
                    ));
                }
                507 => Kind::Full,
                _ => Kind::Other,
            };
            let text = format!("{path}: HTTP {status} {code} {message}");
            Err(Trouble::new(kind, text.trim_end()))
        }
        Err(ureq::Error::Transport(e)) => Err(Trouble::new(
            Kind::Away,
            format!("the Walkman does not answer ({})", e.kind()),
        )),
    }
}

/// An answer that stops halfway is an error, never a shorter answer.
pub(super) fn json(response: ureq::Response) -> Result<Value> {
    serde_json::from_reader(std::io::BufReader::new(response.into_reader().take(MOST))).map_err(
        |e| match e.is_io() || e.is_eof() {
            true => Trouble::new(Kind::Away, format!("the Walkman's answer stopped: {e}")),
            false => Trouble::new(Kind::Other, format!("the answer was not JSON: {e}")),
        },
    )
}

pub(super) fn text(from: &Value, field: &str) -> Result<String> {
    from[field]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Trouble::changed(&format!("{field:?}")))
}

#[cfg(test)]
mod tests {
    use super::super::stand_in::{Fault, StandIn};
    use super::*;

    #[test]
    fn a_player_says_which_one_it_is() {
        let player = StandIn::new(Fault::None);
        let found = Found::at(&player.address).unwrap();
        assert_eq!(
            (&*found.model, &*found.serial),
            ("NW-ZX300A", StandIn::SERIAL)
        );
    }

    #[test]
    fn what_is_not_a_known_player_is_refused() {
        for fault in [Fault::OtherApi, Fault::NotMusicOs, Fault::Redirect] {
            let player = StandIn::new(fault);
            let why = Found::at(&player.address).expect_err("refused");
            assert_eq!(why.kind, Kind::Other, "{why}");
            assert_eq!(player.asked(), ["GET /api/v1/status"]);
        }
    }

    #[test]
    fn a_token_goes_to_no_other_player() {
        let player = StandIn::new(Fault::None);
        let found = Found::at(&player.address).unwrap();
        let why = found.sign_in("ffffff", StandIn::token()).err().unwrap();
        assert_eq!(why.kind, Kind::OtherPlayer);
        assert!(!player.saw_token());
    }

    #[test]
    fn a_serial_and_a_model_are_plain_words() {
        assert!(is_serial("ab12cd") && is_serial("musicos-2"));
        for odd in ["", "a.b", "../x", "a b", "ü", "a\n", &"a".repeat(41)] {
            assert!(!is_serial(odd), "{odd:?}");
        }
        assert!(is_model("NW-ZX300A") && !is_model("NW\u{1b}[2J") && !is_model(""));
    }

    #[test]
    fn only_a_home_network_is_asked() {
        for address in [
            "8.8.8.8",
            "http://1.1.1.1:8080",
            "user@127.0.0.1",
            "127.0.0.1/x",
            "",
        ] {
            assert!(Line::to(address).is_err(), "{address}");
        }
        // and tests do not even ask that
        assert!(Line::to("192.168.1.20").is_err());
        assert!(Line::to("127.0.0.1").is_ok());
    }

    #[test]
    fn a_player_that_is_away_is_told_from_one_that_refuses() {
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = nobody.local_addr().unwrap().to_string();
        drop(nobody);
        assert_eq!(Found::at(&address).err().unwrap().kind, Kind::Away);

        let player = StandIn::new(Fault::None);
        let client = Found::at(&player.address)
            .unwrap()
            .sign_in(StandIn::SERIAL, Token::new("wmk_old"))
            .unwrap();
        assert_eq!(client.storages().unwrap_err().kind, Kind::SignedOut);
    }

    /// On one that is used again no time limit holds, and a player that switched
    /// itself off was waited for without end.
    #[test]
    fn each_request_has_its_own_connection() {
        let (address, made) = http::keeps_open::serve(4);
        let line = Line::to(&address).unwrap();
        for agent in [&line.quick, &line.patient, &line.quick, &line.patient] {
            let said = agent.get(&line.base).call().unwrap();
            assert_eq!(said.into_string().unwrap(), "{}");
        }
        assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 4);
    }

    #[test]
    fn storages_that_are_there_are_told() {
        let player = StandIn::new(Fault::None);
        let rooms = player.client().storages().unwrap();
        assert_eq!(rooms.len(), 2);
        assert_eq!(rooms[0].storage, Storage::Sd);
        assert!(rooms[0].writable && rooms[0].free > 0);

        let player = StandIn::new(Fault::NoCard);
        let rooms = player.client().storages().unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].storage, Storage::Internal);
    }

    #[test]
    fn signed_out_is_what_the_token_says() {
        for (fault, out) in [
            (Fault::None, true),
            (Fault::LostLogout, true),
            (Fault::NoLogout, false),
        ] {
            let player = StandIn::new(fault);
            assert_eq!(player.client().sign_out().is_ok(), out);
        }
    }

    #[test]
    fn a_token_is_never_shown() {
        let shown = format!("{:?}", StandIn::token());
        assert!(!shown.contains("wmk"), "{shown}");
    }

    #[test]
    fn a_path_stays_in_the_music_folder() {
        assert_eq!(Storage::Sd.path("A/ü.flac").unwrap(), "/sd/A/ü.flac");
        for rel in ["", "/A", "A//b", "../b", "A/../../b", "A/.", "A\\b"] {
            assert!(Storage::Sd.path(rel).is_err(), "{rel}");
        }
    }
}
