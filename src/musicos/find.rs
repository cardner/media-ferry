//! Looking for musicOS players on this network.
//!
//! In LAN mode a player announces itself as `_walkman._tcp` over mDNS. The app
//! asks once, itself, and only when the user wants a Walkman on Wi-Fi: a look
//! takes seconds. What an answer says is only a hint of where to ask. Which
//! player is there, its status tells ([`Found::at`]).
//!
//! An address can change and does not say which player has it. The serial does.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::client::{Found, Kind, Result, Trouble};

/// Where every device that answers mDNS listens.
const EVERYONE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
const SERVICE: &str = "_walkman._tcp.local";

/// How long to listen. The question goes out twice in that time: Wi-Fi loses
/// some, and a player may take a second to answer.
const LISTEN: Duration = Duration::from_secs(3);
/// How long to look for one player, wherever it may be.
const LOOK: Duration = Duration::from_secs(12);
/// Longer than [`LISTEN`]: a real one was found within 3.1 s when only mDNS knew.
const SOON: Duration = match cfg!(test) {
    true => Duration::from_millis(500),
    false => Duration::from_secs(5),
};

const PTR: u16 = 12;
const A: u16 = 1;
const SRV: u16 = 33;

/// Every musicOS player that answers on this network now.
pub fn around() -> Result<Vec<Found>> {
    around_at(EVERYONE)
}

fn around_at(everyone: SocketAddr) -> Result<Vec<Found>> {
    let mut asked = Vec::new();
    ask(everyone, LISTEN, |address| {
        asked.push(std::thread::spawn(move || Found::at(&address)));
        true
    })?;
    let mut players: Vec<Found> = Vec::new();
    // one that announced itself and gives no status is no player to offer
    for found in asked.into_iter().filter_map(|a| a.join().ok()?.ok()) {
        if !players.iter().any(|p| p.serial == found.serial) {
            players.push(found);
        }
    }
    players.sort_by(|a, b| (&a.model, &a.serial).cmp(&(&b.model, &b.serial)));
    Ok(players)
}

/// The player with this serial, wherever it is now: at its last address, under
/// its own name, or where it announces itself. All are tried at once, as an
/// address nobody has takes long to say so. No token is sent.
pub fn locate(serial: &str, last: &str) -> Result<Found> {
    locate_at(serial, last, EVERYONE, LOOK)
}

/// The same with less patience, for a look the user did not ask for.
pub fn locate_soon(serial: &str, last: &str) -> Result<Found> {
    locate_at(serial, last, EVERYONE, SOON)
}

fn locate_at(serial: &str, last: &str, everyone: SocketAddr, look: Duration) -> Result<Found> {
    let (tell, told) = mpsc::channel();
    let guesses = [last.to_string(), format!("walkman-{serial}.local")];
    // tests ask nobody on the network where it went
    #[cfg(test)]
    let guesses = guesses
        .into_iter()
        .chain(tests::MOVED.lock().unwrap().get(serial).cloned());
    for guess in guesses.into_iter().filter(|g| !g.is_empty()) {
        let tell = tell.clone();
        std::thread::spawn(move || tell.send(Found::at(&guess)));
    }
    std::thread::spawn(move || {
        let heard = ask(everyone, LISTEN, |address| {
            let tell = tell.clone();
            // an error: it was found, and nobody waits any more
            let wanted = tell.send(Err(away("?"))).is_ok();
            std::thread::spawn(move || tell.send(Found::at(&address)));
            wanted
        });
        if let Err(t) = heard {
            let _ = tell.send(Err(t));
        }
    });
    let until = Instant::now() + look;
    let left = || until.saturating_duration_since(Instant::now());
    while let Ok(found) = told.recv_timeout(left()) {
        match found {
            Ok(found) if found.serial == serial => return Ok(found),
            // another device has its old address now, or nobody has
            Ok(_) | Err(_) => {}
        }
    }
    Err(away(serial))
}

fn away(serial: &str) -> Trouble {
    Trouble::new(
        Kind::Away,
        format!("the Walkman {serial} was not found on this network"),
    )
}

