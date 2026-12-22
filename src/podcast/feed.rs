//! Reads a podcast feed (RSS or Atom) and fetches it only when it has changed.
//!
//! The reader is our own because feeds in the wild break rules: `feed-rs`
//! rejects one with a single empty `<itunes:summary>` (The Daily, 2026-12-21)
//! and reads a length of `45:30` as 45 seconds.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

use quick_xml::events::Event;

use super::xml::{self, attributes};
use super::{http, plain_text};

/// The largest feeds, with thousands of episodes, are around 20 MB.
const MAX_FEED: u64 = 64 << 20;
const MAX_DESCRIPTION: usize = 4_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Feed {
    pub title: String,
    pub author: String,
    pub description: String,
    pub image: String,
    pub link: String,
    /// In the feed's order.
    pub episodes: Vec<Item>,
}

/// An episode as one reading of the feed gives it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// The feed's guid, else the audio address without its query, else title
    /// and date. Unique within the feed.
    pub guid: String,
    pub url: String,
    pub title: String,
    pub description: String,
    pub published: i64,
    pub length_s: u32,
    pub size: u64,
}

// made once per check and taken apart at once
#[allow(clippy::large_enum_variant)]
pub enum Fetched {
    /// The server says nothing changed since last time.
    Unchanged,
    New {
        feed: Feed,
        etag: String,
        last_modified: String,
        /// The feed's new address after a permanent move.
        moved_to: Option<String>,
    },
}

/// Fetches and reads a feed. `etag` and `last_modified` are from last time;
/// empty asks for the feed whatever its age.
pub fn fetch(url: &str, etag: &str, last_modified: &str) -> Result<Fetched, String> {
    let mut headers = vec![(
        "Accept",
        "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.5",
    )];
    if !etag.is_empty() {
        headers.push(("If-None-Match", etag));
    }
    if !last_modified.is_empty() {
        headers.push(("If-Modified-Since", last_modified));
    }
    let got = http::get(url, &headers, Some(Duration::from_secs(90)))?;
    if got.response.status() == 304 {
        return Ok(Fetched::Unchanged);
    }
    if got.response.status() != 200 {
        return Err(format!("HTTP {}", got.response.status()));
    }
    let header = |name: &str| got.response.header(name).unwrap_or("").to_string();
    let (etag, last_modified) = (header("ETag"), header("Last-Modified"));
    let mut bytes = Vec::new();
    got.response
        .into_reader()
        .take(MAX_FEED + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "the connection dropped or timed out")?;
    if bytes.len() as u64 > MAX_FEED {
        return Err("the feed is too large".into());
    }
    Ok(Fetched::New {
        feed: parse(&bytes, url)?,
        etag,
        last_modified,
        moved_to: got.moved_to,
    })
}

/// An episode as its tags are read.
#[derive(Default)]
struct Raw {
    guid: String,
    title: String,
    itunes_title: String,
    /// Descriptions by preference: the first that is not empty is used.
    texts: [String; 4],
    published: Option<i64>,
    updated: Option<i64>,
    length_s: u32,
    /// Address, type and size: enclosures, then `media:content`.
    files: Vec<(String, String, u64)>,
    media: Vec<(String, String, u64)>,
}

