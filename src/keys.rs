//! FLAC STREAMINFO + cheap MP3 header identity, and tags from the same open.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: i32,
    pub genre: String,
    /// Four-digit year, 0 when not tagged.
    pub year: i32,
    /// How long the track plays, 0 when unknown. Read for formats a Zune gets
    /// converted, to estimate the converted size.
    pub length_ms: u32,
}

/// The year in a date tag (`1997`, `1997-05-21`, `05/21/1997`): the first
/// run of four digits.
pub fn year_of(value: &str) -> i32 {
    let digits: Vec<char> = value.chars().collect();
    for w in digits.windows(4) {
        if w.iter().all(|c| c.is_ascii_digit()) {
            let y: i32 = w.iter().collect::<String>().parse().unwrap_or(0);
            if (1000..=2999).contains(&y) {
                return y;
            }
        }
    }
    0
}

/// An ID3 genre: `(17)Rock`, `(17)`, `17` and `Rock` all read as a name.
pub fn genre_name(value: &str) -> String {
    let v = value.trim();
    let rest = v.strip_prefix('(').and_then(|r| r.split_once(')'));
    let (num, text) = match rest {
        Some((n, t)) => (n.trim(), t.trim()),
        None => ("", v),
    };
    if !text.is_empty() && text.parse::<u8>().is_err() {
        return text.to_string();
    }
    let n = if num.is_empty() { text } else { num };
    const ID3: [&str; 32] = [
        "Blues",
        "Classic Rock",
        "Country",
        "Dance",
        "Disco",
        "Funk",
        "Grunge",
        "Hip-Hop",
        "Jazz",
        "Metal",
        "New Age",
        "Oldies",
        "Other",
        "Pop",
        "R&B",
        "Rap",
        "Reggae",
        "Rock",
        "Techno",
        "Industrial",
        "Alternative",
        "Ska",
        "Death Metal",
        "Pranks",
        "Soundtrack",
        "Euro-Techno",
        "Ambient",
        "Trip-Hop",
        "Vocal",
        "Jazz+Funk",
        "Fusion",
        "Trance",
    ];
    match n.parse::<usize>() {
        Ok(i) if i < ID3.len() => ID3[i].to_string(),
        Ok(_) => String::new(),
        Err(_) => v.to_string(),
    }
}