/// Asks everyone for players, and gives `each` address that answers, once,
/// until the time is up or it returns false.
fn ask(everyone: SocketAddr, listen: Duration, mut each: impl FnMut(String) -> bool) -> Result<()> {
    // tests stay on this computer
    if cfg!(test) && !everyone.ip().is_loopback() {
        return Ok(());
    }
    let failed = |e: std::io::Error| {
        Trouble::new(
            Kind::Away,
            format!("this computer cannot look around the network ({e})"),
        )
    };
    let from = if everyone.ip().is_loopback() {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    // From a port of its own, so that players answer to it directly, and
    // whatever else on this computer uses mDNS is left alone.
    let socket = UdpSocket::bind((from, 0)).map_err(failed)?;
    let question = question();
    socket.send_to(&question, everyone).map_err(failed)?;
    let started = Instant::now();
    let mut again = true;
    let mut seen = Vec::new();
    let mut packet = [0; 9000];
    while started.elapsed() < listen {
        if again && started.elapsed() > listen / 3 {
            again = false;
            let _ = socket.send_to(&question, everyone);
        }
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(failed)?;
        // nothing yet, or a word from the network about an earlier packet
        let Ok((n, from)) = socket.recv_from(&mut packet) else {
            continue;
        };
        let Some(address) = answer(&packet[..n], from.ip()) else {
            continue;
        };
        if !seen.contains(&address) {
            seen.push(address.clone());
            if !each(address) {
                break;
            }
        }
    }
    Ok(())
}

/// "Who is a `_walkman._tcp`?"
fn question() -> Vec<u8> {
    // no id, a plain question, one of them
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in SERVICE.split('.') {
        packet.push(label.len() as u8);
        packet.extend(label.as_bytes());
    }
    packet.push(0);
    packet.extend(PTR.to_be_bytes());
    // the top bit: an answer to this port will do
    packet.extend(0x8001u16.to_be_bytes());
    packet
}

/// Where the player in this answer is, such as `192.168.1.20:8080`. `None` for
/// any other packet, whole or not.
fn answer(packet: &[u8], from: IpAddr) -> Option<String> {
    let mut at = Reader { packet, at: 0 };
    at.u16()?;
    let is_answer = at.u16()? & 0x8000 != 0;
    let questions = at.u16()?;
    let records = u32::from(at.u16()?) + u32::from(at.u16()?) + u32::from(at.u16()?);
    if !is_answer {
        return None;
    }
    for _ in 0..questions {
        at.name()?;
        at.skip(4)?;
    }
    let (mut player, mut port, mut address) = (false, None, None);
    for _ in 0..records {
        let name = at.name()?;
        let kind = at.u16()?;
        at.skip(6)?;
        let length = usize::from(at.u16()?);
        let end = at.at + length;
        let data = packet.get(at.at..end)?;
        match kind {
            PTR if name == SERVICE => player = true,
            SRV if name.ends_with(&format!(".{SERVICE}")) => {
                port = data.get(4..6).map(|p| u16::from_be_bytes([p[0], p[1]]));
            }
            A if length == 4 && address.is_none() => {
                address = Some(IpAddr::from([data[0], data[1], data[2], data[3]]));
            }
            _ => {}
        }
        at.at = end;
    }
    // Without its address in it, the one it came from.
    let address = address.unwrap_or(from);
    player.then(|| match port {
        Some(port) => format!("{address}:{port}"),
        None => address.to_string(),
    })
}

struct Reader<'a> {
    packet: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn skip(&mut self, n: usize) -> Option<()> {
        self.at = self.at.checked_add(n)?;
        (self.at <= self.packet.len()).then_some(())
    }

    fn u16(&mut self) -> Option<u16> {
        let two = self.packet.get(self.at..self.at + 2)?;
        self.at += 2;
        Some(u16::from_be_bytes([two[0], two[1]]))
    }

    /// A name, in small letters. Its end may be one written earlier in the
    /// packet; only ever earlier, so it cannot go round in circles.
    fn name(&mut self) -> Option<String> {
        let mut name = String::new();
        let mut at = self.at;
        let mut after = None;
        let mut before = self.at;
        loop {
            let length = usize::from(*self.packet.get(at)?);
            match length {
                0 => {
                    self.at = after.unwrap_or(at + 1);
                    return Some(name);
                }
                1..=63 => {
                    let label = self.packet.get(at + 1..at + 1 + length)?;
                    if !name.is_empty() {
                        name.push('.');
                    }
                    name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
                    at += 1 + length;
                }
                192.. => {
                    let to = (length & 63) << 8 | usize::from(*self.packet.get(at + 1)?);
                    after.get_or_insert(at + 2);
                    if to >= before {
                        return None;
                    }
                    (at, before) = (to, to);
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::super::stand_in::{Fault, StandIn};
    use super::*;

    /// Where a stand-in answers that has another address now, by its serial.
    pub static MOVED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn name(of: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in of.split('.') {
            out.push(label.len() as u8);
            out.extend(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn record(of: &[u8], kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = of.to_vec();
        out.extend(kind.to_be_bytes());
        out.extend([0x80, 1, 0, 0, 0, 120]);
        out.extend((data.len() as u16).to_be_bytes());
        out.extend(data);
        out
    }

    /// As avahi answers a question from another port: the question again, then
    /// the player with what belongs to it. Names point at earlier ones.
    fn said(port: u16, address: Option<[u8; 4]>) -> Vec<u8> {
        let mut out = question();
        out[2] = 0x84;
        let service = [0xc0, 12];
        let mut own = vec![24];
        own.extend(b"musicOS (walkman-ab12cd)");
        own.extend(service);
        out.extend(record(&service, PTR, &own));
        let mut srv = vec![0, 0, 0, 0];
        srv.extend(port.to_be_bytes());
        srv.extend(name("walkman-ab12cd.local"));
        let mut extra = record(&own, SRV, &srv);
        extra.extend(record(&own, 16, b"\x05api=1\x0dserial=ab12cd"));
        if let Some(address) = address {
            extra.extend(record(&name("walkman-ab12cd.local"), A, &address));
        }
        out.extend(extra);
        out[7] = 1;
        out[11] = 2 + u8::from(address.is_some());
        out
    }

    /// Answers the question as a player would, and gives where to ask it.
    fn announcer(packets: Vec<Vec<u8>>) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let here = socket.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut asked = [0; 500];
            let (n, from) = socket.recv_from(&mut asked).unwrap();
            assert_eq!(asked[..n], question());
            for packet in packets {
                socket.send_to(&packet, from).unwrap();
            }
        });
        here
    }

    fn port_of(player: &StandIn) -> u16 {
        player.address.rsplit_once(':').unwrap().1.parse().unwrap()
    }

    #[test]
    fn an_answer_says_where_the_player_is() {
        let whole = said(8080, Some([192, 168, 1, 20]));
        assert_eq!(answer(&whole, HERE).unwrap(), "192.168.1.20:8080");
        // its address is not in it: where it came from
        assert_eq!(answer(&said(80, None), HERE).unwrap(), "127.0.0.1:80");
        assert_eq!(answer(&question(), HERE), None, "a question is no answer");
        // cut anywhere, it says nothing and does no harm
        for n in 0..whole.len() {
            assert_eq!(answer(&whole[..n], HERE), None, "{n}");
        }
    }

    #[test]
    fn a_name_that_goes_round_in_circles_ends() {
        let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        packet.extend([1, b'a', 0xc0, 12]);
        assert_eq!(answer(&packet, HERE), None);
        packet[12..].copy_from_slice(&[0xc0, 14, 0xc0, 12]);
        assert_eq!(answer(&packet, HERE), None);
    }

    #[test]
    fn players_around_are_found_once() {
        let player = StandIn::new(Fault::None);
        let here = said(port_of(&player), Some([127, 0, 0, 1]));
        let printer = said(port_of(&StandIn::new(Fault::NotMusicOs)), None);
        let everyone = announcer(vec![here.clone(), vec![1, 2], printer, here]);
        let found = around_at(everyone).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].serial, StandIn::SERIAL);
        assert_eq!(found[0].address, player.address);
        assert_eq!(player.asked().len(), 1);
    }

    #[test]
    fn a_player_is_found_at_its_last_address_or_a_new_one() {
        let nobody = UdpSocket::bind("127.0.0.1:0").unwrap();
        let nobody = nobody.local_addr().unwrap();
        let look = Duration::from_secs(5);
        let player = StandIn::new(Fault::None);
        let found = locate_at(StandIn::SERIAL, &player.address, nobody, look).unwrap();
        assert_eq!(found.address, player.address);

        // something else has the old address now
        let other = StandIn::new(Fault::NotMusicOs);
        let everyone = announcer(vec![said(port_of(&player), None)]);
        let found = locate_at(StandIn::SERIAL, &other.address, everyone, look).unwrap();
        assert_eq!(found.address, player.address);
        assert!(!player.saw_token() && !other.saw_token());
    }

    #[test]
    fn another_player_is_not_taken_for_it() {
        let player = StandIn::new(Fault::None);
        let everyone = announcer(vec![said(port_of(&player), None)]);
        let look = Duration::from_secs(5);
        let why = locate_at("ffffff", &player.address, everyone, look)
            .err()
            .unwrap();
        assert_eq!(why.kind, Kind::Away);
        assert!(why.text.contains("ffffff"), "{why}");
    }

    #[test]
    fn tests_do_not_look_around() {
        let started = Instant::now();
        assert!(around().unwrap().is_empty());
        assert!(started.elapsed() < LISTEN);
    }
}