/// Reads a feed. `url` is where it came from, for relative addresses.
/// A feed without a single audio episode, or cut off part way, is an error,
/// so that a server's hiccup is never taken for "those episodes are gone".
pub fn parse(bytes: &[u8], url: &str) -> Result<Feed, String> {
    let text = xml::to_text(bytes);
    let base = url::Url::parse(url).ok();
    let mut feed = Feed::default();
    let mut raws: Vec<Raw> = Vec::new();
    let mut item: Option<Raw> = None;

    let mut reader = xml::reader(&text);
    // the open tags; the tag whose text is being read, by its depth
    let mut open: Vec<String> = Vec::new();
    let mut reading: Option<usize> = None;
    let mut value = String::new();
    let mut whole = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|_| not_a_feed(&text, !raws.is_empty()))?;
        match event {
            Event::Eof => break,
            Event::Start(ref tag) | Event::Empty(ref tag) => {
                let name = xml::name(tag);
                if open.is_empty() && !matches!(name.as_str(), "rss" | "feed" | "rdf:rdf") {
                    return Err(not_a_feed(&text, false));
                }
                let closed = matches!(event, Event::Empty(_));
                let parent = open.last().map_or("", String::as_str);
                if matches!(name.as_str(), "item" | "entry") && item.is_none() && !closed {
                    item = Some(Raw::default());
                } else if let Some(raw) = &mut item {
                    read_file(raw, &name, tag);
                } else if matches!(parent, "channel" | "feed") {
                    let attrs = attributes(tag);
                    match name.as_str() {
                        "itunes:image" => feed.image = attrs.get("href").into(),
                        "link"
                            if attrs.get("rel").is_empty() || attrs.get("rel") == "alternate" =>
                        {
                            if !attrs.get("href").is_empty() {
                                feed.link = attrs.get("href").into();
                            }
                        }
                        _ => {}
                    }
                }
                if closed {
                    continue;
                }
                let read_it = matches!(parent, "item" | "entry" | "channel" | "feed")
                    || (parent == "image" && name == "url")
                    || (matches!(parent, "author" | "itunes:owner") && name.ends_with("name"));
                let group = matches!(name.as_str(), "item" | "entry" | "image" | "channel")
                    || (name == "author" && open[0] == "feed");
                open.push(name);
                if reading.is_none() && read_it && !group {
                    reading = Some(open.len());
                    value.clear();
                }
            }
            Event::Text(t) if reading.is_some() => value.push_str(&t.decode().unwrap_or_default()),
            Event::CData(t) if reading.is_some() => value.push_str(&t.decode().unwrap_or_default()),
            Event::GeneralRef(r) if reading.is_some() => {
                let name = r.decode().unwrap_or_default();
                value.push_str(&super::decode_entities(&format!("&{name};")));
            }
            Event::End(tag) => {
                let name = String::from_utf8_lossy(tag.name().as_ref()).to_ascii_lowercase();
                // a stray closing tag closes nothing
                let Some(at) = open.iter().rposition(|o| *o == name) else {
                    continue;
                };
                if reading.is_some_and(|depth| at < depth) {
                    reading = None;
                    match &mut item {
                        Some(raw) => read_episode_tag(raw, &name, &value),
                        None => read_feed_tag(&mut feed, &name, &open[..at], &value),
                    }
                    value.clear();
                }
                open.truncate(at);
                if matches!(name.as_str(), "item" | "entry") {
                    raws.extend(item.take());
                }
                whole |= open.is_empty();
            }
            _ => {}
        }
    }
    if !whole {
        return Err(not_a_feed(&text, !raws.is_empty()));
    }

    let found: Vec<(Item, String)> = raws
        .into_iter()
        .filter_map(|raw| finish(raw, base.as_ref()))
        .collect();
    if found.is_empty() {
        return Err("the feed has no audio episodes".into());
    }
    let mut bare: HashMap<String, usize> = HashMap::new();
    for (item, _) in &found {
        *bare.entry(without_query(&item.url).into()).or_default() += 1;
    }
    let mut used = HashSet::new();
    for (mut item, feed_guid) in found {
        // some hosts tell episodes apart only by the query
        let by_url = match bare[without_query(&item.url)] {
            1 => without_query(&item.url).to_string(),
            _ => item.url.clone(),
        };
        let by_title = format!("{}|{}", item.title, item.published);
        // a broken feed can give every episode the same guid
        let Some(guid) = [feed_guid, by_url, by_title]
            .into_iter()
            .find(|g| !g.is_empty() && !used.contains(g))
        else {
            continue;
        };
        used.insert(guid.clone());
        item.guid = guid;
        feed.episodes.push(item);
    }
    if feed.title.is_empty() {
        feed.title = http::mask(url);
    }
    Ok(feed)
}

fn not_a_feed(text: &str, started: bool) -> String {
    let head: String = text.chars().take(1024).collect::<String>().to_lowercase();
    if head.contains("<!doctype html") || head.contains("<html") {
        "that is a web page, not a podcast feed"
    } else if started || head.contains("<rss") || head.contains("<feed") {
        "the feed is damaged or was cut off"
    } else {
        "that is not a podcast feed"
    }
    .into()
}

fn read_file(raw: &mut Raw, name: &str, tag: &quick_xml::events::BytesStart) {
    let (list, url, size) = match name {
        "enclosure" => (&mut raw.files, "url", "length"),
        "link" if attributes(tag).get("rel") == "enclosure" => (&mut raw.files, "href", "length"),
        "media:content" => (&mut raw.media, "url", "filesize"),
        _ => return,
    };
    let attrs = attributes(tag);
    list.push((
        attrs.get(url).trim().into(),
        attrs.get("type").into(),
        attrs.get(size).trim().parse().unwrap_or(0),
    ));
}