impl Tags {
    pub fn best_artist(&self) -> &str {
        if !self.artist.is_empty() {
            &self.artist
        } else {
            &self.album_artist
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Enrichment {
    pub key: String,
    pub tags: Tags,
}

pub fn flac_header_key(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    flac_key(&mut file, false).map(|(key, _)| key)
}

pub fn content_key(path: &Path) -> Option<String> {
    enrich(path).map(|e| e.key).filter(|k| !k.is_empty())
}

pub fn enrich(path: &Path) -> Option<Enrichment> {
    let mut file = File::open(path).ok()?;
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "flac" => {
            let (key, tags) = flac_key(&mut file, true)?;
            Some(Enrichment { key, tags })
        }
        "mp3" => mp3_enrich(&mut file),
        "wav" => wav_key(&mut file).map(|key| with_tags(key, path)),
        "aiff" | "aif" => aiff_key(&mut file).map(|key| with_tags(key, path)),
        "dsf" => dsf_key(&mut file).map(|key| with_tags(key, path)),
        "dff" => dff_key(&mut file).map(|key| with_tags(key, path)),
        "m4a" | "alac" => mp4_key(&mut file).map(|key| with_tags(key, path)),
        "aac" => aac_key(&mut file).map(|key| with_tags(key, path)),
        _ => sniff_enrich(&mut file),
    }
}

/// Formats a Zune gets converted (unless an M4A turns out to be AAC), whose
/// length a full index reads (`catalog::TAGS_VERSION` 3).
pub const CONVERTED: &[&str] = &[
    ".flac", ".m4a", ".alac", ".wav", ".aiff", ".aif", ".dsf", ".dff",
];

/// Formats whose tags `with_tags` reads (FLAC and MP3 have readers of their
/// own). Their rows are read again by a full index (`catalog::TAGS_VERSION`).
pub const LOFTY_TAGGED: &[&str] = &[
    ".m4a", ".alac", ".aac", ".wav", ".aiff", ".aif", ".dsf", ".dff",
];

/// `key` with the file's tags, read with lofty (as the iPod and Zune code
/// reads them); none when it can't read them.
fn with_tags(key: String, path: &Path) -> Enrichment {
    let tags = match crate::ipod::tags::read(path) {
        Ok(t) => Tags {
            artist: t.artist,
            title: t.title,
            album: t.album,
            album_artist: t.album_artist,
            track_no: t.track as i32,
            genre: t.genres.first().map(|g| genre_name(g)).unwrap_or_default(),
            year: t.year as i32,
            length_ms: t.length_ms,
        },
        Err(_) => Tags::default(),
    };
    Enrichment { key, tags }
}

fn sniff_enrich(file: &mut File) -> Option<Enrichment> {
    let mut magic = [0u8; 12];
    let n = file.read(&mut magic).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    if n >= 4 && &magic[..4] == b"fLaC" {
        let (key, tags) = flac_key(file, true)?;
        return Some(Enrichment { key, tags });
    }
    if n >= 12 && &magic[..4] == b"RIFF" && &magic[8..12] == b"WAVE" {
        return wav_key(file).map(|key| Enrichment {
            key,
            ..Enrichment::default()
        });
    }
    if n >= 12 && &magic[..4] == b"FORM" && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC") {
        return aiff_key(file).map(|key| Enrichment {
            key,
            ..Enrichment::default()
        });
    }
    if n >= 4 && &magic[..4] == b"DSD " {
        return dsf_key(file).map(|key| Enrichment {
            key,
            ..Enrichment::default()
        });
    }
    if n >= 4 && &magic[..4] == b"FRM8" {
        return dff_key(file).map(|key| Enrichment {
            key,
            ..Enrichment::default()
        });
    }
    if n >= 8 && &magic[4..8] == b"ftyp" {
        return mp4_key(file).map(|key| Enrichment {
            key,
            ..Enrichment::default()
        });
    }
    if n >= 3 && (magic.starts_with(b"ID3") || magic[0] == 0xff && (magic[1] & 0xe0) == 0xe0) {
        return mp3_enrich(file);
    }
    None
}

fn flac_key(file: &mut File, allow_raw: bool) -> Option<(String, Tags)> {
    let mut hdr = [0u8; 4];
    file.read_exact(&mut hdr).ok()?;
    if &hdr != b"fLaC" {
        return None;
    }
    let mut tags = Tags::default();
    let mut md5 = [0u8; 16];
    let mut samples: u64 = 0;
    let mut audio_offset: u64 = 4;
    loop {
        let mut block = [0u8; 4];
        if file.read_exact(&mut block).is_err() {
            return None;
        }
        let last = block[0] & 0x80 != 0;
        let kind = block[0] & 0x7f;
        let len = u32::from_be_bytes([0, block[1], block[2], block[3]]) as usize;
        audio_offset += 4 + len as u64;
        if kind == 0 || kind == 4 {
            let mut body = vec![0u8; len];
            file.read_exact(&mut body).ok()?;
            if kind == 0 && body.len() >= 34 {
                let bits = u64::from_be_bytes(body[10..18].try_into().ok()?);
                samples = bits & ((1u64 << 36) - 1);
                let rate = bits >> 44;
                if rate > 0 {
                    tags.length_ms = (samples * 1000 / rate).min(u32::MAX as u64) as u32;
                }
                md5.copy_from_slice(&body[18..34]);
            } else if kind == 4 {
                apply_vorbis(&mut tags, &body);
            }
        } else {
            file.seek(SeekFrom::Current(len as i64)).ok()?;
        }
        if last {
            break;
        }
    }
    if md5.iter().any(|&b| b != 0) {
        return Some((format!("flac-{}-{samples}", hex::encode(md5)), tags));
    }
    if !allow_raw {
        return None;
    }
    let remaining = remaining(file, audio_offset)?;
    let digest = hash_from(file, audio_offset, remaining)?;
    Some((format!("flacraw-{digest}-{remaining}"), tags))
}

fn apply_vorbis(tags: &mut Tags, body: &[u8]) {
    if body.len() < 4 {
        return;
    }
    let vendor_len = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
    let mut offset = 4 + vendor_len;
    if offset + 4 > body.len() {
        return;
    }
    let count = u32::from_le_bytes(body[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    for _ in 0..count {
        if offset + 4 > body.len() {
            return;
        }
        let size = u32::from_le_bytes(body[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        if offset + size > body.len() {
            return;
        }
        let chunk = &body[offset..offset + size];
        offset += size;
        let text = String::from_utf8_lossy(chunk);
        let Some((name, value)) = text.split_once('=') else {
            continue;
        };
        set_field(tags, &name.to_ascii_uppercase(), value.trim());
    }
}

fn set_field(tags: &mut Tags, name: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    match name {
        "ARTIST" if tags.artist.is_empty() => tags.artist = value.to_string(),
        "TITLE" if tags.title.is_empty() => tags.title = value.to_string(),
        "ALBUM" if tags.album.is_empty() => tags.album = value.to_string(),
        "ALBUMARTIST" | "ALBUM ARTIST" if tags.album_artist.is_empty() => {
            tags.album_artist = value.to_string()
        }
        "TRACKNUMBER" | "TRACK" if tags.track_no == 0 => {
            let head = value.split('/').next().unwrap_or("").trim();
            tags.track_no = head.parse().unwrap_or(0);
        }
        "GENRE" if tags.genre.is_empty() => tags.genre = value.to_string(),
        "DATE" | "YEAR" | "ORIGINALDATE" | "ORIGINALYEAR" if tags.year == 0 => {
            tags.year = year_of(value)
        }
        _ => {}
    }
}

fn mp3_enrich(file: &mut File) -> Option<Enrichment> {
    let mut tags = Tags::default();
    let start = id3v2_len(file)?;
    if start > 0 {
        parse_id3(file, start, &mut tags);
    }
    let total = file.seek(SeekFrom::End(0)).ok()?;
    let mut end = total;
    if total >= start + 128 {
        file.seek(SeekFrom::Start(total - 128)).ok()?;
        let mut tag = [0u8; 3];
        if file.read_exact(&mut tag).is_ok() && &tag == b"TAG" {
            end -= 128;
        }
    }
    let length = end.saturating_sub(start);
    if length == 0 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut head = [0u8; 4];
    file.read_exact(&mut head).ok()?;
    if head[0] != 0xff || (head[1] & 0xe0) != 0xe0 {
        return Some(Enrichment {
            key: format!("mp3h-0-{length}-unknown"),
            tags,
        });
    }
    let version = (head[1] >> 3) & 0x03;
    let layer = (head[1] >> 1) & 0x03;
    let bitrate_idx = (head[2] >> 4) & 0x0f;
    let sr_idx = (head[2] >> 2) & 0x03;
    let channels = (head[3] >> 6) & 0x03;
    let (frames, bytes) = xing_or_length(file, start, length, version, channels);
    let key = format!("mp3h-{frames}-{bytes}-{version}-{layer}-{sr_idx}-{channels}-{bitrate_idx}");
    Some(Enrichment { key, tags })
}

fn xing_or_length(
    file: &mut File,
    start: u64,
    length: u64,
    version: u8,
    channels: u8,
) -> (u32, u64) {
    let mpeg1 = version == 0b11;
    let mono = channels == 0b11;
    let side = match (mpeg1, mono) {
        (true, false) => 32,
        (true, true) => 17,
        (false, false) => 17,
        (false, true) => 9,
    };
    let xing_at = start + 4 + side;
    if file.seek(SeekFrom::Start(xing_at)).is_err() {
        return (0, length);
    }
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return (0, length);
    }
    if &magic != b"Xing" && &magic != b"Info" {
        // VBRI sits at a fixed offset 32 from the frame start.
        if file.seek(SeekFrom::Start(start + 36)).is_ok() {
            let mut vbri = [0u8; 4];
            if file.read_exact(&mut vbri).is_ok() && &vbri == b"VBRI" {
                let mut skip = [0u8; 6];
                let _ = file.read_exact(&mut skip);
                let mut frames_b = [0u8; 4];
                let mut bytes_b = [0u8; 4];
                if file.read_exact(&mut frames_b).is_ok() && file.read_exact(&mut bytes_b).is_ok() {
                    return (
                        u32::from_be_bytes(frames_b),
                        u32::from_be_bytes(bytes_b) as u64,
                    );
                }
            }
        }
        return (0, length);
    }
    let mut flags_b = [0u8; 4];
    if file.read_exact(&mut flags_b).is_err() {
        return (0, length);
    }
    let flags = u32::from_be_bytes(flags_b);
    let mut frames = 0u32;
    let mut bytes = length;
    if flags & 0x0001 != 0 {
        let mut b = [0u8; 4];
        if file.read_exact(&mut b).is_ok() {
            frames = u32::from_be_bytes(b);
        }
    }
    if flags & 0x0002 != 0 {
        let mut b = [0u8; 4];
        if file.read_exact(&mut b).is_ok() {
            bytes = u32::from_be_bytes(b) as u64;
        }
    }
    (frames, bytes)
}

fn id3v2_len(file: &mut File) -> Option<u64> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut head = [0u8; 10];
    file.read_exact(&mut head).ok()?;
    if &head[0..3] != b"ID3" {
        file.seek(SeekFrom::Start(0)).ok()?;
        return Some(0);
    }
    Some(10 + syncsafe(&head[6..10]) as u64)
}

fn parse_id3(file: &mut File, tag_len: u64, tags: &mut Tags) {
    if tag_len < 10 {
        return;
    }
    if file.seek(SeekFrom::Start(0)).is_err() {
        return;
    }
    let mut head = [0u8; 10];
    if file.read_exact(&mut head).is_err() {
        return;
    }
    let major = head[3];
    let flags = head[5];
    let size = syncsafe(&head[6..10]) as usize;
    let mut body = vec![0u8; size];
    if file.read_exact(&mut body).is_err() {
        return;
    }
    let mut offset = 0usize;
    if flags & 0x40 != 0 && body.len() >= 4 {
        offset = if major == 4 {
            syncsafe(&body[0..4]) as usize
        } else {
            4 + u32::from_be_bytes(body[0..4].try_into().unwrap_or([0; 4])) as usize
        };
    }
    let (id_len, size_len) = if major == 2 { (3, 3) } else { (4, 4) };
    while offset + id_len + size_len <= body.len() {
        let frame_id = match std::str::from_utf8(&body[offset..offset + id_len]) {
            Ok(s) => s.to_string(),
            Err(_) => break,
        };
        if frame_id.as_bytes().iter().all(|&b| b == 0) {
            break;
        }
        let raw = &body[offset + id_len..offset + id_len + size_len];
        let frame_size = if major == 4 {
            syncsafe(raw) as usize
        } else if size_len == 3 {
            ((raw[0] as usize) << 16) | ((raw[1] as usize) << 8) | raw[2] as usize
        } else {
            u32::from_be_bytes(raw.try_into().unwrap_or([0; 4])) as usize
        };
        offset += id_len + size_len + if major == 2 { 0 } else { 2 };
        if offset + frame_size > body.len() || frame_size == 0 {
            break;
        }
        let payload = &body[offset..offset + frame_size];
        offset += frame_size;
        let field = match frame_id.as_str() {
            "TPE1" | "TP1" => "artist",
            "TIT2" | "TT2" => "title",
            "TALB" | "TAL" => "album",
            "TPE2" => "album_artist",
            "TRCK" | "TRK" => "track_no",
            "TCON" | "TCO" => "genre",
            "TDRC" | "TYER" | "TYE" | "TDOR" | "TORY" => "year",
            _ => continue,
        };
        let text = decode_id3_text(payload);
        match field {
            "artist" if tags.artist.is_empty() => tags.artist = text,
            "title" if tags.title.is_empty() => tags.title = text,
            "album" if tags.album.is_empty() => tags.album = text,
            "album_artist" if tags.album_artist.is_empty() => tags.album_artist = text,
            "genre" if tags.genre.is_empty() => tags.genre = genre_name(&text),
            "year" if tags.year == 0 => tags.year = year_of(&text),
            "track_no" if tags.track_no == 0 => {
                let head = text.split('/').next().unwrap_or("").trim();
                tags.track_no = head.parse().unwrap_or(0);
            }
            _ => {}
        }
    }
}

fn decode_id3_text(payload: &[u8]) -> String {
    if payload.is_empty() {
        return String::new();
    }
    let encoding = payload[0];
    let rest = &payload[1..];
    let text = match encoding {
        0 => String::from_utf8_lossy(rest).into_owned(),
        1 => decode_utf16(rest, true),
        2 => decode_utf16(rest, false),
        _ => String::from_utf8_lossy(rest).into_owned(),
    };
    text.split('\0').next().unwrap_or("").trim().to_string()
}

fn decode_utf16(bytes: &[u8], bom: bool) -> String {
    let (be, data) = if bom && bytes.len() >= 2 {
        if bytes[0] == 0xff && bytes[1] == 0xfe {
            (false, &bytes[2..])
        } else if bytes[0] == 0xfe && bytes[1] == 0xff {
            (true, &bytes[2..])
        } else {
            (true, bytes)
        }
    } else {
        (true, bytes)
    };
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|c| {
            if be {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

fn syncsafe(bytes: &[u8]) -> u32 {
    if bytes.len() < 4 {
        return 0;
    }
    ((bytes[0] as u32 & 0x7f) << 21)
        | ((bytes[1] as u32 & 0x7f) << 14)
        | ((bytes[2] as u32 & 0x7f) << 7)
        | (bytes[3] as u32 & 0x7f)
}

fn remaining(file: &mut File, offset: u64) -> Option<u64> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    Some(end.saturating_sub(offset))
}

fn hash_from(file: &mut File, offset: u64, length: u64) -> Option<String> {
    use blake2::digest::{Update, VariableOutput};
    use blake2::Blake2sVar;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut hasher = Blake2sVar::new(8).ok()?;
    let mut left = length;
    let mut buf = [0u8; 65536];
    while left > 0 {
        let n = std::cmp::min(left, buf.len() as u64) as usize;
        let read = file.read(&mut buf[..n]).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        left -= read as u64;
    }
    let mut out = [0u8; 8];
    hasher.finalize_variable(&mut out).ok()?;
    Some(hex::encode(out))
}

const PREFIX_LIMIT: u64 = 65536;

fn hash_bytes(data: &[u8]) -> Option<String> {
    use blake2::digest::{Update, VariableOutput};
    use blake2::Blake2sVar;
    let mut hasher = Blake2sVar::new(8).ok()?;
    hasher.update(data);
    let mut out = [0u8; 8];
    hasher.finalize_variable(&mut out).ok()?;
    Some(hex::encode(out))
}

fn hash_prefix(file: &mut File, offset: u64, available: u64) -> Option<String> {
    hash_from(file, offset, available.min(PREFIX_LIMIT))
}

fn wav_key(file: &mut File) -> Option<String> {
    let mut hdr = [0u8; 12];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return None;
    }
    let mut fmt: Option<Vec<u8>> = None;
    let mut data_off = 0u64;
    let mut data_len = 0u64;
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 12u64;
    while pos + 8 <= end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch = [0u8; 8];
        if file.read_exact(&mut ch).is_err() {
            break;
        }
        let size = u32::from_le_bytes(ch[4..8].try_into().ok()?) as u64;
        let body = pos + 8;
        if &ch[0..4] == b"fmt " && fmt.is_none() {
            let take = size.min(64) as usize;
            let mut bytes = vec![0u8; take];
            file.read_exact(&mut bytes).ok()?;
            fmt = Some(bytes);
        } else if &ch[0..4] == b"data" && data_len == 0 && data_off == 0 {
            data_off = body;
            data_len = size;
        }
        let padded = size + (size & 1);
        pos = body.saturating_add(padded);
    }
    let fmt = fmt?;
    let fmt_hash = hash_bytes(&fmt)?;
    let data_hash = hash_prefix(file, data_off, data_len).unwrap_or_else(|| "0".into());
    Some(format!("wav-{fmt_hash}-{data_len}-{data_hash}"))
}

fn aiff_key(file: &mut File) -> Option<String> {
    let mut hdr = [0u8; 12];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"FORM" || (&hdr[8..12] != b"AIFF" && &hdr[8..12] != b"AIFC") {
        return None;
    }
    let mut comm: Option<Vec<u8>> = None;
    let mut audio_off = 0u64;
    let mut audio_len = 0u64;
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 12u64;
    while pos + 8 <= end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch = [0u8; 8];
        if file.read_exact(&mut ch).is_err() {
            break;
        }
        let size = u32::from_be_bytes(ch[4..8].try_into().ok()?) as u64;
        let body = pos + 8;
        let id = &ch[0..4];
        if id == b"COMM" && comm.is_none() {
            let take = size.min(64) as usize;
            let mut bytes = vec![0u8; take];
            file.read_exact(&mut bytes).ok()?;
            comm = Some(bytes);
        } else if id == b"SSND" && audio_off == 0 {
            file.seek(SeekFrom::Start(body)).ok()?;
            let mut head = [0u8; 8];
            if size >= 8 && file.read_exact(&mut head).is_ok() {
                let offset = u32::from_be_bytes(head[0..4].try_into().ok()?) as u64;
                audio_off = body + 8 + offset;
                audio_len = size.saturating_sub(8 + offset);
            }
        }
        let padded = size + (size & 1);
        pos = body.saturating_add(padded);
    }
    let comm = comm?;
    let comm_hash = hash_bytes(&comm)?;
    let data_hash = hash_prefix(file, audio_off, audio_len).unwrap_or_else(|| "0".into());
    Some(format!("aiff-{comm_hash}-{audio_len}-{data_hash}"))
}

fn dsf_key(file: &mut File) -> Option<String> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != b"DSD " {
        return None;
    }
    let mut rate = 0u32;
    let mut channels = 0u32;
    let mut bits = 0u32;
    let mut samples = 0u64;
    let mut data_off = 0u64;
    let mut data_len = 0u64;
    let mut pos = 0u64;
    while pos + 12 <= end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 12];
        file.read_exact(&mut hdr).ok()?;
        let size = u64::from_le_bytes(hdr[4..12].try_into().ok()?);
        if size < 12 {
            break;
        }
        if &hdr[0..4] == b"fmt " && size >= 52 {
            let mut body = [0u8; 40];
            file.read_exact(&mut body).ok()?;
            channels = u32::from_le_bytes(body[12..16].try_into().ok()?);
            rate = u32::from_le_bytes(body[16..20].try_into().ok()?);
            bits = u32::from_le_bytes(body[20..24].try_into().ok()?);
            samples = u64::from_le_bytes(body[24..32].try_into().ok()?);
        } else if &hdr[0..4] == b"data" {
            data_off = pos + 12;
            data_len = size.saturating_sub(12);
        }
        pos = pos.saturating_add(size);
    }
    if data_off == 0 {
        return None;
    }
    let digest = hash_prefix(file, data_off, data_len)?;
    Some(format!(
        "dsf-{rate}-{channels}-{bits}-{samples}-{data_len}-{digest}"
    ))
}

