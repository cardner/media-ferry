//! zune-link: brings up the Zune HD's network link over USB and logs what it asks for.
//!
//! The HD fetches artist pictures from zune.net through the computer, as PPP
//! frames carried by MTP operations 0x922C (to it) and 0x922D (from it). This
//! answers as that network: PPP, DNS (every name is this computer) and enough
//! TCP to read each HTTP request, which gets a 404 unless --picture has it. Nothing reaches the
//! internet and nothing in the library changes.
//!
//! Never sent: 0x9227 (writes Wi-Fi settings) and 0x9230(2) (one reference
//! calls it "end", another "clear wireless pairing").
//!
//! The operations and their order come from XuneSyncLibrary (LGPL-2.1).

use squirt_mtp::container::op;
use squirt_mtp::dataset::Reader;
use squirt_mtp::devices::{find_zunes, ZuneModel};
use squirt_mtp::mtpz::{self, MtpzKeys};
use squirt_mtp::transport::{Transport, TransportError};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const HOST: [u8; 4] = [192, 168, 55, 100];
const DEVICE: [u8; 4] = [192, 168, 55, 101];
const LCP: u16 = 0xC021;
const IPCP: u16 = 0x8021;
const IPV4: u16 = 0x0021;

// ---- PPP framing (RFC 1662) ----

fn fcs(data: &[u8]) -> u16 {
    let mut f = 0xFFFFu16;
    for &b in data {
        f ^= b as u16;
        for _ in 0..8 {
            f = if f & 1 != 0 { (f >> 1) ^ 0x8408 } else { f >> 1 };
        }
    }
    f
}

fn frame(proto: u16, payload: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    if proto == LCP {
        d.extend([0xFF, 0x03]);
    }
    if proto > 0xFF {
        d.push((proto >> 8) as u8);
    }
    d.push(proto as u8);
    d.extend(payload);
    let f = !fcs(&d);
    d.extend(f.to_le_bytes());
    let mut out = vec![0x7E];
    for b in d {
        // LCP goes out before the control-character map is agreed
        if b == 0x7D || b == 0x7E || (proto == LCP && b < 0x20) {
            out.extend([0x7D, b ^ 0x20]);
        } else {
            out.push(b);
        }
    }
    out.push(0x7E);
    out
}

/// Takes whole frames out of `buf`, leaving an unfinished one. Bad checksums are dropped.
fn unframe(buf: &mut Vec<u8>) -> Vec<(u16, Vec<u8>)> {
    let Some(end) = buf.iter().rposition(|&b| b == 0x7E) else {
        return Vec::new();
    };
    let rest = buf.split_off(end);
    let whole = std::mem::replace(buf, rest);
    let mut out = Vec::new();
    for raw in whole.split(|&b| b == 0x7E).filter(|r| !r.is_empty()) {
        let mut d = Vec::new();
        let mut it = raw.iter();
        while let Some(&b) = it.next() {
            d.push(if b == 0x7D { it.next().map_or(0, |n| n ^ 0x20) } else { b });
        }
        if d.len() < 4 || fcs(&d) != 0xF0B8 {
            println!("  (dropped {} bytes: bad frame)", raw.len());
            continue;
        }
        d.truncate(d.len() - 2);
        let mut at = if d.starts_with(&[0xFF, 0x03]) { 2 } else { 0 };
        let mut proto = d.get(at).copied().unwrap_or(0) as u16;
        at += 1;
        if proto & 1 == 0 {
            proto = proto << 8 | d.get(at).copied().unwrap_or(0) as u16;
            at += 1;
        }
        out.push((proto, d.get(at..).unwrap_or_default().to_vec()));
    }
    out
}

/// A PPP control packet: code, id, length, data.
fn control(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let mut p = vec![code, id];
    p.extend((data.len() as u16 + 4).to_be_bytes());
    p.extend(data);
    p
}

fn options(d: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 2 <= d.len() {
        let n = d[at + 1] as usize;
        if n < 2 || at + n > d.len() {
            break;
        }
        out.push((d[at], d[at + 2..at + n].to_vec()));
        at += n;
    }
    out
}

fn join(opts: &[(u8, Vec<u8>)]) -> Vec<u8> {
    opts.iter()
        .flat_map(|(t, v)| [vec![*t, v.len() as u8 + 2], v.clone()].concat())
        .collect()
}

// ---- IP ----

fn sum(parts: &[&[u8]]) -> u16 {
    let all = parts.concat();
    let mut s: u32 = all
        .chunks(2)
        .map(|c| (c[0] as u32) << 8 | c.get(1).copied().unwrap_or(0) as u32)
        .sum();
    while s > 0xFFFF {
        s = (s & 0xFFFF) + (s >> 16);
    }
    !(s as u16)
}

fn ip(proto: u8, src: [u8; 4], dst: [u8; 4], body: &[u8]) -> Vec<u8> {
    let mut h = vec![0x45, 0];
    h.extend((body.len() as u16 + 20).to_be_bytes());
    h.extend([0, 1, 0x40, 0, 64, proto, 0, 0]);
    h.extend(src);
    h.extend(dst);
    let c = sum(&[&h]);
    h[10..12].copy_from_slice(&c.to_be_bytes());
    h.extend(body);
    h
}