fn read_episode_tag(raw: &mut Raw, name: &str, value: &str) {
    let text = match name {
        "guid" | "id" => {
            raw.guid = value.trim().into();
            return;
        }
        "title" => &mut raw.title,
        "itunes:title" => &mut raw.itunes_title,
        "description" => &mut raw.texts[0],
        "itunes:summary" | "summary" => &mut raw.texts[1],
        "content:encoded" | "content" => &mut raw.texts[2],
        "itunes:subtitle" => &mut raw.texts[3],
        "pubdate" | "dc:date" | "published" => {
            raw.published = raw.published.or(xml::date(value));
            return;
        }
        "updated" => {
            raw.updated = xml::date(value);
            return;
        }
        "itunes:duration" => {
            raw.length_s = length(value);
            return;
        }
        _ => return,
    };
    *text = value.into();
}

fn read_feed_tag(feed: &mut Feed, name: &str, parents: &[String], value: &str) {
    let parent = parents.last().map_or("", String::as_str);
    let slot = match (parent, name) {
        ("channel" | "feed", "title") => &mut feed.title,
        ("channel" | "feed", "itunes:author") | ("author", "name") => &mut feed.author,
        ("channel" | "feed", "description" | "subtitle") => {
            feed.description = shorten(plain_text(value));
            return;
        }
        ("image", "url") | ("feed", "logo") => &mut feed.image,
        ("channel", "link") => &mut feed.link,
        _ => return,
    };
    // the first says it; Apple's own cover beats a small `<image>`
    if slot.is_empty() {
        *slot = plain_text(value);
    }
}

fn finish(raw: Raw, base: Option<&url::Url>) -> Option<(Item, String)> {
    let (url, _, size) = raw
        .files
        .into_iter()
        .chain(raw.media)
        .find(|(url, kind, _)| !url.is_empty() && kind_is_audio(kind, url))?;
    let url = match base {
        Some(base) => base.join(&url).ok()?,
        None => url::Url::parse(&url).ok()?,
    };
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let title = [raw.title, raw.itunes_title]
        .iter()
        .map(|t| plain_text(t))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| "Untitled episode".into());
    let description = raw
        .texts
        .iter()
        .map(|t| plain_text(t))
        .find(|t| !t.is_empty())
        .unwrap_or_default();
    let item = Item {
        guid: String::new(),
        url: url.into(),
        title,
        description: shorten(description),
        published: raw.published.or(raw.updated).unwrap_or(0),
        length_s: raw.length_s,
        // some feeds put 0 or 1 where they do not know
        size: if size < 10_000 { 0 } else { size },
    };
    Some((item, raw.guid))
}

/// `1:15:30`, `45:30` or `2730`, in seconds; 0 when it is none of them.
fn length(text: &str) -> u32 {
    let mut total: u64 = 0;
    for part in text.trim().split(':') {
        // fractions of a second are dropped
        let whole = part.trim().split('.').next().unwrap_or("");
        let Ok(n) = whole.parse::<u32>() else {
            return 0;
        };
        total = total.saturating_mul(60).saturating_add(n.into());
    }
    total.min(u32::MAX.into()) as u32
}