fn dff_key(file: &mut File) -> Option<String> {
    let mut hdr = [0u8; 16];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"FRM8" || &hdr[12..16] != b"DSD " {
        return None;
    }
    let form_size = u64::from_be_bytes(hdr[4..12].try_into().ok()?);
    let local_end = 12 + form_size;
    let mut pos = 16u64;
    let mut prop_len = 0u64;
    let mut prop_hash = String::new();
    let mut audio_off = 0u64;
    let mut audio_len = 0u64;
    while pos + 12 <= local_end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch = [0u8; 12];
        if file.read_exact(&mut ch).is_err() {
            break;
        }
        let size = u64::from_be_bytes(ch[4..12].try_into().ok()?);
        let data_off = pos + 12;
        let padded = size + (size & 1);
        let id = &ch[0..4];
        if id == b"PROP" {
            prop_len = size;
            let take = size.min(PREFIX_LIMIT) as usize;
            let mut body = vec![0u8; take];
            file.read_exact(&mut body).ok()?;
            prop_hash = hash_bytes(&body)?;
        } else if (id == b"DSD " || id == b"DST ") && audio_off == 0 {
            audio_off = data_off;
            audio_len = size;
        }
        pos = data_off.saturating_add(padded);
    }
    if prop_hash.is_empty() || audio_off == 0 {
        return None;
    }
    let digest = hash_prefix(file, audio_off, audio_len)?;
    Some(format!("dff-{prop_len}-{prop_hash}-{audio_len}-{digest}"))
}

