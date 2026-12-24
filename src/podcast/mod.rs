//! Podcasts: subscriptions, feeds, downloads and which episodes go on which
//! player.
//!
//! * `store` — the podcasts followed (`podcasts.json`, beside the credentials);
//! * `feed` — reads a feed and fetches it politely;
//! * `refresh` — brings the catalog's episodes up to date with the feeds;
//! * `search`, `opml` — ways to find podcasts to follow;
//! * `download` — episode audio, resumable, never inside the music library;
//! * `rules` — each player's rule per podcast, and what a sync would do;
//! * `screen`, `draw` — the Podcasts screen;
//! * `art` — its covers.
//!
//! * `sync` — puts episodes on an iPod or a Zune and reads what was
//!   played there. No other player gets podcasts yet.

pub mod art;
pub mod download;
pub mod draw;
pub mod feed;
pub mod http;
pub mod opml;
pub mod refresh;
pub mod rules;
pub mod screen;
pub mod search;
pub mod store;
pub mod sync;
pub(crate) mod xml;

use sha2::{Digest, Sha256};

/// Past this much of its length an episode counts as played: few people sit
/// through the closing credits.
pub const PLAYED_FRACTION: f64 = 0.95;
/// Less than this and it was started by accident, not half played.
pub const STARTED_MS: u64 = 30_000;

/// Where episodes go on an iPod.
pub(crate) const FOLDER: &str = "Podcasts";

/// Whether a root-relative path on an iPod is a podcast's.
pub fn is_podcast_path(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(|dir| dir.eq_ignore_ascii_case(FOLDER))
}

/// One episode as the catalog knows it (`podcast_episodes`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Episode {
    /// The podcast's id ([`store::Podcast::id`]).
    pub show: String,
    /// The guid it was first seen with. Never changes, so picks and skips in
    /// `sync.json` stay valid when a host rewrites its guids.
    pub id: String,
    /// The guid its feed gives it now.
    pub guid: String,
    pub url: String,
    pub title: String,
    pub description: String,
    /// Unix seconds; 0 when the feed gives no date.
    pub published: i64,
    /// Place in the feed, 0 first (usually the newest).
    pub feed_order: u32,
    /// Seconds; 0 when the feed does not say.
    pub length_s: u32,
    /// Bytes as the feed claims, which is often wrong; 0 when unknown.
    pub size: u64,
    /// Still listed by the feed. Hosts drop old episodes.
    pub in_feed: bool,
    /// Unix seconds.
    pub first_seen: i64,
    /// The download, relative to the podcast folder; empty when there is none.
    pub file: String,
    pub file_size: u64,
    /// Why the last download failed; empty when it did not.
    pub error: String,
    /// Shared by every player.
    pub played: bool,
    pub position_ms: u64,
}

impl Episode {
    /// Bytes it takes: the download's size, else the feed's, else a guess
    /// from the length at 128 kbit/s.
    pub fn bytes(&self) -> u64 {
        if self.file_size > 0 {
            self.file_size
        } else if self.size > 0 {
            self.size
        } else if self.length_s > 0 {
            u64::from(self.length_s) * 16_000
        } else {
            50_000_000
        }
    }

    pub fn half_played(&self) -> bool {
        !self.played && self.position_ms >= STARTED_MS
    }
}

/// An episode on a player and how far it had been played when last read
/// (`podcast_on_player`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnPlayer {
    pub show: String,
    pub episode: String,
    /// What the player calls it: a path on an iPod, a handle on a Zune.
    pub object: String,
    pub plays: u32,
    pub position_ms: u64,
}

pub(crate) fn short_hash(text: &str) -> String {
    hex::encode(&Sha256::digest(text.as_bytes())[..6])
}

/// Feed text on one line: no tags, entities decoded, spaces collapsed.
pub fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tag = &rest[at..];
        let is_tag = tag[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!');
        match tag.find('>') {
            Some(end) if is_tag => {
                out.push(' ');
                rest = &tag[end + 1..];
            }
            _ => {
                out.push('<');
                rest = &tag[1..];
            }
        }
    }
    out.push_str(rest);
    decode_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

pub(crate) fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let found = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "ndash" => '–',
                "mdash" => '—',
                "lsquo" => '‘',
                "rsquo" => '’',
                "ldquo" => '“',
                "rdquo" => '”',
                "hellip" => '…',
                _ => {
                    let num = name.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end))
        });
        match found {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
pub(crate) mod testserver {
    //! A tiny HTTP server on this computer, so no test needs the network.

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// The request line and headers, lower-cased, one per line.
    pub type Seen = Arc<Mutex<Vec<String>>>;

    /// Answers each request with the bytes `answer(path, request)` returns
    /// (a whole HTTP response). Returns the base address and what was asked.
    pub fn serve(answer: impl Fn(&str, &str) -> Vec<u8> + Send + Sync + 'static) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    request.push_str(&line);
                }
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                let bytes = answer(&path, &request.to_lowercase());
                log.lock().unwrap().push(request.to_lowercase());
                let _ = stream.write_all(&bytes);
            }
        });
        (base, seen)
    }

    pub fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str("\r\n");
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_drops_tags_and_decodes_entities() {
        assert_eq!(
            plain_text("<p>Salt &amp; ships</p>\n<p>It&#8217;s 3 < 4 &bogus; &#x41;</p>"),
            "Salt & ships It’s 3 < 4 &bogus; A"
        );
        assert_eq!(plain_text("a < b"), "a < b");
        assert_eq!(plain_text("ends with <"), "ends with <");
        assert_eq!(plain_text("&é&é&é&é;"), "&é&é&é&é;");
    }

    #[test]
    fn size_falls_back_from_file_to_feed_to_length() {
        let mut e = Episode {
            length_s: 100,
            ..Default::default()
        };
        assert_eq!(e.bytes(), 1_600_000);
        e.size = 7;
        assert_eq!(e.bytes(), 7);
        e.file_size = 9;
        assert_eq!(e.bytes(), 9);
    }
}