/// The type when it says something, else the address's extension: hosts send
/// MP3s as `application/octet-stream`, or with no type.
fn kind_is_audio(kind: &str, url: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    if kind.starts_with("audio/") {
        return true;
    }
    if ["video/", "image/", "text/"]
        .iter()
        .any(|k| kind.starts_with(k))
    {
        return false;
    }
    let path = without_query(url).to_ascii_lowercase();
    [
        ".mp3", ".m4a", ".m4b", ".aac", ".ogg", ".opus", ".flac", ".wav", ".wma",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

pub(crate) fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn shorten(text: String) -> String {
    match text.char_indices().nth(MAX_DESCRIPTION) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::testserver::{response, serve};
    use super::*;

    pub fn rss(items: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel>
<title>Salt &amp;amp; Tide</title><link>https://salt.example/</link>
<itunes:author>Dara Finch</itunes:author><description>&lt;p&gt;Ships.&lt;/p&gt;</description>
<itunes:image href="https://salt.example/cover.jpg"/>{items}</channel></rss>"#
        )
    }

    pub fn item(guid: &str, title: &str, url: &str, day: u32) -> String {
        let guid = match guid {
            "" => String::new(),
            g => format!("<guid isPermaLink=\"false\">{g}</guid>"),
        };
        format!(
            "<item>{guid}<title>{title}</title><pubDate>{day:02} Nov 2026 06:00:00 GMT</pubDate>\
             <enclosure url=\"{url}\" length=\"24000000\" type=\"audio/mpeg\"/>\
             <itunes:duration>45:30</itunes:duration></item>"
        )
    }

    fn read(items: &str) -> Feed {
        parse(rss(items).as_bytes(), "https://salt.example/rss").unwrap()
    }

    #[test]
    fn reads_a_podcast() {
        let feed = read(&item(
            "g1",
            "The <![CDATA[Long]]> Swell",
            "https://cdn.example/1.mp3?t=1",
            3,
        ));
        assert_eq!(feed.title, "Salt & Tide");
        assert_eq!(feed.author, "Dara Finch");
        assert_eq!(feed.description, "Ships.");
        assert_eq!(feed.image, "https://salt.example/cover.jpg");
        assert_eq!(feed.link, "https://salt.example/");
        let e = &feed.episodes[0];
        assert_eq!(
            (e.guid.as_str(), e.title.as_str()),
            ("g1", "The Long Swell")
        );
        assert_eq!(e.url, "https://cdn.example/1.mp3?t=1");
        assert_eq!((e.length_s, e.size), (2730, 24_000_000));
        assert_eq!(e.published, 1_793_685_600);
    }

    #[test]
    fn reads_every_way_a_length_is_written() {
        for (text, want) in [
            ("45:30", 2730),
            ("<![CDATA[45:30]]>", 2730),
            (" 5:03 ", 303),
            ("90:00", 5400),
            ("1:15:30", 4530),
            ("01:15:30", 4530),
            ("2730", 2730),
            ("2730.5", 2730),
            ("", 0),
            ("soon", 0),
        ] {
            let xml = item("g", "t", "https://a.example/1.mp3", 1).replace("45:30", text);
            assert_eq!(read(&xml).episodes[0].length_s, want, "{text:?}");
        }
    }

    #[test]
    fn episodes_without_a_guid_use_the_address_then_its_query() {
        let feed = read(
            &(item("", "a", "https://a.example/1.mp3?sig=9", 1)
                + &item("", "b", "https://a.example/play.mp3?id=1", 2)
                + &item("", "c", "https://a.example/play.mp3?id=2", 3)),
        );
        let guids: Vec<&str> = feed.episodes.iter().map(|e| e.guid.as_str()).collect();
        assert_eq!(
            guids,
            [
                "https://a.example/1.mp3",
                "https://a.example/play.mp3?id=1",
                "https://a.example/play.mp3?id=2"
            ]
        );
    }

    #[test]
    fn one_guid_for_every_episode_still_gives_every_episode() {
        let feed = read(
            &(item("same", "a", "https://a.example/1.mp3", 1)
                + &item("same", "b", "https://a.example/2.mp3", 2)),
        );
        assert_eq!(feed.episodes[0].guid, "same");
        assert_eq!(feed.episodes[1].guid, "https://a.example/2.mp3");
    }

    #[test]
    fn video_and_plain_posts_are_left_out() {
        let video = item("v", "v", "https://a.example/v.mp4", 1).replace("audio/mpeg", "video/mp4");
        let octet = item("o", "o", "https://a.example/o.mp3", 1)
            .replace("audio/mpeg", "application/octet-stream");
        let post = "<item><title>News</title><guid>n</guid></item>";
        let feed = read(&(video.clone() + &octet + post));
        assert_eq!(feed.episodes.len(), 1);
        assert_eq!(feed.episodes[0].guid, "o");
        let err = parse(rss(&video).as_bytes(), "https://a.example").unwrap_err();
        assert_eq!(err, "the feed has no audio episodes");
    }

    #[test]
    fn reads_an_atom_feed() {
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Atomcast</title><id>f</id>
<entry><id>e1</id><title>One</title><updated>2026-11-03T06:00:00Z</updated>
<link rel="enclosure" type="audio/mpeg" length="20000" href="https://a.example/1.mp3"/></entry></feed>"#;
        let feed = parse(xml.as_bytes(), "https://a.example/atom").unwrap();
        assert_eq!(feed.episodes[0].guid, "e1");
        assert_eq!(feed.episodes[0].size, 20_000);
    }

    #[test]
    fn says_what_is_wrong_with_what_it_was_given() {
        let err = |b: &[u8]| parse(b, "https://a.example").unwrap_err();
        assert!(err(b"<!DOCTYPE html><html><body>hi</body></html>").contains("web page"));
        assert!(err(b"").contains("not a podcast feed"));
        assert!(err(b"\x00\xff\xfe junk").contains("not a podcast feed"));
        assert!(err(rss("").as_bytes()).contains("no audio episodes"));
        // cut off part way: nothing half-read
        let whole = rss(&item("g", "t", "https://a.example/1.mp3", 1));
        assert!(parse(&whole.as_bytes()[..whole.len() - 40], "https://a.example").is_err());
    }

    #[test]
    fn bad_markup_costs_nothing_but_itself() {
        let feed = read(
            "<item><guid>g</guid><title>Q & A &nbsp;live</title><itunes:summary></itunes:summary>\
             <itunes:summary/></b><description>Ends <b>early</description>\
             <pubDate>soon</pubDate><enclosure url=' /1.mp3?a=1&b=2 ' type='audio/mpeg'/></item>",
        );
        let e = &feed.episodes[0];
        assert_eq!(
            (e.title.as_str(), e.description.as_str()),
            ("Q & A live", "Ends early")
        );
        assert_eq!(e.url, "https://salt.example/1.mp3?a=1&b=2");
        assert_eq!((e.published, e.length_s, e.size), (0, 0, 0));
    }

    #[test]
    fn the_podcasts_own_title_is_not_its_images_or_an_episodes() {
        let xml =
            "<rss><channel><image><title>Pic</title><url>https://a.example/s.png</url></image>\
            <title>Real</title><item><title>Ep</title><itunes:author>Guest</itunes:author>\
            <enclosure url='https://a.example/1.mp3'/></item>\
            <itunes:author>Host</itunes:author></channel></rss>";
        let feed = parse(xml.as_bytes(), "https://a.example").unwrap();
        assert_eq!(
            (feed.title.as_str(), feed.author.as_str()),
            ("Real", "Host")
        );
        assert_eq!(feed.image, "https://a.example/s.png");
        assert_eq!(feed.episodes[0].title, "Ep");
    }

    #[test]
    fn reads_older_encodings() {
        let xml = rss(&item("g", "Caf\u{e9}", "https://a.example/1.mp3", 1));
        let latin: Vec<u8> = xml
            .replace("UTF-8", "ISO-8859-1")
            .chars()
            .map(|c| c as u8)
            .collect();
        assert_eq!(
            parse(&latin, "https://a.example").unwrap().episodes[0].title,
            "Café"
        );
        let mut wide = vec![0xff, 0xfe];
        wide.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(
            parse(&wide, "https://a.example").unwrap().episodes[0].title,
            "Café"
        );
    }

    #[test]
    fn asks_only_for_what_changed() {
        let body = rss(&item("g", "t", "https://a.example/1.mp3", 1));
        let (base, seen) = serve(move |_, req| {
            if req.contains("if-none-match: \"v1\"") {
                response("304 Not Modified", &[], b"")
            } else {
                response("200 OK", &[("ETag", "\"v1\"")], body.as_bytes())
            }
        });
        let Ok(Fetched::New { etag, feed, .. }) = fetch(&base, "", "") else {
            panic!("no feed");
        };
        assert_eq!((etag.as_str(), feed.episodes.len()), ("\"v1\"", 1));
        assert!(matches!(fetch(&base, &etag, ""), Ok(Fetched::Unchanged)));
        assert!(seen.lock().unwrap()[0].contains("user-agent: mediaferry/"));
    }

    /// `MF_FEEDS="https://… https://…" cargo test --lib reads_real_feeds -- --ignored --nocapture`
    #[test]
    #[ignore = "uses the network"]
    fn reads_real_feeds() {
        for url in std::env::var("MF_FEEDS")
            .unwrap_or_default()
            .split_whitespace()
        {
            match fetch(url, "", "") {
                Ok(Fetched::New {
                    feed,
                    etag,
                    last_modified,
                    moved_to,
                }) => {
                    let n = feed.episodes.len();
                    let none = |f: fn(&Item) -> bool| feed.episodes.iter().filter(|e| f(e)).count();
                    println!(
                        "{} | {} | {n} episodes, no date {}, no length {}, no size {}, under 2 min {} | validator {} | moved {}",
                        feed.title, feed.author,
                        none(|e| e.published == 0), none(|e| e.length_s == 0), none(|e| e.size == 0),
                        none(|e| e.length_s > 0 && e.length_s < 120),
                        !etag.is_empty() || !last_modified.is_empty(), moved_to.is_some(),
                    );
                    println!("    {:?}", feed.episodes[0]);
                }
                Ok(Fetched::Unchanged) => println!("{url}: unchanged"),
                Err(e) => println!("{url}: {e}"),
            }
        }
    }
}