struct Mp4Box {
    kind: [u8; 4],
    payload: u64,
    payload_len: u64,
    next: u64,
}

fn read_mp4_box(file: &mut File, pos: u64, end: u64) -> Option<Mp4Box> {
    if pos + 8 > end {
        return None;
    }
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut hdr = [0u8; 8];
    file.read_exact(&mut hdr).ok()?;
    let size32 = u32::from_be_bytes(hdr[0..4].try_into().ok()?);
    let mut kind = [0u8; 4];
    kind.copy_from_slice(&hdr[4..8]);
    let (header, total) = if size32 == 1 {
        let mut ext = [0u8; 8];
        file.read_exact(&mut ext).ok()?;
        let total = u64::from_be_bytes(ext);
        if total < 16 {
            return None;
        }
        (16u64, total)
    } else if size32 == 0 {
        (8u64, end.saturating_sub(pos))
    } else {
        if (size32 as u64) < 8 {
            return None;
        }
        (8u64, size32 as u64)
    };
    if size32 != 0 && pos.saturating_add(total) > end {
        return None;
    }
    Some(Mp4Box {
        kind,
        payload: pos + header,
        payload_len: total.saturating_sub(header),
        next: pos + total,
    })
}

fn parse_mdhd(file: &mut File, payload: u64, len: u64) -> Option<(u32, u64)> {
    if len < 20 {
        return None;
    }
    file.seek(SeekFrom::Start(payload)).ok()?;
    let mut ver = [0u8; 4];
    file.read_exact(&mut ver).ok()?;
    if ver[0] == 1 {
        if len < 32 {
            return None;
        }
        let mut rest = [0u8; 28];
        file.read_exact(&mut rest).ok()?;
        let timescale = u32::from_be_bytes(rest[16..20].try_into().ok()?);
        let duration = u64::from_be_bytes(rest[20..28].try_into().ok()?);
        Some((timescale, duration))
    } else {
        let mut rest = [0u8; 16];
        file.read_exact(&mut rest).ok()?;
        let timescale = u32::from_be_bytes(rest[8..12].try_into().ok()?);
        let duration = u32::from_be_bytes(rest[12..16].try_into().ok()?) as u64;
        Some((timescale, duration))
    }
}