/// The name asked for, and an answer that says it is this computer.
fn dns(q: &[u8]) -> Option<(String, u16, Vec<u8>)> {
    let mut at = 12;
    let mut name = Vec::new();
    loop {
        let n = *q.get(at)? as usize;
        at += 1;
        if n == 0 {
            break;
        }
        name.push(String::from_utf8_lossy(q.get(at..at + n)?).into_owned());
        at += n;
    }
    let kind = u16::from_be_bytes(q.get(at..at + 2)?.try_into().ok()?);
    let question = q.get(12..at + 4)?;
    let answers = u8::from(kind == 1);
    let mut r = q[..2].to_vec();
    r.extend([0x81, 0x80, 0, 1, 0, answers, 0, 0, 0, 0]);
    r.extend(question);
    if answers == 1 {
        r.extend([0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        r.extend(HOST);
    }
    Some((name.join("."), kind, r))
}

#[derive(Default)]
struct Conn {
    next_in: u32,
    next_out: u32,
    data: Vec<u8>,
    answered: bool,
    /// The response, how much of it was sent and how much the Zune has confirmed.
    out: Vec<u8>,
    sent: usize,
    acked: usize,
    closed: bool,
}

/// Most bytes in one segment, and in flight at once.
const SEGMENT: usize = 1400;
const IN_FLIGHT: usize = 4 * SEGMENT;

/// The answer to one page: for artists we have a picture for, their page, the
/// list of their pictures and the picture itself; 404 for everything else.
/// The page layouts follow ZuneArtistImages.
fn response(request: &str, pictures: &[(String, Vec<u8>)]) -> Vec<u8> {
    let url = request.split(' ').nth(1).unwrap_or("").to_lowercase();
    let path = url.split('?').next().unwrap_or("").trim_end_matches('/');
    let ok = |kind: &str, body: &[u8]| {
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: max-age=86400\r\nExpires: Sun, 19 Apr 2071 10:00:00 GMT\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend(body);
        r
    };
    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>";
    const NS: &str = "xmlns:a=\"http://www.w3.org/2005/Atom\" xmlns:os=\"http://a9.com/-/spec/opensearch/1.1/\" xmlns=\"http://schemas.zune.net/catalog/music/2007/10\"";
    const DATE: &str = "<a:updated>1900-01-01T00:00:00.000000Z</a:updated>";
    const BY: &str = "<a:author><a:name>Microsoft Corporation</a:name></a:author>";
    for (id, jpeg) in pictures {
        let artist = format!("/v3.0/en-us/music/artist/{id}");
        if path == format!("{artist}/devicebackgroundimage") || path == format!("/v3.0/en-us/image/{id}") {
            return ok("image/jpeg", jpeg);
        }
        if path == artist {
            let x = format!("{HEAD}<a:entry {NS}><a:link rel=\"self\" type=\"application/atom+xml\" href=\"/v3.0/en-US/music/artist/{id}\" />{DATE}<a:title type=\"text\">Artist</a:title><a:id>urn:uuid:{id}</a:id><sortName>Artist</sortName><playRank>0</playRank><playCount>0</playCount><favoriteCount>0</favoriteCount><sendCount>0</sendCount><isDisabled>False</isDisabled><startDate>1900-01-01T00:00:00Z</startDate><image><id>urn:uuid:{id}</id></image>{BY}</a:entry>");
            return ok("application/xml", x.as_bytes());
        }
        if path == format!("/v3.0/model/artist/{id}") {
            // what this page should hold isn't known: an empty list
            let x = format!("{HEAD}<a:feed {NS}>{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>urn:uuid:{id}</a:id>{BY}</a:feed>");
            return ok("application/xml", x.as_bytes());
        }
        if path == format!("{artist}/images") {
            let x = format!("{HEAD}<a:feed {NS}><a:link rel=\"self\" type=\"application/atom+xml\" href=\"/v3.0/en-US/music/artist/{id}/images\" />{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>tag:catalog.zune.net,1900-01-01:/music/artist/{id}/images</a:id><a:entry>{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>urn:uuid:{id}</a:id><instances><imageInstance><id>urn:uuid:{id}</id><url>http://image.catalog.zune.net/v3.0/en-US/image/{id}</url><format>jpg</format><width>480</width><height>270</height></imageInstance></instances></a:entry>{BY}</a:feed>");
            return ok("application/xml", x.as_bytes());
        }
    }
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
}


struct Net {
    start: Instant,
    buf: Vec<u8>,
    conns: HashMap<(u16, [u8; 4], u16), Conn>,
    asked: Vec<String>,
    up: bool,
    lcp_sent: bool,
    ipcp_sent: bool,
    /// Artist ids and the JPEG to give for each one's background.
    pictures: Vec<(String, Vec<u8>)>,
}

impl Net {
    fn log(&self, s: impl AsRef<str>) {
        println!("  {:6.2}s {}", self.start.elapsed().as_secs_f64(), s.as_ref());
    }

    /// Frames to send back for bytes from the device.
    fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.buf.extend(bytes);
        let mut out = Vec::new();
        for (proto, p) in unframe(&mut self.buf) {
            match proto {
                IPV4 => out.extend(self.on_ip(&p).into_iter().flat_map(|r| frame(IPV4, &r))),
                _ if p.len() >= 4 => out.extend(self.on_control(proto, &p)),
                _ => self.log(format!("protocol {proto:#06x}: {} bytes", p.len())),
            }
        }
        out
    }

    fn on_control(&mut self, proto: u16, p: &[u8]) -> Vec<u8> {
        let (code, id) = (p[0], p[1]);
        let opts = options(&p[4..]);
        let shown: Vec<String> = opts.iter().map(|(t, v)| format!("{t}={v:02x?}")).collect();
        self.log(format!("{proto:#06x} code {code} id {id} {}", shown.join(" ")));
        let mut out = Vec::new();
        match (proto, code) {
            (LCP, 1) => {
                out.extend(frame(LCP, &control(2, id, &p[4..])));
                if !self.lcp_sent {
                    self.lcp_sent = true;
                    // no escaped control characters, short protocol and address fields
                    let ours = [2, 6, 0, 0, 0, 0, 7, 2, 8, 2];
                    out.extend(frame(LCP, &control(1, 1, &ours)));
                }
            }
            (LCP, 5) => out.extend(frame(LCP, &control(6, id, &[]))),
            (LCP, 9) => out.extend(frame(LCP, &control(10, id, &[0; 4]))),
            (IPCP, 1) => {
                let (known, unknown): (Vec<_>, Vec<_>) = opts
                    .into_iter()
                    .partition(|(t, v)| matches!(t, 3 | 129 | 131) && v.len() == 4);
                let want: Vec<_> = known
                    .iter()
                    .map(|(t, _)| (*t, if *t == 3 { DEVICE } else { HOST }.to_vec()))
                    .collect();
                let unset = known.iter().any(|(_, v)| v == &[0; 4]);
                let (code, reply) = if !unknown.is_empty() {
                    (4, join(&unknown)) // reject
                } else if unset {
                    (3, join(&want)) // use these instead
                } else {
                    (2, p[4..].to_vec()) // agreed
                };
                if !self.ipcp_sent {
                    self.ipcp_sent = true;
                    let ours = join(&[(3, HOST.to_vec())]);
                    out.extend(frame(IPCP, &control(1, 1, &ours)));
                }
                out.extend(frame(IPCP, &control(code, id, &reply)));
            }
            (IPCP, 2) => {
                self.up = true;
                self.log("link is up");
            }
            // compression and anything else: turn every option down
            (_, 1) => out.extend(frame(proto, &control(4, id, &p[4..]))),
            _ => {}
        }
        out
    }

    fn on_ip(&mut self, p: &[u8]) -> Vec<Vec<u8>> {
        let head = (p.first().copied().unwrap_or(0) & 15) as usize * 4;
        if p.len() < 20 || head < 20 || p.len() < head {
            return Vec::new();
        }
        let total = (u16::from_be_bytes([p[2], p[3]]) as usize).clamp(head, p.len());
        let src: [u8; 4] = p[12..16].try_into().unwrap();
        let dst: [u8; 4] = p[16..20].try_into().unwrap();
        let body = &p[head..total];
        match p[9] {
            17 if body.len() >= 8 => self.on_udp(src, dst, body).into_iter().collect(),
            6 if body.len() >= 20 => self.on_tcp(src, dst, body),
            n => {
                self.log(format!("IP protocol {n} to {dst:?}, {} bytes", body.len()));
                Vec::new()
            }
        }
    }

    fn on_udp(&mut self, src: [u8; 4], dst: [u8; 4], b: &[u8]) -> Option<Vec<u8>> {
        let port = u16::from_be_bytes([b[2], b[3]]);
        if port != 53 {
            self.log(format!("UDP to {dst:?}:{port}, {} bytes", b.len() - 8));
            return None;
        }
        let (name, kind, answer) = dns(&b[8..])?;
        self.log(format!("DNS {name} (type {kind})"));
        self.asked.push(format!("DNS {name}"));
        let mut u = vec![0, 53, b[0], b[1]];
        u.extend((answer.len() as u16 + 8).to_be_bytes());
        u.extend([0, 0]); // no checksum
        u.extend(answer);
        Some(ip(17, dst, src, &u))
    }

    fn on_tcp(&mut self, src: [u8; 4], dst: [u8; 4], b: &[u8]) -> Vec<Vec<u8>> {
        let sport = u16::from_be_bytes([b[0], b[1]]);
        let dport = u16::from_be_bytes([b[2], b[3]]);
        let seq = u32::from_be_bytes(b[4..8].try_into().unwrap());
        let flags = b[13];
        let data = b.get((b[12] >> 4) as usize * 4..).unwrap_or_default();
        let key = (sport, dst, dport);
        let reply = |flags: u8, seq: u32, ack: u32, opts: &[u8], data: &[u8]| {
            let mut t = Vec::new();
            t.extend(dport.to_be_bytes());
            t.extend(sport.to_be_bytes());
            t.extend(seq.to_be_bytes());
            t.extend(ack.to_be_bytes());
            t.extend([(((20 + opts.len()) / 4) << 4) as u8, flags]);
            t.extend(16384u16.to_be_bytes());
            t.extend([0; 4]);
            t.extend(opts);
            t.extend(data);
            let len = (t.len() as u16).to_be_bytes();
            let c = sum(&[&dst, &src, &[0, 6], &len, &t]);
            t[16..18].copy_from_slice(&c.to_be_bytes());
            ip(6, dst, src, &t)
        };
        if flags & 4 != 0 {
            self.conns.remove(&key);
            return Vec::new();
        }
        if flags & 2 != 0 {
            self.log(format!("TCP connect to {dst:?}:{dport}"));
            if dport == 443 {
                // no TLS here: refuse, so the Zune moves on
                return vec![reply(0x14, 0, seq.wrapping_add(1), &[], &[])];
            }
            let c = Conn { next_in: seq.wrapping_add(1), next_out: 1001, ..Default::default() };
            let r = reply(0x12, 1000, c.next_in, &[2, 4, 5, 0xB4], &[]);
            self.conns.insert(key, c);
            return vec![r];
        }
        let Some(mut c) = self.conns.remove(&key) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if seq == c.next_in {
            c.data.extend(data);
            c.next_in = c.next_in.wrapping_add(data.len() as u32 + (flags & 1) as u32);
        }
        if !data.is_empty() || flags & 1 != 0 {
            let seq = c.next_out.wrapping_add(c.sent as u32 + c.closed as u32);
            out.push(reply(0x10, seq, c.next_in, &[], &[]));
        }
        if !c.answered && c.data.windows(4).any(|w| w == b"\r\n\r\n") {
            c.answered = true;
            let text = String::from_utf8_lossy(&c.data).into_owned();
            for l in text.lines().take_while(|l| !l.is_empty()) {
                self.log(format!("HTTP | {l}"));
            }
            let host = text
                .lines()
                .find_map(|l| l.strip_prefix("Host:"))
                .unwrap_or("")
                .trim();
            self.asked.push(format!("{} (host {host})", text.lines().next().unwrap_or("")));
            c.out = response(&text, &self.pictures);
        } else if !c.answered && !data.is_empty() && dport != 80 {
            self.log(format!("TCP data to port {dport}: {:02x?}", &data[..data.len().min(64)]));
        }
        if c.answered && !c.closed {
            // send on as the Zune confirms what it has, within its window
            let window = u16::from_be_bytes([b[14], b[15]]) as usize;
            let ack = u32::from_be_bytes(b[8..12].try_into().unwrap()).wrapping_sub(c.next_out) as usize;
            if flags & 0x10 != 0 && ack <= c.sent {
                c.acked = c.acked.max(ack);
            }
            while c.sent < c.out.len() {
                let room = window.min(IN_FLIGHT).saturating_sub(c.sent - c.acked);
                let n = room.min(SEGMENT).min(c.out.len() - c.sent);
                if n == 0 {
                    break;
                }
                let seq = c.next_out.wrapping_add(c.sent as u32);
                let last = c.sent + n == c.out.len();
                let part = &c.out[c.sent..c.sent + n];
                out.push(reply(if last { 0x19 } else { 0x18 }, seq, c.next_in, &[], part));
                c.sent += n;
                c.closed = last;
            }
            if c.closed && c.out.len() > SEGMENT {
                let what = if c.out.windows(10).take(300).any(|w| w == b"image/jpeg") { "the picture" } else { "a page" };
                self.log(format!("sent {what} ({} bytes)", c.out.len()));
            }
        }
        self.conns.insert(key, c);
        out
    }
}

// ---- the device ----

fn describe(e: &TransportError) -> String {
    match e {
        TransportError::Response(c) => format!("response {c:#06x}"),
        other => other.to_string(),
    }
}

fn send(t: &mut Transport, code: u16, params: &[u32], data: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let r = t.transact(code, params, data).map_err(|e| format!("{code:#06x}: {}", describe(&e)));
    match &r {
        Ok(r) => println!("  {code:#06x}{params:?} OK, {} bytes back", r.data.as_ref().map_or(0, Vec::len)),
        Err(e) => println!("  {e}"),
    }
    r.map(|r| r.data.unwrap_or_default())
}

/// Registers a track for lookup, as Xune does around sending one.
fn register(t: &mut Transport, title: &str) -> Result<(), String> {
    let mut d = vec![0u8; 530];
    d[8] = 100;
    d[16] = 1;
    for (i, u) in title.encode_utf16().take(250).enumerate() {
        d[20 + i * 2..22 + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    send(t, 0x922A, &[], Some(&d))?;
    Ok(())
}

fn link(t: &mut Transport, more: bool, tracks: &[String], pictures: Vec<(String, Vec<u8>)>, listen: Duration, live: Option<(Vec<u8>, [u8; 16])>) -> Result<Net, String> {
    for title in tracks {
        register(t, title)?;
    }
    if more {
        send(t, 0x9217, &[1], None)?;
        send(t, 0x9218, &[0, 0, 5000], None)?;
        send(t, 0x9217, &[1], None)?;
        send(t, 0x9219, &[0, 0, 5000], None)?;
    }
    let state = send(t, 0x922F, &[], None)?;
    println!("  network state: {:02x?}", &state[..state.len().min(16)]);
    let mut open = vec![0u8; 260];
    open[..4].copy_from_slice(&[0x02, 0x52, 0xC0, 0x00]);
    send(t, 0x922B, &[3, 1, 0], Some(&open))?;
    send(t, 0x9230, &[1], None)?;

    let mut net = Net {
        start: Instant::now(),
        buf: Vec::new(),
        conns: HashMap::new(),
        asked: Vec::new(),
        up: false,
        lcp_sent: false,
        ipcp_sent: false,
        pictures,
    };
    let mut greeted = false;
    let mut last = (0, Instant::now());
    let mut checked = Instant::now();
    let mut state = Vec::new();
    let mut finished: Option<Instant> = None;
    // seconds to stay after it says it is done
    let linger = std::env::var("LINGER").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    let linger = Duration::from_secs(linger);
    let mut step = 0;
    let mut stepped = Instant::now();
    while net.start.elapsed() < listen {
        if let Some((mp3, id)) = &live {
            if net.up && stepped.elapsed() > Duration::from_secs(9) {
                net.log(format!("--- live step {step}"));
                if !live_step(t, step, mp3, id)? {
                    break;
                }
                step += 1;
                stepped = Instant::now();
            }
        }
        // ask how it is getting on every 2 s; 100% (state 4, 3) for 5 s is done
        if net.up && checked.elapsed() > Duration::from_secs(2) {
            checked = Instant::now();
            let s = t.transact(0x922F, &[], None).ok().and_then(|r| r.data).unwrap_or_default();
            let s: Vec<u8> = s.iter().take(16).step_by(4).copied().collect();
            if s != state {
                net.log(format!("network state {s:?}"));
                state = s;
                finished = (state[..] == [1, 100, 4, 3]).then(Instant::now);
            }
        }
        if live.is_none() && finished.is_some_and(|f| f.elapsed() > linger) {
            break;
        }
        // it has asked and gone quiet: done
        if net.asked.len() != last.0 {
            last = (net.asked.len(), Instant::now());
        }
        if live.is_none() && net.asked.iter().any(|a| a.contains("HTTP/")) && last.1.elapsed() > linger.max(Duration::from_secs(10)) {
            break;
        }
        if !net.up && net.start.elapsed() > Duration::from_secs(12) {
            net.log("no link after 12 s: giving up");
            break;
        }
        let got = t
            .transact(0x922D, &[3, 3], None)
            .map_err(|e| format!("0x922d: {}", describe(&e)))?
            .data
            .unwrap_or_default();
        let answer = if got.is_empty() {
            Vec::new()
        } else if got == b"CLIENT" {
            if !greeted {
                net.log("the Zune says CLIENT");
            }
            greeted = true;
            b"CLIENTSERVER".to_vec()
        } else {
            net.receive(&got)
        };
        if !answer.is_empty() {
            t.transact(0x922C, &[3, 3], Some(&answer))
                .map_err(|e| format!("0x922c: {}", describe(&e)))?;
        } else if got.is_empty() {
            std::thread::sleep(Duration::from_millis(16));
        }
    }
    let state = send(t, 0x922F, &[], None)?;
    println!("  network state: {:02x?}", &state[..state.len().min(16)]);
    if net.lcp_sent {
        let bye = frame(LCP, &control(5, 9, &[]));
        let _ = t.transact(0x922C, &[3, 3], Some(&bye));
    }
    Ok(net)
}

/// Reads the id (0xDA97) on artist objects, and whether it can be set. Changes nothing.
fn artist_ids(t: &mut Transport) -> Result<(), String> {
    let d = send(t, 0x9802, &[0xDA97, 0xB218], None)?;
    println!("  0xDA97 type {:02x?}, {}", d.get(2..4), match d.get(4) {
        Some(1) => "can be set",
        Some(0) => "read-only once made",
        _ => "?",
    });
    for (prop, format) in [(0xDAB9, 0x3009), (0xDAB9, 0xBA03), (0xDABB, 0x3009), (0xDAB9, 0xB903)] {
        if let Ok(d) = send(t, 0x9802, &[prop, format], None) {
            println!("  {prop:#x} on {format:#x}: {}", if d.get(4) == Some(&1) { "can be set" } else { "read-only" });
        }
    }
    let l = send(t, op::GET_OBJECT_PROP_LIST, &[0xFFFF_FFFF, 0xB218, 0xDC44, 0, 0], None)?;
    let mut r = Reader::new(&l);
    for _ in 0..r.u32().unwrap_or(0) {
        let (Ok(h), Ok(_), Ok(n)) = (r.u32(), r.u32(), r.string()) else { break };
        println!("  artist {h:#010x} {n}");
    }
    let l = send(t, op::GET_OBJECT_PROP_LIST, &[0xFFFF_FFFF, 0xB218, 0xDA97, 0, 0], None)?;
    // count, then handle u32, property u16, type u16, id 16 bytes each
    let rows: Vec<&[u8]> = l.get(4..).unwrap_or_default().chunks_exact(24).collect();
    let set = rows.iter().filter(|r| r[8..].iter().any(|&b| b != 0)).count();
    println!("  {} artist objects, {set} with an id", rows.len());
    // the Zune's own database: does it hold each id too?
    let db = send(t, 0x9217, &[1], None)?;
    for id in rows.iter().map(|r| &r[8..]).filter(|i| i.iter().any(|&b| b != 0)) {
        let n = db.windows(16).filter(|w| w == &id).count();
        println!("  id {id:02x?}: {n} time(s) in the database ({} bytes)", db.len());
    }
    Ok(())
}

/// A UUID as the Zune stores it: the first three groups little-endian.
fn guid(text: &str) -> Option<[u8; 16]> {
    let hex: Vec<u8> = text.bytes().filter(|b| *b != b'-').collect();
    if hex.len() != 32 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut g = [0u8; 16];
    for (i, pair) in hex.chunks(2).enumerate() {
        g[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    g[..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    Some(g)
}

/// Sets the id of the one artist object with this name (any case), and reads it back.
/// Changes nothing when no object or several match.
fn set_artist_id(t: &mut Transport, name: &str, id: &[u8; 16]) -> Result<(), String> {
    let l = send(t, op::GET_OBJECT_PROP_LIST, &[0xFFFF_FFFF, 0xB218, 0xDC44, 0, 0], None)?;
    let mut r = Reader::new(&l);
    let short = |_| "artist names were cut short".to_string();
    let mut found = Vec::new();
    for _ in 0..r.u32().map_err(short)? {
        let handle = r.u32().map_err(short)?;
        r.u32().map_err(short)?; // property and type
        let n = r.string().map_err(short)?;
        if n.to_lowercase() == name.to_lowercase() {
            found.push((handle, n));
        }
    }
    let [(handle, shown)] = &found[..] else {
        return Err(format!("{} artist objects match {name:?}: nothing changed: {found:x?}", found.len()));
    };
    let old = send(t, op::GET_OBJECT_PROP_VALUE, &[*handle, 0xDA97], None)?;
    println!("  {shown:?} ({handle:#010x}) id was {old:02x?}");
    send(t, op::SET_OBJECT_PROP_VALUE, &[*handle, 0xDA97], Some(id))?;
    let now = send(t, op::GET_OBJECT_PROP_VALUE, &[*handle, 0xDA97], None)?;
    println!("  id is now {now:02x?}");
    if now == id { Ok(()) } else { Err("the id read back is not the one sent".into()) }
}

/// Makes an artist object that has its id from the start, as the Zune software does.
fn make_artist(t: &mut Transport, name: &str, id: &[u8; 16]) -> Result<(), String> {
    let names = send(t, op::GET_OBJECT_PROP_LIST, &[0xFFFF_FFFF, 0xB218, 0xDC44, 0, 0], None)?;
    let wanted: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    if names.windows(wanted.len()).any(|w| w == wanted) {
        return Err(format!("{name:?} is on the Zune already: nothing changed"));
    }
    let any = names.get(4..8).ok_or("no artist object to find the folder by")?;
    let any = u32::from_le_bytes(any.try_into().unwrap());
    let dir = send(t, op::GET_OBJECT_PROP_VALUE, &[any, 0xDC0B], None)?;
    let dir = u32::from_le_bytes(dir.try_into().map_err(|_| "odd parent")?);
    let store = send(t, op::GET_STORAGE_IDS, &[], None)?;
    let store = u32::from_le_bytes(store.get(4..8).ok_or("no storage")?.try_into().unwrap());
    let mut d = 4u32.to_le_bytes().to_vec();
    for (prop, kind, value) in [
        (0xDAB0u16, 2u16, vec![0]),
        (0xDC07, 0xFFFF, text(&format!("{name}.art"))),
        (0xDA97, 0x000A, id.to_vec()),
        (0xDC44, 0xFFFF, text(name)),
    ] {
        d.extend(0u32.to_le_bytes());
        d.extend(prop.to_le_bytes());
        d.extend(kind.to_le_bytes());
        d.extend(value);
    }
    send(t, op::SEND_OBJECT_PROP_LIST, &[store, dir, 0xB218, 0, 0], Some(&d))?;
    send(t, op::SEND_OBJECT, &[], Some(&[]))?;
    Ok(())
}

fn text(s: &str) -> Vec<u8> {
    let mut v = vec![s.encode_utf16().count() as u8 + 1];
    v.extend(s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    v
}

fn value_u32(t: &mut Transport, handle: u32, prop: u32) -> Result<u32, String> {
    let d = send(t, op::GET_OBJECT_PROP_VALUE, &[handle, prop], None)?;
    Ok(u32::from_le_bytes(d.get(..4).ok_or("short value")?.try_into().unwrap()))
}

/// Adds an MP3 beside the write test's track ("media-ferry test"), while the link is up.
/// `write_test_2_remove` takes both off again.
fn add_live(t: &mut Transport, title: &str, mp3: &[u8]) -> Result<(), String> {
    const TEST: &str = "media-ferry test";
    let l = send(t, op::GET_OBJECT_PROP_LIST, &[0xFFFF_FFFF, 0x3009, 0xDC9A, 0, 0], None)?;
    let mut r = Reader::new(&l);
    let short = |_| "album names were cut short".to_string();
    let mut beside = None;
    for _ in 0..r.u32().map_err(short)? {
        let handle = r.u32().map_err(short)?;
        r.u32().map_err(short)?;
        if r.string().map_err(short)? == TEST {
            beside = Some(handle);
        }
    }
    let beside = beside.ok_or("run write_test_1_add first")?;
    let dir = value_u32(t, beside, 0xDC0B)?;
    let artist = value_u32(t, beside, 0xDAB9)?;
    let album = value_u32(t, beside, 0xDABB)?;
    let store = send(t, op::GET_STORAGE_IDS, &[], None)?;
    let store = u32::from_le_bytes(store.get(4..8).ok_or("no storage")?.try_into().unwrap());
    let props = [
        (0xDC07u16, 0xFFFFu16, text(&format!("{title}.mp3"))),
        (0xDC44, 0xFFFF, text(title)),
        (0xDC46, 0xFFFF, text(TEST)),
        (0xDC9A, 0xFFFF, text(TEST)),
        (0xDC9B, 0xFFFF, text(TEST)),
        (0xDC89, 6, 6000u32.to_le_bytes().to_vec()),
        (0xDC8B, 4, 2u16.to_le_bytes().to_vec()),
        (0xDAB9, 6, artist.to_le_bytes().to_vec()),
        (0xDABB, 6, album.to_le_bytes().to_vec()),
    ];
    let mut d = (props.len() as u32).to_le_bytes().to_vec();
    for (prop, kind, value) in props {
        d.extend(0u32.to_le_bytes());
        d.extend(prop.to_le_bytes());
        d.extend(kind.to_le_bytes());
        d.extend(value);
    }
    let made = t
        .transact(op::SEND_OBJECT_PROP_LIST, &[store, dir, 0x3009, 0, mp3.len() as u32], Some(&d))
        .map_err(|e| describe(&e))?;
    let handle = *made.params.get(2).ok_or("no handle")?;
    send(t, op::SEND_OBJECT, &[], Some(mp3))?;
    let mut refs = send(t, 0x9810, &[album], None)?;
    let n = u32::from_le_bytes(refs.get(..4).ok_or("short references")?.try_into().unwrap()) + 1;
    refs[..4].copy_from_slice(&n.to_le_bytes());
    refs.extend(handle.to_le_bytes());
    send(t, 0x9811, &[album], Some(&refs))?;
    Ok(())
}

/// What `--live` does with the link up, one step each time the Zune goes quiet.
fn live_step(t: &mut Transport, step: usize, mp3: &[u8], id: &[u8; 16]) -> Result<bool, String> {
    match step {
        0 => set_artist_id(t, "media-ferry test", id)?,
        1 => register(t, "Emma")?,
        2 => {
            register(t, "Live One")?;
            add_live(t, "Live One", mp3)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // tracks to register can come before any other option
    let mut tracks = Vec::new();
    while args.first().is_some_and(|a| a == "--track") && args.len() > 1 {
        tracks.push(args.remove(1));
        args.remove(0);
    }
    let make = args.first().is_some_and(|a| a == "--make-artist");
    let mut live = None;
    if args.first().is_some_and(|a| a == "--live") && args.len() > 2 {
        let id = guid(&args[2]).ok_or("not a UUID")?;
        live = Some((std::fs::read(&args[1]).map_err(|e| e.to_string())?, id));
        args.drain(..3);
    }
    let set = match &args[..] {
        [flag, name, id] if flag == "--set-id" || make => Some((name.clone(), guid(id).ok_or("not a UUID")?)),
        _ => None,
    };
    let mut pictures = Vec::new();
    if args.first().is_some_and(|a| a == "--picture") {
        for pair in args[1..].chunks(2) {
            let [id, file] = pair else {
                return Err("--picture needs a UUID and a JPEG for each artist".into());
            };
            guid(id).ok_or("not a UUID")?;
            let jpeg = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            if !jpeg.starts_with(&[0xFF, 0xD8]) {
                return Err(format!("{file} is not a JPEG"));
            }
            pictures.push((id.to_lowercase(), jpeg));
        }
    }
    let reboot = args.iter().any(|a| a == "--reboot");
    if !reboot && set.is_none() && pictures.is_empty() && args.iter().any(|a| a != "--more" && a != "--ids") {
        return Err("usage: zune-link [--track TITLE]... [--more | --picture UUID JPEG... | --ids | --reboot | --set-id ARTIST UUID | --make-artist NAME UUID]\n  --more  also send 0x9217, 0x9218, 0x9219\n  --track  as --more, and register this track (0x922A) for lookup first\n  --picture  give this JPEG (480 wide) as that artist's background\n  --ids   only read the ids on artist objects\n  --set-id  set the id of one artist object (all zeros clears it)".into());
    }
    let keys = MtpzKeys::load(&MtpzKeys::default_path().ok_or("no home folder")?).map_err(|e| e.to_string())?;
    let z = find_zunes()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|z| z.model == ZuneModel::Hd)
        .ok_or("no Zune HD on USB")?;
    let mut t = Transport::open(&z.info).map_err(|e| describe(&e))?;
    t.open_session(1).map_err(|e| describe(&e))?;
    if args.iter().any(|a| a == "--ids") {
        let r = artist_ids(&mut t);
        let _ = send(&mut t, op::CLOSE_SESSION, &[], None);
        return r;
    }
    if reboot {
        // it may go before it answers
        let _ = send(&mut t, 0x9204, &[], None);
        return Ok(());
    }
    let result = send(&mut t, op::GET_STORAGE_IDS, &[], None).and_then(|_| {
        mtpz::authenticate(&mut t, &keys).map_err(|e| e.to_string())?;
        println!("  handshake OK");
        let r = match &set {
            Some((name, id)) if make => make_artist(&mut t, name, id).map(|()| None),
            Some((name, id)) => set_artist_id(&mut t, name, id).map(|()| None),
            None => link(&mut t, !tracks.is_empty() || args.iter().any(|a| a == "--more"), &tracks, pictures, Duration::from_secs(90), live).map(Some),
        };
        let _ = send(&mut t, 0x9215, &[], None);
        let _ = send(&mut t, op::END_TRUSTED_APP_SESSION, &[], None);
        r
    });
    let _ = send(&mut t, op::CLOSE_SESSION, &[], None);
    let Some(net) = result? else {
        return Ok(());
    };
    println!("\nlink {}; it asked for:", if net.up { "came up" } else { "did NOT come up" });
    for a in &net.asked {
        println!("  {a}");
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The LCP answer Windows sends, from XuneSyncLibrary's capture.
    #[test]
    fn frames_match_the_windows_capture() {
        let ours = [2, 6, 0, 0, 0, 0, 7, 2, 8, 2];
        let f = frame(LCP, &control(1, 1, &ours));
        assert_eq!(f[f.len() - 3..], [0x70, 0x34, 0x7E]);
        assert_eq!(unframe(&mut f.clone()), [(LCP, control(1, 1, &ours))]);
        let ack = frame(LCP, &control(2, 0, &ours));
        assert_eq!(ack[ack.len() - 3..], [0xE3, 0xB2, 0x7E]);
    }

    #[test]
    fn a_uuid_is_stored_as_a_guid() {
        let g = guid("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        assert_eq!(hex(&g), "33221100554477668899aabbccddeeff");
        assert!(guid("0011").is_none());
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn a_split_frame_waits_for_the_rest() {
        let f = frame(IPV4, &[0x7E, 0x7D, 1, 2]);
        let mut buf = f[..4].to_vec();
        assert!(unframe(&mut buf).is_empty());
        buf.extend(&f[4..]);
        assert_eq!(unframe(&mut buf), [(IPV4, vec![0x7E, 0x7D, 1, 2])]);
    }

    /// The Zune's side of one picture request: every byte arrives in order, never
    /// more than its window ahead of what it confirmed.
    #[test]
    fn a_picture_arrives_whole_within_the_window() {
        let jpeg: Vec<u8> = (0..60_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let id = "0743b15a-3c32-48c8-ad58-cb325350befa";
        for window in [1000usize, 3000, 32768] {
            let mut n = Net {
                start: Instant::now(), buf: Vec::new(), conns: HashMap::new(), asked: Vec::new(),
                up: true, lcp_sent: true, ipcp_sent: true, pictures: vec![("other".into(), Vec::new()), (id.into(), jpeg.clone())],
            };
            let seg = |seq: u32, ack: u32, flags: u8, data: &[u8]| {
                let mut t = vec![4, 0, 0, 80];
                t.extend(seq.to_be_bytes());
                t.extend(ack.to_be_bytes());
                t.extend([0x50, flags]);
                t.extend((window as u16).to_be_bytes());
                t.extend([0; 4]);
                t.extend(data);
                ip(6, DEVICE, HOST, &t)
            };
            n.on_ip(&seg(7, 0, 2, &[]));
            let get = format!("GET /v3.0/en-US/music/artist/{id}/deviceBackgroundImage?width=480 HTTP/1.1\r\nHost: x\r\n\r\n");
            let mut packets = n.on_ip(&seg(8, 1001, 0x18, get.as_bytes()));
            let after = 8 + get.len() as u32;
            let (mut got, mut fin) = (Vec::new(), false);
            while !fin {
                assert!(!packets.is_empty(), "stalled at {} bytes", got.len());
                let had = got.len();
                for p in &packets {
                    let t = &p[20..];
                    let seq = u32::from_be_bytes(t[4..8].try_into().unwrap());
                    assert_eq!(sum(&[&HOST, &DEVICE, &[0, 6], &(t.len() as u16).to_be_bytes(), t]), 0);
                    if t.len() > 20 {
                        assert_eq!(seq, 1001 + got.len() as u32);
                    }
                    got.extend(&t[20..]);
                    fin |= t[13] & 1 != 0;
                }
                assert!(got.len() - had <= window);
                packets = n.on_ip(&seg(after, 1001 + got.len() as u32 + fin as u32, 0x10, &[]));
            }
            assert!(packets.is_empty(), "nothing after the end");
            assert!(got.starts_with(b"HTTP/1.1 200 OK") && got.ends_with(&jpeg), "window {window}");
        }
    }

    #[test]
    fn a_request_is_read_and_refused() {
        let mut n = Net {
            start: Instant::now(), buf: Vec::new(), conns: HashMap::new(), asked: Vec::new(),
            up: true, lcp_sent: true, ipcp_sent: true, pictures: Vec::new(),
        };
        let seg = |seq: u32, flags: u8, data: &[u8]| {
            let mut t = vec![4, 0, 0, 80];
            t.extend(seq.to_be_bytes());
            t.extend([0, 0, 0, 0, 0x50, flags, 0x40, 0, 0, 0, 0, 0]);
            t.extend(data);
            ip(6, DEVICE, HOST, &t)
        };
        let syn = n.on_ip(&seg(7, 2, &[]));
        assert_eq!((syn.len(), syn[0][33]), (1, 0x12));
        assert_eq!(sum(&[&syn[0][..20]]), 0, "IP checksum");
        let r = n.on_ip(&seg(8, 0x18, b"GET /x HTTP/1.1\r\nHost: catalog.zune.net\r\n\r\n"));
        assert_eq!(r.len(), 2);
        assert!(String::from_utf8_lossy(&r[1]).contains("404"));
        assert_eq!(n.asked, ["GET /x HTTP/1.1 (host catalog.zune.net)"]);
    }
}
