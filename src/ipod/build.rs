//! Build iTunesDB records (tracks, albums, master-playlist entries, playlists).
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/build.py` @ 477c54f (GPL-3.0).
//! Field layouts follow libgpod's writer (itdb_itunesdb.c: mk_mhit, mk_mhod,
//! mk_mhia, mk_mhip, mhod 53). Everything we don't set stays zero, as libgpod
//! writes it. Videos and Genius from the original are not ported yet;
//! existing Genius Mix playlists are kept (pruned to tracks that still exist).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{bail, Result};
use sha1::{Digest, Sha1};

use super::chunk::{put_u16, put_u32, put_u64, u32_at, Chunk, ITunesDb};
use super::collate;
use super::tags::{self, TagInfo};
use super::MAC_EPOCH_OFFSET;

// mhod string types
pub const TITLE: u32 = 1;
pub const LOCATION: u32 = 2;
pub const ALBUM: u32 = 3;
pub const ARTIST: u32 = 4;
pub const GENRE: u32 = 5;
pub const FILETYPE: u32 = 6;
pub const COMPOSER: u32 = 12;
pub const GROUPING: u32 = 13;
pub const DESCRIPTION: u32 = 14;
pub const ALBUM_ARTIST: u32 = 22;
pub const ALBUM_ALBUM: u32 = 200;
pub const ALBUM_ARTIST_MHIA: u32 = 201;
pub const PLAYLIST_POS: u32 = 100;
pub const LIB_INDEX: u32 = 52;
pub const LIB_JUMPTABLE: u32 = 53;

/// mhyp distinguished kind (u16 at 0x50 and 0x52) of a Genius Mix.
pub const GENIUS_MIX_KIND: u8 = 32;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// Path relative to the iPod root, '/'-separated.
    pub location: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub composer: String,
    pub grouping: String,
    pub track_nr: u32,
    pub tracks: u32,
    pub disc_nr: u32,
    pub discs: u32,
    pub year: u32,
    pub length_ms: u32,
    /// kbps
    pub bitrate: u32,
    pub samplerate: u32,
    pub size: u64,
    /// Unix seconds.
    pub mtime: i64,
    /// 4-char marker, e.g. b"MP3 ".
    pub filetype: [u8; 4],
    pub kind: String,
    pub vbr: bool,
    pub compilation: bool,
    /// 0..100 (stars * 20)
    pub rating: u32,
    pub playcount: u32,
    pub skipcount: u32,
    pub last_played: i64,
    pub last_skipped: i64,
    pub added: i64,
    pub bpm: u32,
    /// ArtworkDB image id (0 = no artwork); set by `artwork_write::build`.
    pub art_id: u32,
    pub art_size: u32,
    pub bookmark_ms: u32,
    /// Decoded by the RepriseOS firmware: the 16-bit PCM it serves ...
    pub stream_rate: u32,
    /// ... (0 = played natively)
    pub stream_channels: u32,
    /// An episode: listed under Podcasts, not among the songs.
    pub podcast: bool,
    /// When an episode came out, unix seconds.
    pub released: i64,
    pub description: String,
    // assigned at build time
    pub id: u32,
    pub dbid: u64,
    pub album_id: u32,
}

impl Track {
    /// iTunesDB location string: ':Music:Artist:Album:file.mp3'.
    /// The extension is lower-cased: Apple's 2.0.5 firmware (official RepriseOS
    /// included) skips a track whose location ends in e.g. ".M4A". FAT looks names
    /// up without regard to case, so the file needs no renaming.
    pub fn ipod_path(&self) -> String {
        let path = self.location.trim_matches('/');
        let path = match path.rsplit_once('.') {
            Some((stem, ext)) if !ext.contains('/') => {
                format!("{stem}.{}", ext.to_ascii_lowercase())
            }
            _ => path.to_string(),
        };
        format!(":{}", path.replace('/', ":"))
    }
}

/// Build a Track from `tags::read()` output; `location` is relative to the root.
pub fn track_from_tags(location: &str, t: &TagInfo, size: u64, mtime: i64) -> Track {
    let ext = tags::ext_of(location);
    let (marker, kind, _) = tags::format(&ext).unwrap_or((b"MP3 ", "MPEG audio file", false));
    let mut kind = kind.to_string();
    if (ext == ".m4a" || ext == ".m4b") && t.codec.starts_with("alac") {
        kind = "Apple Lossless audio file".into();
    }
    let (stream_rate, stream_channels) = decoded_stream(&ext, t);
    let stem = location.rsplit('/').next().unwrap_or(location);
    let stem = stem.rsplit_once('.').map(|(s, _)| s).unwrap_or(stem);
    Track {
        location: location.to_string(),
        title: if t.title.is_empty() {
            stem.to_string()
        } else {
            t.title.clone()
        },
        artist: t.artist.clone(),
        album: t.album.clone(),
        album_artist: t.album_artist.clone(),
        genre: t.genres.first().cloned().unwrap_or_default(),
        composer: t.composer.clone(),
        grouping: t.grouping.clone(),
        track_nr: t.track,
        tracks: t.tracks,
        disc_nr: t.disc,
        discs: t.discs,
        year: t.year,
        length_ms: t.length_ms,
        bitrate: t.bitrate,
        samplerate: t.samplerate,
        size,
        mtime,
        filetype: *marker,
        kind,
        vbr: t.vbr,
        compilation: t.compilation,
        bpm: t.bpm,
        stream_rate,
        stream_channels,
        ..Default::default()
    }
}

/// (rate, channels) of the 16-bit PCM the RepriseOS decoders serve for this
/// file as a virtual WAV, or (0, 0) if Apple's own decoders play it. Opus is
/// 48 kHz; FLAC, Vorbis and WAV halve the rate until it is at most 48 kHz and
/// keep at most two channels.
pub fn decoded_stream(ext: &str, t: &TagInfo) -> (u32, u32) {
    let mut rate = t.samplerate;
    let channels = if t.channels == 0 { 2 } else { t.channels };
    if ext == ".wav" && !(t.bits > 16 || rate > 48_000 || channels > 2) {
        return (0, 0);
    }
    if !matches!(ext, ".opus" | ".ogg" | ".oga" | ".flac" | ".wav") {
        return (0, 0);
    }
    if ext == ".opus" {
        rate = 48_000;
    }
    while rate > 48_000 {
        rate /= 2;
    }
    (if rate == 0 { 44_100 } else { rate }, channels.min(2))
}

fn mac(t: i64) -> u32 {
    if t == 0 {
        0
    } else {
        (t + MAC_EPOCH_OFFSET) as u32
    }
}

fn mhod_header(len_total: usize, typ: u32) -> Vec<u8> {
    let mut h = vec![0u8; 24];
    h[0..4].copy_from_slice(b"mhod");
    put_u32(&mut h, 4, 24);
    put_u32(&mut h, 8, len_total as u32);
    put_u32(&mut h, 12, typ);
    h
}

pub fn string_mhod(typ: u32, s: &str) -> Chunk {
    let data: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let mut body = Vec::with_capacity(16 + data.len());
    for v in [1u32, data.len() as u32, 1, 0] {
        body.extend(v.to_le_bytes());
    }
    body.extend(&data);
    Chunk::new(
        b"mhod",
        mhod_header(24 + 16 + data.len(), typ),
        Vec::new(),
        body,
    )
}

pub fn mhit(t: &Track, id_0x24: &[u8]) -> Chunk {
    let mut h = vec![0u8; 0x248];
    h[0..4].copy_from_slice(b"mhit");
    put_u32(&mut h, 4, 0x248);
    put_u32(&mut h, 0x10, t.id);
    put_u32(&mut h, 0x14, 1); // visible
    let mut ft = t.filetype;
    ft.reverse(); // 'MP3 ' as LE u32
    h[0x18..0x1C].copy_from_slice(&ft);
    h[0x1C] = t.vbr as u8; // type1
    h[0x1D] = (&t.filetype == b"MP3 ") as u8; // type2
    h[0x1E] = t.compilation as u8;
    h[0x1F] = t.rating.min(100) as u8;
    // Apple's player sizes its read-ahead from these, so a decoded file must
    // describe the PCM it actually receives.
    let (mut size, mut bitrate, mut rate) =
        (t.size.min(u32::MAX as u64) as u32, t.bitrate, t.samplerate);
    if t.stream_rate != 0 {
        rate = t.stream_rate;
        bitrate = rate * t.stream_channels * 16 / 1000;
        let pcm = 44 + t.length_ms as u64 * rate as u64 / 1000 * t.stream_channels as u64 * 2;
        size = pcm.min(u32::MAX as u64) as u32;
    }
    put_u32(&mut h, 0x20, mac(t.mtime));
    put_u32(&mut h, 0x24, size);
    put_u32(&mut h, 0x28, t.length_ms);
    put_u32(&mut h, 0x2C, t.track_nr);
    put_u32(&mut h, 0x30, t.tracks);
    put_u32(&mut h, 0x34, t.year);
    put_u32(&mut h, 0x38, bitrate);
    put_u32(&mut h, 0x3C, rate.wrapping_shl(16));
    put_u32(&mut h, 0x50, t.playcount);
    put_u32(&mut h, 0x54, t.playcount);
    put_u32(&mut h, 0x58, mac(t.last_played));
    put_u32(&mut h, 0x5C, t.disc_nr);
    put_u32(&mut h, 0x60, t.discs);
    put_u32(
        &mut h,
        0x68,
        mac(if t.added != 0 { t.added } else { t.mtime }),
    ); // date added
    put_u32(&mut h, 0x6C, t.bookmark_ms);
    put_u64(&mut h, 0x70, t.dbid);
    // 0x78 'checked': libgpod stores 0 = checkmark on, so leave it zero
    put_u16(&mut h, 0x7A, (t.bpm & 0xFFFF) as u16);
    put_u16(&mut h, 0x7C, (t.art_id != 0) as u16); // artwork count
    put_u32(&mut h, 0x80, if t.art_id != 0 { t.art_size } else { 0 });
    h[0xA4] = if t.art_id != 0 { 1 } else { 2 }; // has artwork: 1 yes, 2 no
    h[0x88..0x8C].copy_from_slice(&(rate as f32).to_le_bytes());
    put_u32(&mut h, 0x9C, t.skipcount);
    put_u32(&mut h, 0xA0, mac(t.last_skipped));
    put_u64(&mut h, 0xA8, t.dbid); // dbid2
    put_u32(&mut h, MEDIA_TYPE, 1); // audio
    if t.podcast {
        put_u32(&mut h, MEDIA_TYPE, PODCAST);
        put_u32(&mut h, RELEASED, mac(t.released));
        h[0xA5] = 1; // skipped when shuffling
        h[0xA6] = 1; // remembers its place
        h[0xA7] = 1; // Now Playing shows the podcast
        h[0xB2] = if t.playcount > 0 { 1 } else { 2 }; // 2 = the unplayed dot
    }
    put_u32(&mut h, 0x120, t.album_id);
    h[0x124..0x12C].copy_from_slice(&id_0x24[..8]);
    put_u32(&mut h, 0x12C, size);
    put_u64(&mut h, 0x134, 0x8080_8080_8080);
    put_u32(&mut h, 0x160, t.art_id); // mhii link into the ArtworkDB
    put_u32(&mut h, 0x168, 1);
    let mut kids = vec![
        string_mhod(TITLE, &t.title),
        string_mhod(LOCATION, &t.ipod_path()),
        string_mhod(FILETYPE, &t.kind),
    ];
    for (typ, val) in [
        (ARTIST, &t.artist),
        (ALBUM, &t.album),
        (GENRE, &t.genre),
        (COMPOSER, &t.composer),
        (GROUPING, &t.grouping),
        (ALBUM_ARTIST, &t.album_artist),
        (DESCRIPTION, &t.description),
    ] {
        if !val.is_empty() {
            kids.push(string_mhod(typ, val));
        }
    }
    Chunk::new(b"mhit", h, kids, Vec::new())
}

pub fn mhia(album_id: u32, album: &str, artist: &str, sql_id: u64) -> Chunk {
    let mut h = vec![0u8; 88];
    h[0..4].copy_from_slice(b"mhia");
    put_u32(&mut h, 4, 88);
    put_u32(&mut h, 0x10, album_id);
    put_u64(&mut h, 0x14, sql_id);
    put_u32(&mut h, 0x1C, 2);
    let mut kids = Vec::new();
    if !album.is_empty() {
        kids.push(string_mhod(ALBUM_ALBUM, album));
    }
    if !artist.is_empty() {
        kids.push(string_mhod(ALBUM_ARTIST_MHIA, artist));
    }
    Chunk::new(b"mhia", h, kids, Vec::new())
}

pub fn mhip(track_id: u32, pos: u32) -> Chunk {
    let mut h = vec![0u8; 76];
    h[0..4].copy_from_slice(b"mhip");
    put_u32(&mut h, 4, 76);
    put_u32(&mut h, 0x14, 0); // item id
    put_u32(&mut h, 0x18, track_id);
    let mut body = pos.to_le_bytes().to_vec();
    body.extend([0u8; 16]);
    let pos_mhod = Chunk::new(b"mhod", mhod_header(44, PLAYLIST_POS), Vec::new(), body);
    Chunk::new(b"mhip", h, vec![pos_mhod], Vec::new())
}

// Sort indexes (mhod 52): each lists every track's position in the track list,
// in one browse order. Official RepriseOS (Apple 2.0.5) needs them: without
// them the library browses, but starting playback crashes in the audio engine's
// end-of-stream task (NULL object at 0x22004FA8). The set, its order and which
// ones carry a jump table follow what Finder writes for a Classic.
const SORT_INDEXES: [(u32, bool); 10] = [
    (0x03, true),  // title
    (0x05, true),  // artist, album, disc, track
    (0x04, true),  // album, disc, track
    (0x07, true),  // genre, artist, album, disc, track
    (0x12, true),  // composer, album, disc, track
    (0x23, false), // album artist, album, disc, track
    (0x24, false), // album artist or artist, album, disc, track
    (0x1D, true),  // title, ties by album (the three variants Finder writes are identical)
    (0x1E, false),
    (0x1F, false),
];

/// Text in Finder's index order: leading punctuation is skipped, then names
/// that start with a digit come after all others and empty ones last; within a
/// group, the firmware's collation (case- and accent-insensitive).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct TextKey(u8, collate::Key);

fn text_key(s: &str) -> TextKey {
    // Unicode dashes and quotes sort as their ASCII forms (before letters),
    // not by code point (after every Latin letter).
    let s: String = s
        .chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{2032}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201F}' | '\u{2033}' => '"',
            '\u{2026}' => '.',
            c => c,
        })
        .collect();
    let rest = s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let group = match rest.chars().next() {
        None => 2,
        Some(c) if c.is_numeric() => 1,
        Some(_) => 0,
    };
    TextKey(group, collate::key(rest))
}

/// Scroll letter, as Finder writes it: A-Z, '0' for anything else (digits,
/// kana, symbols), 0 for an empty name.
fn text_letter(k: &TextKey) -> u16 {
    match k.0 {
        0 => match collate::jump_letter(&k.1) {
            l @ 0x41..=0x5A => l,
            _ => b'0' as u16,
        },
        1 => b'0' as u16,
        _ => 0,
    }
}

/// One part of a sort key: text or a number.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    N(u32),
    T(TextKey),
}

fn sort_key(sort_type: u32, t: &Track) -> Vec<Part> {
    let txt = |s: &str| Part::T(text_key(s));
    // Album, disc (0 counts as 1), track, title. Album-first sorts also part an
    // album name by album artist, one without an album artist last; sorts by an
    // artist do not.
    let disc = Part::N(t.disc_nr.max(1));
    let album: Vec<Part> = if matches!(sort_type, 0x04 | 0x23) {
        vec![
            txt(&t.album),
            txt(&t.album_artist),
            disc,
            Part::N(t.track_nr),
            txt(&t.title),
        ]
    } else {
        vec![txt(&t.album), disc, Part::N(t.track_nr), txt(&t.title)]
    };
    let mut k = match sort_type {
        0x03 => vec![txt(&t.title), txt(&t.artist), txt(&t.album)],
        0x1D..=0x1F => vec![txt(&t.title), txt(&t.album), txt(&t.artist)],
        0x05 => vec![txt(&t.artist)],
        0x07 => vec![txt(&t.genre), txt(&t.artist)],
        0x12 => vec![txt(&t.composer)],
        0x23 => vec![txt(&t.album_artist)],
        0x24 => vec![txt(if t.album_artist.is_empty() {
            &t.artist
        } else {
            &t.album_artist
        })],
        _ => Vec::new(), // 0x04: album first
    };
    if !matches!(sort_type, 0x03 | 0x1D | 0x1E | 0x1F) {
        k.extend(album);
    }
    k
}

/// Track positions (indexes into `tracks`) in this sort's order.
fn sort_order(sort_type: u32, tracks: &[Track]) -> Vec<u32> {
    let mut keyed: Vec<(Vec<Part>, u32)> = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| (sort_key(sort_type, t), i as u32))
        .collect();
    keyed.sort();
    keyed.into_iter().map(|(_, i)| i).collect()
}

fn index_mhod(sort_type: u32, tracks: &[Track]) -> Chunk {
    let order = sort_order(sort_type, tracks);
    let mut body = Vec::with_capacity(48 + 4 * order.len());
    body.extend(sort_type.to_le_bytes());
    body.extend((order.len() as u32).to_le_bytes());
    body.extend([0u8; 40]);
    for i in &order {
        body.extend(i.to_le_bytes());
    }
    Chunk::new(
        b"mhod",
        mhod_header(24 + body.len(), LIB_INDEX),
        Vec::new(),
        body,
    )
}

// Jump tables (mhod 53): the scroll letter comes from them. Without one the
// firmware makes only Latin letters. Positions count tracks in the matching
// sort index's order, which is by the primary field first, so sorting by that
// field with text_key gives the same group starts.
fn jump_field(sort_type: u32) -> fn(&Track) -> &str {
    match sort_type {
        0x04 => |t| &t.album,
        0x05 => |t| &t.artist,
        0x07 => |t| &t.genre,
        0x12 => |t| &t.composer,
        _ => |t| &t.title,
    }
}

fn jump_mhod(sort_type: u32, field: fn(&Track) -> &str, tracks: &[Track]) -> Chunk {
    let mut keys: Vec<TextKey> = tracks.iter().map(|t| text_key(field(t))).collect();
    keys.sort();
    let mut entries: Vec<(u16, u32, u32)> = Vec::new();
    if sort_type == 0x1D {
        // Finder writes this one as a single group without a letter.
        keys.clear();
        if !tracks.is_empty() {
            entries.push((0, 0, tracks.len() as u32));
        }
    }
    for (pos, k) in keys.iter().enumerate() {
        let letter = text_letter(k);
        match entries.last_mut() {
            Some(e) if e.0 == letter => e.2 += 1,
            _ => entries.push((letter, pos as u32, 1)),
        }
    }
    let mut body = Vec::with_capacity(16 + 12 * entries.len());
    body.extend(sort_type.to_le_bytes());
    body.extend((entries.len() as u32).to_le_bytes());
    body.extend([0u8; 8]);
    for (letter, start, count) in &entries {
        body.extend(letter.to_le_bytes());
        body.extend(0u16.to_le_bytes());
        body.extend(start.to_le_bytes());
        body.extend(count.to_le_bytes());
    }
    Chunk::new(
        b"mhod",
        mhod_header(24 + body.len(), LIB_JUMPTABLE),
        Vec::new(),
        body,
    )
}

/// Refill a master playlist (mhyp) with every track, fresh sort indexes and
/// jump tables, keeping its other mhods (name, view settings). With
/// `same_indexes`, only the kinds of index it had: early iPods know fewer.
fn rebuild_master(pl: &mut Chunk, tracks: &[Track], same_indexes: bool) {
    let had: HashSet<u32> = pl
        .find(b"mhod")
        .filter(|c| c.get_u32(12) == LIB_INDEX && c.body.len() >= 4)
        .map(|c| u32_at(&c.body, 0))
        .collect();
    let kept: Vec<Chunk> = pl
        .children
        .iter()
        .filter(|c| c.is(b"mhod") && !matches!(c.get_u32(12), LIB_INDEX | LIB_JUMPTABLE))
        .cloned()
        .collect();
    let mut children = kept;
    for (st, jump) in SORT_INDEXES {
        if same_indexes && !had.contains(&st) {
            continue;
        }
        children.push(index_mhod(st, tracks));
        if jump {
            children.push(jump_mhod(st, jump_field(st), tracks));
        }
    }
    for (pos, t) in tracks.iter().enumerate() {
        children.push(mhip(t.id, pos as u32));
    }
    pl.children = children;
}

fn is_master(pl: &Chunk) -> bool {
    pl.header.len() > 0x14 && pl.header[0x14] == 1
}
const MEDIA_TYPE: usize = 0xD0;
const RELEASED: usize = 0x8C;
/// Set for a podcast, and with the video bit for a video podcast.
const PODCAST: u32 = 4;

fn text_of(c: &Chunk, typ: u32) -> String {
    let Some(m) = c.find(b"mhod").find(|m| m.get_u32(12) == typ) else {
        return String::new();
    };
    let len = m.body.get(4..8).map_or(0, |_| u32_at(&m.body, 4) as usize);
    let end = (16 + len).min(m.body.len());
    let units: Vec<u16> = m
        .body
        .get(16..end)
        .unwrap_or_default()
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// A track's file, relative to the iPod root and '/'-separated.
pub fn location_of(mhit: &Chunk) -> String {
    text_of(mhit, LOCATION)
        .trim_start_matches(':')
        .replace(':', "/")
}

/// An episode this app put on the iPod, for its iTunesDB.
#[derive(Clone, Debug, Default)]
pub struct Episode {
    /// Relative to the iPod root, '/'-separated.
    pub path: String,
    pub title: String,
    pub show: String,
    pub author: String,
    pub description: String,
    /// Unix seconds; 0 = unknown.
    pub published: i64,
    /// Folder with the podcast's `cover.jpg`.
    pub cover_dir: Option<PathBuf>,
}

impl Episode {
    /// What the feed says goes before what the file's tags say.
    pub fn track(&self, t: &TagInfo, size: u64, mtime: i64) -> Track {
        let mut track = track_from_tags(&self.path, t, size, mtime);
        track.podcast = true;
        track.released = self.published;
        for (to, from) in [
            (&mut track.title, &self.title),
            (&mut track.album, &self.show),
            (&mut track.artist, &self.author),
        ] {
            if !from.is_empty() {
                to.clone_from(from);
            }
        }
        // the podcast is one album, whoever an episode's tags credit
        track.album_artist.clear();
        track.compilation = false;
        track.genre = "Podcast".into();
        track.description = self.description.chars().take(2000).collect();
        track
    }
}

/// The podcasts in the iTunesDB, Finder's and this app's. Those there already
/// are carried over as they are, with their plays and places.
#[derive(Default)]
pub struct Podcasts {
    pub mhits: Vec<Chunk>,
    /// Their ids in the old database -> in the new one.
    ids: HashMap<u32, u32>,
    /// Their ids in the new database.
    live: HashSet<u32>,
    /// The old ids of all there were, the ones whose files are gone too, but
    /// for ids a song has as well.
    old: HashSet<u32>,
    /// The old ids of those the master playlist lists. iTunes 12 puts them
    /// there; this app does not.
    in_master: HashSet<u32>,
    /// How many of `mhits`, from the first, the master playlist lists.
    listed: usize,
    /// The iPod has no Podcasts menu (`by_show`).
    no_menu: bool,
    /// Lowercase paths of those with a playlist per show.
    by_show: HashSet<String>,
    /// Lowercase paths of this app's.
    mine: HashSet<String>,
}

impl Podcasts {
    pub fn of(db: &ITunesDb) -> Self {
        let podcast = |m: &&&Chunk| m.header.len() >= 0x164 && m.get_u32(MEDIA_TYPE) & PODCAST != 0;
        let mhits: Vec<Chunk> = db
            .tracks()
            .iter()
            .filter(podcast)
            .map(|m| (*m).clone())
            .collect();
        // an id a song has too says nothing of which is meant
        let songs: HashSet<u32> = db
            .tracks()
            .iter()
            .filter(|m| !podcast(m))
            .map(|m| m.get_u32(0x10))
            .collect();
        let old: HashSet<u32> = mhits
            .iter()
            .map(|m| m.get_u32(0x10))
            .filter(|id| !songs.contains(id))
            .collect();
        let sections = db.sections();
        let in_master = [2, 3]
            .iter()
            .filter_map(|st| db.root.children[*sections.get(st)?].children.first())
            .flat_map(|list| list.children.iter().filter(|p| is_master(p)))
            .flat_map(|master| master.find(b"mhip"))
            .map(|item| item.get_u32(0x18))
            .filter(|id| old.contains(id))
            .collect();
        Self {
            mhits,
            old,
            in_master,
            ..Default::default()
        }
    }

    /// Those the master playlist lists, as far as its sort indexes go.
    fn master_tracks(&self) -> Vec<Track> {
        let track = |m: &Chunk| Track {
            id: m.get_u32(0x10),
            title: text_of(m, TITLE),
            artist: text_of(m, ARTIST),
            album: text_of(m, ALBUM),
            album_artist: text_of(m, ALBUM_ARTIST),
            genre: text_of(m, GENRE),
            composer: text_of(m, COMPOSER),
            track_nr: m.get_u32(0x2C),
            disc_nr: m.get_u32(0x5C),
            ..Default::default()
        };
        self.mhits[..self.listed].iter().map(track).collect()
    }

    /// For an iPod without a Podcasts menu: episodes are found among the
    /// songs, in a playlist per show, and under Composers, where the show
    /// stands. `mine` are the lowercase paths of this app's episodes; with
    /// `all`, those iTunes put there are listed so too. Call it before
    /// `number_from`.
    pub fn by_show(&mut self, mine: &HashSet<String>, all: bool) {
        self.no_menu = true;
        self.mine.clone_from(mine);
        for m in &mut self.mhits {
            let path = location_of(m).to_lowercase();
            let show = Self::show_of(m);
            let composer = text_of(m, COMPOSER);
            let is_mine = mine.contains(&path);
            if show.is_empty() {
                // nothing to list it under
            } else if is_mine || (all && composer.is_empty()) {
                set_text(m, COMPOSER, &show);
            } else if !all && composer == show {
                set_text(m, COMPOSER, ""); // from when they were listed too
            }
            if is_mine || all {
                self.by_show.insert(path);
            }
        }
    }

    /// Gives the episodes listed by show their real dates, where the database
    /// has none or only 1 January of the year, which iTunes writes when it
    /// can't read the date in the file. `date_of` reads it, by path.
    pub fn date_by_file(&mut self, date_of: impl Fn(&str) -> Option<i64>) {
        for m in &mut self.mhits {
            let path = location_of(m);
            if !self.by_show.contains(&path.to_lowercase()) {
                continue;
            }
            let new_year = format!("{:04}-01-01T00:00:00Z", m.get_u32(0x34));
            let new_year = crate::podcast::xml::date(&new_year).map_or(0, mac);
            if [0, new_year].contains(&m.get_u32(RELEASED)) {
                if let Some(date) = date_of(&path) {
                    m.set_u32(RELEASED, mac(date));
                }
            }
        }
    }

    /// Numbers the episodes of each show listed by show from 1, the newest:
    /// Composers, Artists and Albums list an album by disc and track number.
    /// They also part an album by album artist, those without one last, and
    /// iTunes writes one where this app has none: each show gets a single one.
    fn number_newest_first(&mut self) {
        let mut shows: HashMap<String, Vec<&mut Chunk>> = HashMap::new();
        for m in &mut self.mhits {
            let show = Self::show_of(m).to_lowercase();
            if !show.is_empty() && self.by_show.contains(&location_of(m).to_lowercase()) {
                shows.entry(show).or_default().push(m);
            }
        }
        for mut episodes in shows.into_values() {
            episodes.sort_by_key(|m| newest_first(m));
            let mut credits: BTreeMap<String, usize> = BTreeMap::new();
            for m in &episodes {
                *credits.entry(text_of(m, ALBUM_ARTIST)).or_default() += 1;
            }
            credits.remove("");
            let most = credits.into_iter().max_by_key(|(_, n)| *n);
            let album_artist = most.map(|(name, _)| name).unwrap_or_default();
            for (nr, m) in (1..).zip(episodes) {
                if text_of(m, ALBUM_ARTIST) != album_artist {
                    set_text(m, ALBUM_ARTIST, &album_artist);
                }
                m.set_u32(0x2C, nr);
                for total_or_disc in [0x30, 0x5C, 0x60] {
                    m.set_u32(total_or_disc, 0);
                }
            }
        }
    }

    /// Takes out playlists made elsewhere that only repeat the one of a show:
    /// all its episodes, or all but those this app added since. Returns their
    /// names. Call it after `apply_tracks`.
    pub fn drop_repeats(&self, db: &mut ITunesDb) -> Vec<String> {
        let mut shows: HashMap<String, [HashSet<u32>; 2]> = HashMap::new();
        for m in &self.mhits {
            let path = location_of(m).to_lowercase();
            let show = Self::show_of(m).to_lowercase();
            if show.is_empty() || !self.by_show.contains(&path) {
                continue;
            }
            let [all, theirs] = shows.entry(show).or_default();
            all.insert(m.get_u32(0x10));
            if !self.mine.contains(&path) {
                theirs.insert(m.get_u32(0x10));
            }
        }
        let mut names = Vec::new();
        for section in [2, 3] {
            let Some(list) = db.section_list(section) else {
                continue;
            };
            let mut here = Vec::new();
            list.children.retain(|p| {
                if is_master(p) || is_podcasts(p) || is_genius_mix(p) || is_show_playlist(p) {
                    return true;
                }
                let holds: HashSet<u32> = p.find(b"mhip").map(|c| c.get_u32(0x18)).collect();
                let repeats = !holds.is_empty() && shows.values().flatten().any(|s| *s == holds);
                if repeats {
                    here.push(text_of(p, TITLE));
                }
                !repeats
            });
            // both sections list the same playlists
            if here.len() > names.len() {
                names = here;
            }
        }
        names
    }

    /// The playlist of each show, newest episode first.
    fn show_playlists(&self, master: &Chunk) -> Vec<Chunk> {
        let mut shows: BTreeMap<String, Vec<&Chunk>> = BTreeMap::new();
        for m in &self.mhits {
            let show = Self::show_of(m);
            if !show.is_empty() && self.by_show.contains(&location_of(m).to_lowercase()) {
                shows.entry(show.to_lowercase()).or_default().push(m);
            }
        }
        shows
            .into_values()
            .map(|mut episodes| {
                episodes.sort_by_key(|m| newest_first(m));
                let name = format!("Podcast: {}", Self::show_of(episodes[0]));
                let ids: Vec<u32> = episodes.iter().map(|m| m.get_u32(0x10)).collect();
                let mut pl = playlist(master, &name, &ids);
                put_u64(&mut pl.header, 0x1C, show_pid(&name));
                pl
            })
            .collect()
    }

    /// Adds an episode the database does not have yet. `number_from` gives it
    /// its id.
    pub fn add(&mut self, track: &Track, id_0x24: &[u8]) {
        self.mhits.push(mhit(track, id_0x24));
    }

    /// Plays and place (ms) of each, by lowercase path.
    pub fn places(&self) -> HashMap<String, (u32, u64)> {
        let place = |m: &Chunk| (m.get_u32(0x50), u64::from(m.get_u32(0x6C)));
        self.mhits
            .iter()
            .map(|m| (location_of(m).to_lowercase(), place(m)))
            .collect()
    }

    /// Adds what was played on the iPod since the database was written.
    pub fn played(&mut self, id: u32, pc: &super::playcounts::PlayCount) -> bool {
        let Some(m) = self.mhits.iter_mut().find(|m| m.get_u32(0x10) == id) else {
            return false;
        };
        if pc.plays > 0 {
            let plays = m.get_u32(0x50) + pc.plays;
            m.set_u32(0x50, plays);
            m.set_u32(0x54, plays);
            m.header[0xB2] = 1; // no longer new
        }
        if pc.last_played > 0 {
            m.set_u32(0x58, mac(pc.last_played));
        }
        if pc.bookmark_ms != 0 || pc.plays > 0 {
            m.set_u32(0x6C, pc.bookmark_ms);
        }
        if let Some(r) = pc.rating {
            m.header[0x1F] = r.min(100) as u8;
        }
        true
    }

    /// Numbers them after the songs. Finder and this app each number tracks
    /// their own way, so their old ids may be a song's.
    pub fn number_from(&mut self, first: u32) {
        // the master playlist's come first, right after the songs: its sort
        // indexes count positions in the track list
        let (in_master, by_show) = (&self.in_master, &self.by_show);
        let listed = |m: &Chunk| {
            in_master.contains(&m.get_u32(0x10)) || by_show.contains(&location_of(m).to_lowercase())
        };
        self.mhits.sort_by_cached_key(|m| !listed(m));
        self.listed = self.mhits.iter().filter(|m| listed(m)).count();
        for (id, m) in (first..).zip(&mut self.mhits) {
            let old = m.get_u32(0x10);
            if old != 0 {
                self.ids.insert(old, id);
            }
            self.live.insert(id);
            m.set_u32(0x10, id);
        }
        self.number_newest_first();
    }

    /// The new id of a track of the old database; None for an episode that is
    /// gone. Only episodes change theirs.
    pub fn id_now(&self, id: u32) -> Option<u32> {
        if self.old.contains(&id) {
            self.ids.get(&id).copied()
        } else {
            Some(id)
        }
    }

    pub fn show_of(mhit: &Chunk) -> String {
        text_of(mhit, ALBUM)
    }

    /// Points one at its picture in the ArtworkDB, which is written anew.
    pub fn set_art(mhit: &mut Chunk, link: Option<(u32, u32)>) {
        let (id, size) = link.unwrap_or_default();
        put_u16(&mut mhit.header, 0x7C, (id != 0) as u16);
        put_u32(&mut mhit.header, 0x80, size);
        mhit.header[0xA4] = if id != 0 { 1 } else { 2 };
        put_u32(&mut mhit.header, 0x160, id);
    }
}

fn newest_first(m: &Chunk) -> (std::cmp::Reverse<u32>, u32) {
    (std::cmp::Reverse(m.get_u32(RELEASED)), m.get_u32(0x10))
}

/// Replaces one of a track's texts; an empty one is left out.
fn set_text(m: &mut Chunk, typ: u32, text: &str) {
    let of_type = |c: &Chunk| c.is(b"mhod") && c.get_u32(12) == typ;
    let at = m.children.iter().position(of_type);
    m.children.retain(|c| !of_type(c));
    if !text.is_empty() {
        let at = at.unwrap_or(m.children.len());
        m.children.insert(at, string_mhod(typ, text));
    }
}

/// The Podcasts playlist as iTunes writes it: in section 2 a flat list, in
/// section 3, which the Podcasts menu reads, each podcast has a heading its
/// episodes point at, newest first. `old` is the one it replaces.
fn podcasts_playlist(master: &Chunk, old: Option<&Chunk>, mhits: &[Chunk], grouped: bool) -> Chunk {
    let mut pl = match old {
        Some(old) => old.clone(),
        None => {
            let mut pl = playlist(master, "Podcasts", &[]);
            put_u16(&mut pl.header, 0x2A, 1);
            pl
        }
    };
    pl.children.retain(|c| !c.is(b"mhip"));
    let mut shows: BTreeMap<String, Vec<&Chunk>> = BTreeMap::new();
    for m in mhits {
        shows
            .entry(Podcasts::show_of(m).to_lowercase())
            .or_default()
            .push(m);
    }
    // headings and entries are numbered after the tracks
    let mut next = mhits.iter().map(|m| m.get_u32(0x10)).max().unwrap_or(0) + 1;
    let mut number = || {
        next += 1;
        next - 1
    };
    let mut pos = 0;
    for episodes in shows.values_mut() {
        episodes.sort_by_key(|m| newest_first(m));
        let mut group = 0;
        if grouped {
            group = number();
            let mut heading = mhip(0, 0);
            heading.set_u32(0x10, 0x100);
            heading.set_u32(0x14, group);
            heading.children = vec![string_mhod(TITLE, &Podcasts::show_of(episodes[0]))];
            pl.children.push(heading);
        }
        for m in episodes {
            let mut item = mhip(m.get_u32(0x10), pos);
            if grouped {
                item.set_u32(0x14, number());
                item.set_u32(0x20, group);
            }
            pl.children.push(item);
            pos += 1;
        }
    }
    pl
}

/// Removes a podcast's heading once none of its episodes are left.
fn drop_empty_groups(pl: &mut Chunk) {
    let used: HashSet<u32> = pl
        .find(b"mhip")
        .filter(|c| c.get_u32(0x10) == 0)
        .map(|c| c.get_u32(0x20))
        .collect();
    pl.children
        .retain(|c| !c.is(b"mhip") || c.get_u32(0x10) == 0 || used.contains(&c.get_u32(0x14)));
}

fn is_podcasts(pl: &Chunk) -> bool {
    pl.header.len() > 0x2C && u32_at(&pl.header, 0x28) >> 16 == 1
}
fn is_genius_mix(pl: &Chunk) -> bool {
    pl.header.len() > 0x52 && pl.header[0x52] == GENIUS_MIX_KIND
}

/// Stable persistent id per playlist name.
fn playlist_pid(name: &str) -> u64 {
    let d = Sha1::digest(name.as_bytes());
    u64::from_le_bytes(d[..8].try_into().unwrap())
}

/// The id of a show's playlist. It tells that one from any other playlist of
/// the same name.
fn show_pid(name: &str) -> u64 {
    playlist_pid(&format!("podcast show\n{name}"))
}

pub(crate) fn is_show_playlist(pl: &Chunk) -> bool {
    pl.header.len() >= 0x24 && pl.header[0x1C..0x24] == show_pid(&text_of(pl, TITLE)).to_le_bytes()
}

/// A plain (non-smart) playlist, shaped like the master playlist.
fn playlist(master: &Chunk, name: &str, track_ids: &[u32]) -> Chunk {
    let mut h = master.header.clone();
    h[0x14] = 0; // not the master playlist
    put_u64(&mut h, 0x1C, playlist_pid(name));
    let mut kids = vec![string_mhod(TITLE, name)];
    kids.extend(
        master
            .children
            .iter()
            .filter(|c| c.is(b"mhod") && c.get_u32(12) == PLAYLIST_POS)
            .cloned(),
    );
    for (n, id) in track_ids.iter().enumerate() {
        kids.push(mhip(*id, n as u32));
    }
    Chunk::new(b"mhyp", h, kids, Vec::new())
}

/// Small deterministic-or-random 64-bit generator (splitmix64).
pub struct Rng(u64);

impl Rng {
    pub fn seeded(seed: u64) -> Self {
        Self(seed)
    }
    pub fn from_entropy() -> Self {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let local = 0u8;
        Self(t ^ (std::process::id() as u64).rotate_left(32) ^ (&local as *const u8 as u64))
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// A non-zero 63-bit id (fits SQLite's signed INTEGER).
    pub fn id63(&mut self) -> u64 {
        loop {
            let v = self.next_u64() >> 1;
            if v != 0 {
                return v;
            }
        }
    }
}

/// Replace the library in `db` with `tracks`; every other record is kept.
///
/// `playlists` (name, track ids), when given, replaces every non-master playlist
/// except Genius Mixes and those holding podcasts. Without it, existing user
/// playlists are kept, minus tracks that no longer exist. `same_indexes`: see
/// `rebuild_master`. Returns the tracks in the order written.
pub fn apply_tracks(
    db: &mut ITunesDb,
    mut tracks: Vec<Track>,
    rng: &mut Rng,
    playlists: Option<&[(String, Vec<u32>)]>,
    podcasts: &Podcasts,
    same_indexes: bool,
) -> Result<Vec<Track>> {
    if db.root.header.len() < 0x2C {
        bail!("mhbd header too short");
    }
    let id_0x24 = db.root.header[0x24..0x2C].to_vec();
    let mut next_id = tracks.iter().map(|t| t.id).max().unwrap_or(0).max(999) + 1;
    for t in &mut tracks {
        if t.id == 0 {
            t.id = next_id;
            next_id += 1;
        }
        if t.dbid == 0 {
            t.dbid = rng.id63();
        }
    }
    // The firmware finds tracks by binary search on their ID, so records must be
    // in ascending ID order; any track out of order is silently left out.
    tracks.sort_by_key(|t| t.id);
    if tracks.windows(2).any(|w| w[0].id == w[1].id) {
        bail!("duplicate track IDs");
    }
    let mut albums: BTreeMap<(String, String), u32> = BTreeMap::new();
    let mut album_order: Vec<(String, String)> = Vec::new();
    let mut album_id = |key: (String, String)| {
        let n = albums.len() as u32 + 1;
        *albums.entry(key.clone()).or_insert_with(|| {
            album_order.push(key);
            n
        })
    };
    for t in &mut tracks {
        let key = (
            t.album.clone(),
            if t.album_artist.is_empty() {
                t.artist.clone()
            } else {
                t.album_artist.clone()
            },
        );
        t.album_id = album_id(key);
    }
    let mut kept_mhits = podcasts.mhits.clone();
    for m in &mut kept_mhits {
        let mut artist = text_of(m, ALBUM_ARTIST);
        if artist.is_empty() {
            artist = text_of(m, ARTIST);
        }
        let id = album_id((text_of(m, ALBUM), artist));
        m.set_u32(0x120, id);
    }

    let secs = db.sections();
    let Some(&tracks_sec) = secs.get(&1) else {
        bail!("the iTunesDB has no tracks section");
    };
    // podcasts last: the sort indexes count from the first song
    let mut mhits: Vec<Chunk> = tracks.iter().map(|t| mhit(t, &id_0x24)).collect();
    mhits.extend(kept_mhits);
    if mhits
        .windows(2)
        .any(|w| w[0].get_u32(0x10) >= w[1].get_u32(0x10))
    {
        bail!("track IDs out of order");
    }
    match db.root.children[tracks_sec].children.first_mut() {
        Some(list) if list.is(b"mhlt") => list.children = mhits,
        _ => bail!("the tracks section has no track list"),
    }
    if let Some(&i) = secs.get(&4) {
        if let Some(list) = db.root.children[i].children.first_mut() {
            list.children = album_order
                .iter()
                .map(|key| mhia(albums[key], &key.0, &key.1, rng.id63()))
                .collect();
        }
    }
    let mut ids: HashSet<u32> = tracks.iter().map(|t| t.id).collect();
    ids.extend(&podcasts.live);
    let mut in_master = tracks.clone();
    in_master.extend(podcasts.master_tracks());
    // iTunes 12 lists podcasts in section 3 only: left so until there are new
    let listed_in = |st: u32| {
        secs.get(&st)
            .and_then(|&i| db.root.children[i].children.first())
            .is_some_and(|list| list.children.iter().any(is_podcasts))
    };
    // or always so where no menu reads it: Playlists would show it
    let none_new = listed_in(3) && podcasts.ids.len() == podcasts.mhits.len();
    let only_grouped = !listed_in(2) && (podcasts.no_menu || none_new);
    for st in [2u32, 3] {
        let Some(&i) = secs.get(&st) else { continue };
        let Some(list) = db.root.children[i].children.first_mut() else {
            continue;
        };
        if !list.children.iter().any(is_master) {
            bail!("playlist section {st} has no master playlist");
        }
        // written anew below
        list.children
            .retain(|p| is_master(p) || !is_show_playlist(p));
        let Some(mi) = list.children.iter().position(is_master) else {
            continue;
        };
        for pl in list.children.iter_mut().filter(|p| is_podcasts(p)) {
            // a removed episode's old id may be another one's new id
            pl.children.retain(|c| {
                !c.is(b"mhip")
                    || c.get_u32(0x10) != 0
                    || podcasts.ids.contains_key(&c.get_u32(0x18))
            });
            drop_empty_groups(pl);
            // the titles of headings that versions up to 0.2.0 took for its own
            let mut titles = 0;
            pl.children.retain(|c| {
                let title = c.is(b"mhod") && c.get_u32(12) == TITLE;
                titles += usize::from(title);
                !title || titles == 1
            });
        }
        // nor may it stand for that one in any other playlist
        for pl in list.children.iter_mut() {
            pl.children.retain(|c| {
                let id = if c.is(b"mhip") { c.get_u32(0x18) } else { 0 };
                !podcasts.old.contains(&id) || podcasts.ids.contains_key(&id)
            });
        }
        for item in list
            .children
            .iter_mut()
            .flat_map(|p| &mut p.children)
            .filter(|c| c.is(b"mhip"))
        {
            if let Some(&id) = podcasts.ids.get(&item.get_u32(0x18)) {
                item.set_u32(0x18, id);
            }
        }
        // a podcast is not a song: only its own list has it, unless iTunes
        // put it here too
        rebuild_master(&mut list.children[mi], &in_master, same_indexes);
        let master = list.children[mi].clone();
        let mut mixes: Vec<Chunk> = list
            .children
            .iter()
            .filter(|p| is_genius_mix(p))
            .cloned()
            .collect();
        let mut shows: Vec<Chunk> = list
            .children
            .iter()
            .filter(|p| is_podcasts(p) && !podcasts.mhits.is_empty())
            .cloned()
            .collect();
        let mut kept: Vec<Chunk> = match playlists {
            // the playlists given replace all others, in both lists: the iPod
            // Classic firmware's Playlists menu reads section 3 (iTunes writes
            // the same playlists there, with podcasts grouped)
            Some(pls) => {
                let has_podcasts = |p: &Chunk| {
                    let mut items = p.find(b"mhip");
                    items.any(|c| podcasts.live.contains(&c.get_u32(0x18)))
                };
                // not in the library's playlists, so these can't be written
                // again
                let others = list.children.iter().enumerate().filter(|(j, p)| {
                    *j != mi && !is_podcasts(p) && !is_genius_mix(p) && has_podcasts(p)
                });
                pls.iter()
                    .map(|(name, ids)| playlist(&master, name, ids))
                    .chain(others.map(|(_, p)| p.clone()))
                    .collect()
            }
            // keep user playlists
            None => list
                .children
                .iter()
                .enumerate()
                .filter(|(j, p)| *j != mi && !is_podcasts(p) && !is_genius_mix(p))
                .map(|(_, p)| p.clone())
                .collect(),
        };
        for pl in kept.iter_mut().chain(&mut mixes) {
            pl.children.retain(|c| {
                !c.is(b"mhip") || ids.contains(&c.get_u32(0x18)) || c.get_u32(0x10) != 0
            });
        }
        // episodes in no list yet: written anew, with all of them
        let listed: HashSet<u32> = shows
            .iter()
            .flat_map(|p| p.find(b"mhip"))
            .map(|c| c.get_u32(0x18))
            .collect();
        if (st != 2 || !only_grouped) && !podcasts.live.is_subset(&listed) {
            let mhits = &podcasts.mhits;
            shows = vec![podcasts_playlist(&master, shows.first(), mhits, st == 3)];
        }
        let by_show = podcasts.show_playlists(&master);
        let mut children = vec![master];
        children.extend(kept);
        children.extend(by_show);
        children.extend(mixes);
        // last, as tried on a real iPod
        children.extend(shows);
        list.children = children;
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipod::chunk::tests::template;

    fn track(loc: &str, title: &str, artist: &str, album: &str) -> Track {
        Track {
            location: loc.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            filetype: *b"MP3 ",
            kind: "MPEG audio file".into(),
            size: 1000,
            ..Default::default()
        }
    }

    fn strings(c: &Chunk, typ: u32) -> Vec<String> {
        c.find(b"mhod")
            .filter(|m| m.get_u32(12) == typ)
            .map(|m| {
                let n = u32_at(&m.body, 4) as usize;
                let units: Vec<u16> = m.body[16..16 + n]
                    .chunks(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            })
            .collect()
    }

    #[test]
    fn location_lowercases_only_the_extension() {
        let t = |loc: &str| Track {
            location: loc.into(),
            ..Default::default()
        };
        assert_eq!(t("Music/ZZ/TEST1.M4A").ipod_path(), ":Music:ZZ:TEST1.m4a");
        assert_eq!(t("Music/A.B/Song.Mp3").ipod_path(), ":Music:A.B:Song.mp3");
        assert_eq!(t("Music/Dir.X/noext").ipod_path(), ":Music:Dir.X:noext");
    }

    #[test]
    fn writes_sorted_tracks_albums_and_master() {
        let mut db = ITunesDb::from_bytes(&template()).unwrap();
        let mut b = track("Music/B/X/02.mp3", "Two", "B", "X");
        b.id = 1005;
        let tracks = vec![
            b,
            track("Music/A/Y/01.mp3", "One", "A", "Y"),
            track("Music/A/Y/02.mp3", "Uno", "A", "Y"),
        ];
        let out = apply_tracks(
            &mut db,
            tracks,
            &mut Rng::seeded(1),
            None,
            &Podcasts::default(),
            false,
        )
        .unwrap();
        assert_eq!(
            out.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![1005, 1006, 1007]
        );
        let bytes = db.to_bytes();
        let db = ITunesDb::from_bytes(&bytes).unwrap();
        let mhits = db.tracks();
        assert_eq!(mhits.len(), 3);
        assert_eq!(mhits[0].get_u32(0x10), 1005);
        assert_eq!(strings(mhits[0], LOCATION), vec![":Music:B:X:02.mp3"]);
        assert_eq!(&mhits[0].header[0x18..0x1C], b" 3PM");
        // Albums: (X, B) and (Y, A).
        let secs = db.sections();
        let albums = &db.root.children[secs[&4]].children[0];
        assert_eq!(albums.children.len(), 2);
        assert_eq!(mhits[1].get_u32(0x120), mhits[2].get_u32(0x120));
        // Master playlist: kept name, 10 sort indexes, 6 jump tables, 3 items, in both sections.
        for st in [2, 3] {
            let master = &db.root.children[secs[&st]].children[0].children[0];
            assert_eq!(strings(master, TITLE), vec!["iPod"]);
            let indexes: Vec<&Chunk> = master
                .find(b"mhod")
                .filter(|m| m.get_u32(12) == LIB_INDEX)
                .collect();
            assert_eq!(indexes.len(), 10);
            // Titles "Two", "One", "Uno" sort to positions 1, 0, 2.
            let title = indexes.iter().find(|m| u32_at(&m.body, 0) == 0x03).unwrap();
            assert_eq!(u32_at(&title.body, 4), 3);
            assert_eq!(u32_at(&title.header, 8) as usize, 72 + 4 * 3);
            let order: Vec<u32> = (0..3).map(|i| u32_at(&title.body, 48 + 4 * i)).collect();
            assert_eq!(order, vec![1, 0, 2]);
            assert_eq!(
                master
                    .find(b"mhod")
                    .filter(|m| m.get_u32(12) == LIB_JUMPTABLE)
                    .count(),
                6
            );
            assert_eq!(master.find(b"mhip").count(), 3);
            assert_eq!(master.get_u32(16), 3);
        }
    }

    #[test]
    fn playlists_replace_and_prune() {
        let mut db = ITunesDb::from_bytes(&template()).unwrap();
        let tracks = vec![track("Music/A/Y/01.mp3", "One", "A", "Y")];
        let pls = vec![("Mix".to_string(), vec![1000, 1000])];
        apply_tracks(
            &mut db,
            tracks.clone(),
            &mut Rng::seeded(2),
            Some(&pls),
            &Podcasts::default(),
            false,
        )
        .unwrap();
        let bytes = db.to_bytes();
        let mut db = ITunesDb::from_bytes(&bytes).unwrap();
        let secs = db.sections();
        let list = &db.root.children[secs[&2]].children[0];
        assert_eq!(list.children.len(), 2);
        assert_eq!(strings(&list.children[1], TITLE), vec!["Mix"]);
        assert_eq!(list.children[1].find(b"mhip").count(), 2);
        // the Classic firmware lists playlists from section 3: they must be there too
        let list3 = &db.root.children[secs[&3]].children[0];
        assert_eq!(list3.children.len(), 2);
        assert_eq!(strings(&list3.children[1], TITLE), vec!["Mix"]);
        assert_eq!(list3.children[1].find(b"mhip").count(), 2);
        // Next sync without a playlist folder: playlist kept, removed track pruned.
        let mut other = track("Music/B/Z/01.mp3", "Other", "B", "Z");
        other.id = 2000;
        apply_tracks(
            &mut db,
            vec![other],
            &mut Rng::seeded(3),
            None,
            &Podcasts::default(),
            false,
        )
        .unwrap();
        let list = &db.root.children[secs[&2]].children[0];
        assert_eq!(list.children.len(), 2);
        assert_eq!(list.children[1].find(b"mhip").count(), 0);
    }

    #[test]
    fn duplicate_ids_rejected() {
        let mut db = ITunesDb::from_bytes(&template()).unwrap();
        let mut a = track("Music/a.mp3", "a", "", "");
        let mut b = track("Music/b.mp3", "b", "", "");
        a.id = 1000;
        b.id = 1000;
        assert!(apply_tracks(
            &mut db,
            vec![a, b],
            &mut Rng::seeded(4),
            None,
            &Podcasts::default(),
            false
        )
        .is_err());
    }

    #[test]
    fn jump_table_groups_by_letter() {
        let ts = vec![
            track("a", "apple", "", ""),
            track("b", "Avocado", "", ""),
            track("c", "banana", "", ""),
            track("d", "2 Pears", "", ""),
            track("e", "...Cherries", "", ""),
            track("f", "", "", ""),
        ];
        // Finder's order: leading punctuation skipped, digits after letters, empty last.
        let m = jump_mhod(0x03, |t| &t.title, &ts);
        let n = u32_at(&m.body, 4);
        assert_eq!(n, 5);
        let entry = |i: usize| {
            let o = 16 + 12 * i;
            (
                u16::from_le_bytes([m.body[o], m.body[o + 1]]),
                u32_at(&m.body, o + 4),
                u32_at(&m.body, o + 8),
            )
        };
        assert_eq!(entry(0), (b'A' as u16, 0, 2));
        assert_eq!(entry(1), (b'B' as u16, 2, 1));
        assert_eq!(entry(2), (b'C' as u16, 3, 1));
        assert_eq!(entry(3), (b'0' as u16, 4, 1));
        assert_eq!(entry(4), (0, 5, 1));
        assert_eq!(sort_order(0x03, &ts), vec![0, 1, 2, 4, 3, 5]);
        assert_eq!(u32_at(&m.header, 8) as usize, 24 + m.body.len());
    }

    #[test]
    fn decoded_stream_rates() {
        let t = |rate, ch, bits| TagInfo {
            samplerate: rate,
            channels: ch,
            bits,
            ..Default::default()
        };
        assert_eq!(decoded_stream(".mp3", &t(44_100, 2, 0)), (0, 0));
        assert_eq!(decoded_stream(".wav", &t(44_100, 2, 16)), (0, 0));
        assert_eq!(decoded_stream(".wav", &t(96_000, 2, 24)), (48_000, 2));
        assert_eq!(decoded_stream(".flac", &t(176_400, 6, 24)), (44_100, 2));
        assert_eq!(decoded_stream(".opus", &t(0, 2, 0)), (48_000, 2));
    }

    #[test]
    fn only_playlists_that_repeat_a_show_go() {
        let mut db = ITunesDb::from_bytes(&template()).unwrap();
        let mut podcasts = Podcasts::default();
        for (file, show) in [("a1", "A"), ("a2", "A"), ("a3", "A"), ("b1", "B")] {
            let mut t = track(&format!("Music/{file}.mp3"), file, "Host", show);
            t.podcast = true;
            podcasts.add(&t, &[0; 8]);
        }
        // the app added a3
        podcasts.by_show(&HashSet::from(["music/a3.mp3".to_string()]), true);
        podcasts.number_from(1000);
        let mut rng = Rng::seeded(1);
        apply_tracks(&mut db, Vec::new(), &mut rng, None, &podcasts, false).unwrap();
        for section in [2, 3] {
            let Some(list) = db.section_list(section) else {
                continue;
            };
            let master = list.children.iter().find(|p| is_master(p)).unwrap().clone();
            for (name, ids) in [
                ("all of A", &[1002, 1000, 1001][..]),
                ("iTunes' of A", &[1000, 1001]),
                ("some of A", &[1000]),
                ("the app's of A", &[1002]),
                ("A and B", &[1000, 1001, 1002, 1003]),
                ("empty", &[]),
            ] {
                list.children.push(playlist(&master, name, ids));
            }
        }
        assert_eq!(podcasts.drop_repeats(&mut db), ["all of A", "iTunes' of A"]);
        let list = db.section_list(2).unwrap();
        let names: Vec<String> = list.children.iter().map(|p| text_of(p, TITLE)).collect();
        for kept in ["some of A", "the app's of A", "A and B", "empty"] {
            assert!(names.iter().any(|n| n == kept), "{names:?}");
        }
        assert_eq!(
            names.iter().filter(|n| n.starts_with("Podcast: ")).count(),
            2
        );
        assert!(podcasts.drop_repeats(&mut db).is_empty());
    }

    #[test]
    fn episodes_listed_by_show_are_numbered_newest_first() {
        let mut podcasts = Podcasts::default();
        // (file, show, track number, disc, released, year)
        let day = |d: &str| crate::podcast::xml::date(d).unwrap();
        for (file, show, nr, disc, released, year) in [
            ("old", "A", 1, 2, day("2024-03-01T00:00:00Z"), 2024),
            ("new", "A", 7, 1, day("2025-03-01T00:00:00Z"), 2025),
            ("guess", "A", 1, 0, day("2022-01-01T00:00:00Z"), 2022),
            ("unknown", "A", 3, 0, 0, 0),
            ("b", "B", 9, 0, day("2025-01-02T00:00:00Z"), 2025),
            ("theirs", "C", 5, 1, day("2022-01-01T00:00:00Z"), 2022),
        ] {
            let mut t = track(&format!("Music/{file}.mp3"), file, "Host", show);
            (t.podcast, t.track_nr, t.disc_nr) = (true, nr, disc);
            (t.released, t.year) = (released, year);
            // iTunes credits its episodes, not always alike; this app doesn't
            t.album_artist = match file {
                "guess" | "unknown" | "theirs" => "Host".into(),
                "old" => "Someone".into(),
                _ => String::new(),
            };
            podcasts.add(&t, &[0; 8]);
        }
        let mine = ["old", "new", "guess", "unknown", "b"].map(|f| format!("music/{f}.mp3"));
        podcasts.by_show(&HashSet::from(mine), false);
        podcasts.date_by_file(|path| match path {
            "Music/guess.mp3" => Some(day("2024-12-26T06:10:00Z")),
            "Music/unknown.mp3" => None,
            _ => panic!("{path} has a date, or is not listed by show"),
        });
        podcasts.number_from(1000);
        let listed = podcasts.master_tracks();
        let named = |i: &u32| listed[*i as usize].title.as_str();
        // Composers, albums, and artists' albums
        for sort_type in [0x12, 0x04, 0x05] {
            let order = sort_order(sort_type, &listed);
            let order: Vec<&str> = order.iter().map(named).collect();
            assert_eq!(order, ["new", "guess", "old", "unknown", "b"]);
        }
        let credits: Vec<&str> = listed.iter().map(|t| t.album_artist.as_str()).collect();
        assert_eq!(credits, ["Host", "Host", "Host", "Host", ""]);
        let numbers = |m: &Chunk| (text_of(m, TITLE), m.get_u32(0x2C), m.get_u32(0x5C));
        let all: Vec<_> = podcasts.mhits.iter().map(numbers).collect();
        assert!(all.contains(&("theirs".into(), 5, 1)), "{all:?}");
        assert!(all.contains(&("b".into(), 1, 0)), "{all:?}");
    }
}