fn find_mdhd(file: &mut File, start: u64, end: u64) -> Option<(u32, u64)> {
    let mut pos = start;
    while pos + 8 <= end {
        let b = read_mp4_box(file, pos, end)?;
        if &b.kind == b"mdhd" {
            return parse_mdhd(file, b.payload, b.payload_len);
        }
        let dive = b.kind == *b"moov" || b.kind == *b"trak" || b.kind == *b"mdia";
        let skip = b.kind == *b"meta"
            || b.kind == *b"udta"
            || b.kind == *b"free"
            || b.kind == *b"skip"
            || b.kind == *b"wide";
        if dive && !skip {
            if let Some(found) = find_mdhd(file, b.payload, b.payload + b.payload_len) {
                return Some(found);
            }
        }
        if b.next <= pos {
            break;
        }
        pos = b.next;
    }
    None
}

fn mp4_key(file: &mut File) -> Option<String> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 0u64;
    let mut mdhd = None;
    let mut mdat_off = 0u64;
    let mut mdat_len = 0u64;
    while pos + 8 <= end {
        let b = read_mp4_box(file, pos, end)?;
        if &b.kind == b"mdat" && mdat_len == 0 {
            mdat_off = b.payload;
            mdat_len = b.payload_len;
        } else if &b.kind == b"moov" && mdhd.is_none() {
            mdhd = find_mdhd(file, b.payload, b.payload + b.payload_len);
        }
        if b.next <= pos {
            break;
        }
        pos = b.next;
    }
    let (timescale, duration) = mdhd?;
    if mdat_off == 0 {
        return None;
    }
    let digest = hash_prefix(file, mdat_off, mdat_len)?;
    Some(format!("m4a-{timescale}-{duration}-{mdat_len}-{digest}"))
}

