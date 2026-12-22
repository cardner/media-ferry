//! The network the Zune HD expects when it looks up artist pictures.
//!
//! The HD fetches them from zune.net through the computer, as PPP frames over
//! USB. This answers as that network: PPP, DNS (every name is this computer)
//! and enough TCP to read each HTTP request and send a picture back. It is all
//! in memory: nothing here touches the computer's network or the internet.
//! `artists` carries the frames. The protocol is described by XuneSyncLibrary
//! and the pages by ZuneArtistImages.

use std::collections::HashMap;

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
            f = if f & 1 != 0 {
                (f >> 1) ^ 0x8408
            } else {
                f >> 1
            };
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
            d.push(if b == 0x7D {
                it.next().map_or(0, |n| n ^ 0x20)
            } else {
                b
            });
        }
        if d.len() < 4 || fcs(&d) != 0xF0B8 {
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

/// The answer to a name lookup: every name is this computer.
fn dns(q: &[u8]) -> Option<Vec<u8>> {
    let mut at = 12;
    loop {
        let n = *q.get(at)? as usize;
        at += 1 + n;
        if n == 0 {
            break;
        }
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
    Some(r)
}

/// The answer to a DHCP question: the address it has, and this computer for
/// the rest.
fn dhcp(q: &[u8]) -> Option<Vec<u8>> {
    let mut at = 240;
    let kind = loop {
        match *q.get(at)? {
            0 => at += 1,
            53 => break *q.get(at + 2)?,
            255 => return None,
            _ => at += 2 + *q.get(at + 1)? as usize,
        }
    };
    let mut r = q.get(..240)?.to_vec();
    r[0] = 2;
    if kind != 8 {
        r[16..20].copy_from_slice(&DEVICE);
    }
    r[20..24].copy_from_slice(&HOST);
    r.extend([53, 1, if kind == 1 { 2 } else { 5 }]);
    r.extend([54, 4]);
    r.extend(HOST);
    if kind != 8 {
        r.extend([51, 4, 0, 1, 0x51, 0x80]);
    }
    r.extend([1, 4, 255, 255, 255, 0, 3, 4]);
    r.extend(HOST);
    r.extend([6, 4]);
    r.extend(HOST);
    r.push(255);
    Some(r)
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
    /// The artist whose picture this is.
    picture: Option<String>,
}

/// Most bytes in one segment, and in flight at once.
const SEGMENT: usize = 1400;
const IN_FLIGHT: usize = 4 * SEGMENT;

/// Artist ids (lowercase UUIDs) and how to get the JPEG for each, made only
/// when the Zune asks for it.
pub(super) type Pictures = Vec<(String, Box<dyn Fn() -> Option<Vec<u8>>>)>;

/// The answer to one page: for artists we have a picture for, their page, the
/// list of their pictures and the picture itself; 404 for everything else.
/// The page layouts follow ZuneArtistImages.
fn response(request: &str, pictures: &Pictures) -> (Vec<u8>, Option<String>) {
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
    for (id, picture) in pictures {
        let artist = format!("/v3.0/en-us/music/artist/{id}");
        if path == format!("{artist}/devicebackgroundimage")
            || path == format!("/v3.0/en-us/image/{id}")
        {
            let Some(jpeg) = picture() else { break };
            return (ok("image/jpeg", &jpeg), Some(id.clone()));
        }
        if path == artist {
            let x = format!("{HEAD}<a:entry {NS}><a:link rel=\"self\" type=\"application/atom+xml\" href=\"/v3.0/en-US/music/artist/{id}\" />{DATE}<a:title type=\"text\">Artist</a:title><a:id>urn:uuid:{id}</a:id><sortName>Artist</sortName><playRank>0</playRank><playCount>0</playCount><favoriteCount>0</favoriteCount><sendCount>0</sendCount><isDisabled>False</isDisabled><startDate>1900-01-01T00:00:00Z</startDate><image><id>urn:uuid:{id}</id></image>{BY}</a:entry>");
            return (ok("application/xml", x.as_bytes()), None);
        }
        if path == format!("/v3.0/model/artist/{id}") {
            // what this page should hold isn't known: an empty list
            let x = format!("{HEAD}<a:feed {NS}>{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>urn:uuid:{id}</a:id>{BY}</a:feed>");
            return (ok("application/xml", x.as_bytes()), None);
        }
        if path == format!("{artist}/images") {
            let x = format!("{HEAD}<a:feed {NS}><a:link rel=\"self\" type=\"application/atom+xml\" href=\"/v3.0/en-US/music/artist/{id}/images\" />{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>tag:catalog.zune.net,1900-01-01:/music/artist/{id}/images</a:id><a:entry>{DATE}<a:title type=\"text\">List Of Items</a:title><a:id>urn:uuid:{id}</a:id><instances><imageInstance><id>urn:uuid:{id}</id><url>http://image.catalog.zune.net/v3.0/en-US/image/{id}</url><format>jpg</format><width>480</width><height>270</height></imageInstance></instances></a:entry>{BY}</a:feed>");
            return (ok("application/xml", x.as_bytes()), None);
        }
    }
    let none = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    (none.to_vec(), None)
}

#[derive(Default)]
pub(super) struct Net {
    buf: Vec<u8>,
    conns: HashMap<(u16, [u8; 4], u16), Conn>,
    /// Pages asked for, as "GET /path (host name)".
    pub(super) asked: Vec<String>,
    pub(super) up: bool,
    lcp_sent: bool,
    ipcp_sent: bool,
    /// Artist ids and the JPEG to give for each one's background.
    pictures: Pictures,
    /// Ids whose picture went over whole.
    pub(super) sent: Vec<String>,
}

impl Net {
    pub(super) fn new(pictures: Pictures) -> Self {
        Net {
            pictures,
            ..Default::default()
        }
    }

    /// The frame that says goodbye, once there is a link to end.
    pub(super) fn bye(&self) -> Option<Vec<u8>> {
        self.lcp_sent.then(|| frame(LCP, &control(5, 9, &[])))
    }

    /// Frames to send back for bytes from the device.
    pub(super) fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.buf.extend(bytes);
        let mut out = Vec::new();
        for (proto, p) in unframe(&mut self.buf) {
            match proto {
                IPV4 => out.extend(self.on_ip(&p).into_iter().flat_map(|r| frame(IPV4, &r))),
                _ if p.len() >= 4 => out.extend(self.on_control(proto, &p)),
                _ => {}
            }
        }
        out
    }

    fn on_control(&mut self, proto: u16, p: &[u8]) -> Vec<u8> {
        let (code, id) = (p[0], p[1]);
        let opts = options(&p[4..]);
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
            (IPCP, 2) => self.up = true,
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
            _ => Vec::new(),
        }
    }

    fn on_udp(&mut self, src: [u8; 4], dst: [u8; 4], b: &[u8]) -> Option<Vec<u8>> {
        let port = u16::from_be_bytes([b[2], b[3]]);
        if port == 67 {
            // it waits some 6 s for this before the first lookup
            let r = dhcp(b.get(8..)?)?;
            let mut u = vec![0, 67, 0, 68];
            u.extend((r.len() as u16 + 8).to_be_bytes());
            u.extend([0, 0]);
            u.extend(r);
            return Some(ip(17, HOST, DEVICE, &u));
        }
        if port != 53 {
            return None;
        }
        let answer = dns(&b[8..])?;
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
            if dport != 80 {
                // only plain pages here (443 is TLS): refuse, so the Zune moves on
                return vec![reply(0x14, 0, seq.wrapping_add(1), &[], &[])];
            }
            let c = Conn {
                next_in: seq.wrapping_add(1),
                next_out: 1001,
                ..Default::default()
            };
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
            c.next_in = c
                .next_in
                .wrapping_add(data.len() as u32 + (flags & 1) as u32);
        }
        if !data.is_empty() || flags & 1 != 0 {
            let seq = c.next_out.wrapping_add(c.sent as u32 + c.closed as u32);
            out.push(reply(0x10, seq, c.next_in, &[], &[]));
        }
        if !c.answered && c.data.windows(4).any(|w| w == b"\r\n\r\n") {
            c.answered = true;
            let text = String::from_utf8_lossy(&c.data).into_owned();
            let host = text
                .lines()
                .find_map(|l| l.strip_prefix("Host:"))
                .unwrap_or("")
                .trim();
            self.asked.push(format!(
                "{} (host {host})",
                text.lines().next().unwrap_or("")
            ));
            (c.out, c.picture) = response(&text, &self.pictures);
        }
        if c.answered && !c.closed {
            // send on as the Zune confirms what it has, within its window
            let window = u16::from_be_bytes([b[14], b[15]]) as usize;
            let ack =
                u32::from_be_bytes(b[8..12].try_into().unwrap()).wrapping_sub(c.next_out) as usize;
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
                out.push(reply(
                    if last { 0x19 } else { 0x18 },
                    seq,
                    c.next_in,
                    &[],
                    part,
                ));
                c.sent += n;
                c.closed = last;
            }
        }
        // it confirmed the last byte: the picture is there
        let ack = u32::from_be_bytes(b[8..12].try_into().unwrap()).wrapping_sub(c.next_out);
        if c.closed && flags & 0x10 != 0 && ack as usize >= c.out.len() {
            if let Some(id) = c.picture.take().filter(|id| !self.sent.contains(id)) {
                self.sent.push(id);
            }
        }
        self.conns.insert(key, c);
        out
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

    /// What the HD broadcasts once the link is up: a DHCP INFORM.
    #[test]
    fn a_dhcp_question_is_answered() {
        let mut q = vec![0u8; 240];
        q[0] = 1;
        q[4..8].copy_from_slice(&[9, 8, 7, 6]);
        q.extend([53, 1, 8, 55, 1, 15, 255]);
        let mut udp = vec![0, 68, 0, 67, 0, 0, 0, 0];
        udp.extend(&q);
        let r = Net::default()
            .on_udp(DEVICE, [255; 4], &udp)
            .expect("an answer");
        assert_eq!((&r[12..16], &r[16..20]), (&HOST[..], &DEVICE[..]));
        assert_eq!(r[20..24], [0, 67, 0, 68]);
        let d = &r[28..];
        assert_eq!((d[0], &d[4..8]), (2, &[9u8, 8, 7, 6][..]));
        assert_eq!(d[240..243], [53, 1, 5], "ACK");
        assert!(dhcp(&q[..240]).is_none(), "cut short");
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
                up: true,
                lcp_sent: true,
                ipcp_sent: true,
                pictures: vec![
                    ("other".into(), Box::new(|| None)),
                    (
                        id.into(),
                        Box::new({
                            let jpeg = jpeg.clone();
                            move || Some(jpeg.clone())
                        }),
                    ),
                ],
                ..Default::default()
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
                    assert_eq!(
                        sum(&[&HOST, &DEVICE, &[0, 6], &(t.len() as u16).to_be_bytes(), t]),
                        0
                    );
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
            assert_eq!(n.sent, [id]);
            assert!(
                got.starts_with(b"HTTP/1.1 200 OK") && got.ends_with(&jpeg),
                "window {window}"
            );
        }
    }

    #[test]
    fn a_request_is_read_and_refused() {
        let mut n = Net {
            up: true,
            lcp_sent: true,
            ipcp_sent: true,
            pictures: Vec::new(),
            ..Default::default()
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
        let r = n.on_ip(&seg(
            8,
            0x18,
            b"GET /x HTTP/1.1\r\nHost: catalog.zune.net\r\n\r\n",
        ));
        assert_eq!(r.len(), 2);
        assert!(String::from_utf8_lossy(&r[1]).contains("404"));
        assert_eq!(n.asked, ["GET /x HTTP/1.1 (host catalog.zune.net)"]);
    }
}