fn aac_key(file: &mut File) -> Option<String> {
    let mut magic = [0u8; 12];
    let n = file.read(&mut magic).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    if n >= 8 && &magic[4..8] == b"ftyp" {
        return mp4_key(file);
    }
    let start = id3v2_len(file)?;
    let total = file.seek(SeekFrom::End(0)).ok()?;
    let length = total.saturating_sub(start);
    if length < 7 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut head = [0u8; 7];
    file.read_exact(&mut head).ok()?;
    if head[0] != 0xff || (head[1] & 0xf0) != 0xf0 {
        return None;
    }
    let version = (head[1] >> 3) & 0x01;
    let sr_idx = (head[2] >> 2) & 0x0f;
    let channels = ((head[2] & 0x01) << 2) | ((head[3] >> 6) & 0x03);
    Some(format!("aac-0-{length}-{version}-{sr_idx}-{channels}"))
}

/// `01 Artist - Title` -> `Artist - Title`: a leading track number (`01 `,
/// `1. `, `1-02 `, `03 - `) goes when an `Artist - Title` split still follows,
/// so an artist named by digits (`311 - Down`, `1876 - Song`) is kept.
fn strip_track_number(name: &str) -> String {
    let digits = name
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'-')
        .count();
    let number = &name[..digits];
    let first = number.split('-').next().unwrap_or("");
    if digits == 0
        || first.is_empty()
        || first.len() > 3
        || number.ends_with('-') && number.len() == 1
    {
        return name.to_string();
    }
    let rest = name[digits..].trim_start_matches(['.', ' ']);
    let rest = rest.strip_prefix("- ").unwrap_or(rest);
    if rest.len() == name[digits..].len() || !rest.contains(" - ") {
        return name.to_string();
    }
    rest.to_string()
}

pub fn tags_from_filename(rel: &str) -> Tags {
    let name = Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .replace('_', " ");
    let name = strip_track_number(&name);
    let parts: Vec<&str> = name.splitn(2, " - ").collect();
    if parts.len() == 2 {
        Tags {
            artist: parts[0].trim().to_string(),
            title: parts[1].trim().to_string(),
            ..Tags::default()
        }
    } else {
        Tags {
            title: name,
            ..Tags::default()
        }
    }
}

/// A tiny FLAC (no audio) with these Vorbis comments, for tests.
#[cfg(test)]
pub(crate) fn test_flac(md5: [u8; 16], comments: &[&str]) -> Vec<u8> {
    let packed: u64 = (44100u64 << 44) | (15u64 << 36) | 16;
    let mut streaminfo = Vec::new();
    streaminfo.extend_from_slice(&16u16.to_be_bytes());
    streaminfo.extend_from_slice(&16u16.to_be_bytes());
    streaminfo.extend_from_slice(&[0u8; 6]);
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&md5);
    let mut vc = Vec::new();
    vc.extend_from_slice(&4u32.to_le_bytes());
    vc.extend_from_slice(b"test");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    let mut out = b"fLaC".to_vec();
    out.push(0x00);
    out.extend_from_slice(&(34u32).to_be_bytes()[1..]);
    out.extend_from_slice(&streaminfo);
    out.push(0x84);
    out.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&vc);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn track_numbers_stay_out_of_filename_artists() {
        let t = tags_from_filename(
            "Courtney Barnett/Sometimes/01 Courtney Barnett - Elevator Operator.m4a",
        );
        assert_eq!(
            (t.artist.as_str(), t.title.as_str()),
            ("Courtney Barnett", "Elevator Operator")
        );
        let t = tags_from_filename("A/B/1-02 13th Floor Elevators - You're Gonna Miss Me.flac");
        assert_eq!(t.artist, "13th Floor Elevators");
        let t = tags_from_filename("A/B/03 - Blur - Essex Dogs.flac");
        assert_eq!(
            (t.artist.as_str(), t.title.as_str()),
            ("Blur", "Essex Dogs")
        );
        let t = tags_from_filename("A/B/1. Ann - One.flac");
        assert_eq!(t.artist, "Ann");
        // digits that are the artist, not a track number
        let t = tags_from_filename("311/Grassroots/311 - Down.mp3");
        assert_eq!((t.artist.as_str(), t.title.as_str()), ("311", "Down"));
        let t = tags_from_filename("1876/X/1876 - Song.mp3");
        assert_eq!(t.artist, "1876");
        // no artist in the name: the number stays with the title
        let t = tags_from_filename("A/B/01 Elevator Operator.m4a");
        assert_eq!(
            (t.artist.as_str(), t.title.as_str()),
            ("", "01 Elevator Operator")
        );
    }

    #[test]
    fn genre_year_and_album_artist_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.flac");
        let bytes = test_flac(
            [7; 16],
            &[
                "ARTIST=Ahmad Jamal",
                "TITLE=Poinciana",
                "ALBUMARTIST=Ahmad Jamal Trio",
                "GENRE=Jazz",
                "DATE=1958-01-16",
            ],
        );
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let tags = enrich(&path).unwrap().tags;
        assert_eq!(
            (tags.genre.as_str(), tags.year, tags.album_artist.as_str()),
            ("Jazz", 1958, "Ahmad Jamal Trio")
        );
        assert_eq!(year_of("05/21/1997"), 1997);
        assert_eq!(year_of("n/a"), 0);
        assert_eq!(genre_name("(8)"), "Jazz");
        assert_eq!(genre_name("(17)Rock"), "Rock");
        assert_eq!(genre_name("Post-Punk"), "Post-Punk");
    }

    #[test]
    fn wav_tags_are_read() {
        use lofty::config::WriteOptions;
        use lofty::tag::{Accessor, Tag, TagExt, TagType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.wav");
        let data = vec![0u8; 16_000];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(8_000u32.to_le_bytes());
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(&data);
        std::fs::write(&path, &wav).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_artist("Iggy and The Stooges".into());
        tag.set_title("Search and Destroy".into());
        tag.set_album("Raw Power".into());
        tag.set_track(1);
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
        let e = enrich(&path).unwrap();
        assert!(e.key.starts_with("wav-"), "{}", e.key);
        assert_eq!(
            (
                e.tags.artist.as_str(),
                e.tags.title.as_str(),
                e.tags.album.as_str(),
                e.tags.track_no
            ),
            ("Iggy and The Stooges", "Search and Destroy", "Raw Power", 1)
        );
    }

    #[test]
    fn m4a_tags_are_read_when_ffmpeg_is_here() {
        let Ok(ff) = crate::zune::convert::find("") else {
            eprintln!("no ffmpeg here: skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.m4a");
        let ok = std::process::Command::new(&ff.path)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=44100:cl=stereo",
                "-t",
                "1",
            ])
            .args([
                "-c:a",
                "aac",
                "-metadata",
                "artist=Alkaline Trio",
                "-metadata",
                "title=Mr. Chainsaw",
            ])
            .args([
                "-metadata",
                "album=From Here to Infirmary",
                "-metadata",
                "track=2/12",
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let e = enrich(&path).unwrap();
        assert!(!e.key.is_empty());
        assert_eq!(
            (
                e.tags.artist.as_str(),
                e.tags.title.as_str(),
                e.tags.album.as_str(),
                e.tags.track_no
            ),
            ("Alkaline Trio", "Mr. Chainsaw", "From Here to Infirmary", 2)
        );
    }

    fn flac_with_picture(md5: [u8; 16], picture_len: usize) -> Vec<u8> {
        let packed: u64 = (44100u64 << 44) | (15u64 << 36) | 16;
        let mut streaminfo = Vec::new();
        streaminfo.extend_from_slice(&16u16.to_be_bytes());
        streaminfo.extend_from_slice(&16u16.to_be_bytes());
        streaminfo.extend_from_slice(&[0u8; 6]);
        streaminfo.extend_from_slice(&packed.to_be_bytes());
        streaminfo.extend_from_slice(&md5);
        let mut out = b"fLaC".to_vec();
        out.push(0x00);
        out.extend_from_slice(&(34u32).to_be_bytes()[1..]);
        out.extend_from_slice(&streaminfo);
        out.push(0x86);
        let pic_len = picture_len as u32;
        out.extend_from_slice(&pic_len.to_be_bytes()[1..]);
        out.resize(out.len() + picture_len, 0);
        out
    }

    #[test]
    fn flac_key_skips_picture_block() {
        let md5 = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let bytes = flac_with_picture(md5, 64 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pic.flac");
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let key = flac_header_key(&path).expect("key");
        assert!(key.starts_with("flac-"), "{key}");
        assert!(key.contains(&hex::encode(md5)));
    }

    fn chunk_le(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn wav_bytes(list: &[u8], data: &[u8]) -> Vec<u8> {
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes());
        fmt.extend_from_slice(&1u16.to_le_bytes());
        fmt.extend_from_slice(&44100u32.to_le_bytes());
        fmt.extend_from_slice(&88200u32.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&16u16.to_le_bytes());
        let mut body = chunk_le(b"fmt ", &fmt);
        if !list.is_empty() {
            body.extend(chunk_le(b"LIST", list));
        }
        body.extend(chunk_le(b"data", data));
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend(body);
        out
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn mp4_bytes(meta: &[u8], audio: &[u8]) -> Vec<u8> {
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&44100u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&100u32.to_be_bytes());
        let mut moov = mp4_box(b"mdhd", &mdhd);
        moov.extend(mp4_box(b"meta", meta));
        let mut out = mp4_box(b"ftyp", b"M4A \0\0\0\0M4A ");
        out.extend(mp4_box(b"moov", &moov));
        out.extend(mp4_box(b"mdat", audio));
        out
    }

    #[test]
    fn wav_key_ignores_list_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.wav");
        let b = dir.path().join("b.wav");
        let c = dir.path().join("c.wav");
        std::fs::write(&a, wav_bytes(b"INFO", b"abcd")).unwrap();
        std::fs::write(&b, wav_bytes(b"INFO!!!!", b"abcd")).unwrap();
        std::fs::write(&c, wav_bytes(b"INFO", b"abce")).unwrap();
        let ka = content_key(&a).unwrap();
        assert!(ka.starts_with("wav-"), "{ka}");
        assert_eq!(ka, content_key(&b).unwrap());
        assert_ne!(ka, content_key(&c).unwrap());
    }

    #[test]
    fn m4a_key_ignores_meta_box() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.m4a");
        let b = dir.path().join("b.m4a");
        let c = dir.path().join("c.m4a");
        std::fs::write(&a, mp4_bytes(b"tag-a", b"AUDIO")).unwrap();
        std::fs::write(&b, mp4_bytes(b"tag-bbbb", b"AUDIO")).unwrap();
        std::fs::write(&c, mp4_bytes(b"tag-a", b"AUDIX")).unwrap();
        let ka = content_key(&a).unwrap();
        assert!(ka.starts_with("m4a-"), "{ka}");
        assert_eq!(ka, content_key(&b).unwrap());
        assert_ne!(ka, content_key(&c).unwrap());
    }
}
