//! Read tags from any supported audio file into one flat record.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/tags.py` @ 477c54f (GPL-3.0),
//! with `lofty` in place of mutagen.
//!
//! Multi-value fields (genre) keep every value in order; values written as a
//! single "a; b; c" string are split on ';' only (genre names contain commas).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{anyhow, Result};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::mp4::{Mp4Codec, Mp4File};
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::{Deserialize, Serialize};

/// The iPod's sub-type: which firmware lists its music, and so where the
/// music goes and whether an iTunesDB is written.
///
/// | firmware  | music folder         | names     | iTunesDB          |
/// |-----------|----------------------|-----------|-------------------|
/// | Stock     | `iPod_Control/Music` | `Fnn/` 8.3 | required          |
/// | RepriseOs | `iPod_Control/Music` | `Fnn/` 8.3 | required          |
/// | Rockbox   | `iPod_Control/Music` | `Fnn/` 8.3 | for the Apple side, optional |
/// | RockWheel | `Music`              | library's  | never (reads tags) |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Firmware {
    /// Apple's own 1.x/2.x firmware: MP3, AAC, ALAC and 16-bit WAV.
    Stock,
    /// The RepriseOS fork, which also decodes Opus, Vorbis, FLAC and hi-res WAV.
    RepriseOs,
    /// Rockbox dual-booting Apple's firmware: Rockbox reads the files, the
    /// Apple side the iTunesDB (which lists only what stock firmware plays).
    Rockbox,
    /// RockWheel (a Rockbox fork). It lists `iPod_Control/Music` only from an
    /// iTunesDB Finder wrote; music anywhere else is "sideloaded" and indexed
    /// from its tags. So this app copies to `/Music` and writes no iTunesDB.
    RockWheel,
}

pub const FIRMWARE_CHOICES: &str = "auto, stock, repriseos, rockbox or rockwheel";

impl Firmware {
    pub const ALL: [Firmware; 4] = [
        Firmware::Stock,
        Firmware::RepriseOs,
        Firmware::Rockbox,
        Firmware::RockWheel,
    ];

    /// An explicit setting, or None for "auto"/empty/unknown.
    pub fn parse_setting(raw: &str) -> Option<Self> {
        match raw
            .trim()
            .to_ascii_lowercase()
            .replace([' ', '_'], "-")
            .as_str()
        {
            "stock" | "apple" => Some(Firmware::Stock),
            "repriseos" | "reprise" | "reprise-os" => Some(Firmware::RepriseOs),
            "rockbox" | "rockbox-ipod" => Some(Firmware::Rockbox),
            "rockwheel" | "rock-wheel" => Some(Firmware::RockWheel),
            _ => None,
        }
    }
    pub fn parse(raw: &str) -> Self {
        Self::parse_setting(raw).unwrap_or(Firmware::Stock)
    }
    /// `ipod_firmware` from sync.json: a name forces a choice; empty or
    /// "auto" (the default) reads the iPod (see `device::detect_firmware`).
    pub fn resolve(raw: &str, root: &std::path::Path) -> Self {
        Self::parse_setting(raw).unwrap_or_else(|| super::device::detect_firmware_uncached(root))
    }
    /// The value saved in sync.json.
    pub fn name(self) -> &'static str {
        match self {
            Firmware::Stock => "stock",
            Firmware::RepriseOs => "repriseos",
            Firmware::Rockbox => "rockbox",
            Firmware::RockWheel => "rockwheel",
        }
    }
    /// For people: "RockWheel", "Apple firmware".
    pub fn label(self) -> &'static str {
        match self {
            Firmware::Stock => "Apple firmware",
            Firmware::RepriseOs => "RepriseOS",
            Firmware::Rockbox => "Rockbox",
            Firmware::RockWheel => "RockWheel",
        }
    }
    /// Short form under the player's sprite.
    pub fn short_label(self) -> &'static str {
        match self {
            Firmware::Stock => "stock",
            other => other.label(),
        }
    }
    /// Root-relative music folder this firmware lists.
    pub fn music_folder(self) -> &'static str {
        match self {
            Firmware::RockWheel => "Music",
            _ => "iPod_Control/Music",
        }
    }
    /// Whether a sync rebuilds `iPod_Control/iTunes/iTunesDB`.
    pub fn writes_itunesdb(self) -> bool {
        self != Firmware::RockWheel
    }
    /// Whether the iPod shows nothing without an iTunesDB. Rockbox still plays
    /// the files from its own database, so a missing one is only a warning.
    pub fn needs_itunesdb(self) -> bool {
        matches!(self, Firmware::Stock | Firmware::RepriseOs)
    }
    /// The decoders on the side that reads the iTunesDB.
    fn plays_everything(self) -> bool {
        matches!(self, Firmware::RepriseOs | Firmware::RockWheel)
    }
}

/// ext -> (iTunesDB filetype marker, kind string, needs the RepriseOS decoders)
pub const FORMATS: &[(&str, &[u8; 4], &str, bool)] = &[
    (".mp3", b"MP3 ", "MPEG audio file", false),
    (".m4a", b"M4A ", "AAC audio file", false),
    (".m4b", b"M4B ", "AAC audio book file", false),
    (".aac", b"M4A ", "AAC audio file", false),
    (".wav", b"WAV ", "WAV audio file", false),
    (".opus", b"WAV ", "Opus audio file", true),
    (".ogg", b"WAV ", "Ogg Vorbis audio file", true),
    (".oga", b"WAV ", "Ogg Vorbis audio file", true),
    (".flac", b"WAV ", "FLAC audio file", true),
];

pub fn format(ext: &str) -> Option<(&'static [u8; 4], &'static str, bool)> {
    FORMATS
        .iter()
        .find(|(e, ..)| *e == ext)
        .map(|(_, marker, kind, reprise)| (*marker, *kind, *reprise))
}

pub fn is_media(name: &str) -> bool {
    format(&ext_of(name)).is_some()
}

/// Lower-case extension with the dot, e.g. ".flac"; empty when there is none.
pub fn ext_of(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Whether `firmware` can play this file. Stock firmware plays WAV only up to
/// 16-bit / 48 kHz stereo.
pub fn playable(ext: &str, t: &TagInfo, firmware: Firmware) -> bool {
    let Some((_, _, needs_reprise)) = format(ext) else {
        return false;
    };
    if firmware.plays_everything() {
        return true;
    }
    if needs_reprise {
        return false;
    }
    !(ext == ".wav" && (t.bits > 16 || t.samplerate > 48_000 || t.channels > 2))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagInfo {
    pub title: String,
    pub artist: String,
    pub artists: Vec<String>,
    pub album: String,
    pub album_artist: String,
    pub genres: Vec<String>,
    pub composer: String,
    pub grouping: String,
    pub comment: String,
    pub track: u32,
    pub tracks: u32,
    pub disc: u32,
    pub discs: u32,
    pub year: u32,
    pub compilation: bool,
    pub bpm: u32,
    pub length_ms: u32,
    /// kbps
    pub bitrate: u32,
    pub samplerate: u32,
    pub channels: u32,
    pub bits: u32,
    pub codec: String,
    pub vbr: bool,
}

fn split(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        for part in v.split(';') {
            let part = part.trim();
            if !part.is_empty() && !out.iter().any(|o| o == part) {
                out.push(part.to_string());
            }
        }
    }
    out
}

fn leading_int(s: &str) -> u32 {
    let digits: String = s
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or(0)
}

/// First non-empty value of `key` across the file's tags (primary tag first).
fn first_string(tags: &[&Tag], key: &ItemKey) -> String {
    tags.iter()
        .filter_map(|t| t.get_string(key))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Opens a file for its tags and properties. lofty rejects a whole WAV over
/// one bad RIFF INFO entry, so a WAV it can't read is read again without its
/// INFO lists (its ID3 tags usually say the same and more).
pub fn open_tagged(path: &Path) -> Result<lofty::file::TaggedFile> {
    match lofty::read_from_path(path) {
        Ok(f) => Ok(f),
        Err(e) if ext_of(&path.to_string_lossy()) == ".wav" => {
            let bytes = wav_without_info(path).ok_or_else(|| anyhow!("{e}"))?;
            lofty::probe::Probe::new(std::io::Cursor::new(bytes))
                .set_file_type(lofty::file::FileType::Wav)
                .read()
                .map_err(|_| anyhow!("{e}"))
        }
        Err(e) => Err(anyhow!("{e}")),
    }
}

/// A WAV cut down to what tags and length need: its format chunk, its ID3
/// chunk and the data chunk's header (last, saying the true size, so the length
/// still comes out right), without the audio or anything else (INFO lists,
/// junk, the odd misaligned chunk). None if it isn't a RIFF WAVE file.
fn wav_without_info(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return None;
    }
    let (mut kept, mut data_header) = (Vec::new(), None);
    let mut at = 12u64;
    while at + 8 <= len {
        let mut h = [0u8; 8];
        f.seek(SeekFrom::Start(at)).ok()?;
        f.read_exact(&mut h).ok()?;
        let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as u64;
        let padded = size + (size & 1);
        match &h[0..4] {
            b"data" => data_header = Some(h),
            b"fmt " | b"id3 " | b"ID3 " if size <= 64 << 20 && at + 8 + size <= len => {
                let mut body = vec![0u8; padded.min(len - at - 8) as usize];
                f.read_exact(&mut body).ok()?;
                kept.extend_from_slice(&h);
                kept.extend_from_slice(&body);
            }
            _ => {}
        }
        at += 8 + padded;
    }
    let data = data_header?;
    let data_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let mut out = b"RIFF".to_vec();
    out.extend(
        (4 + kept.len() as u32 + 8)
            .saturating_add(data_size)
            .to_le_bytes(),
    );
    out.extend(b"WAVE");
    out.extend(kept);
    out.extend(data);
    Some(out)
}

/// The MusicBrainz ids of a file's album artist and artist, lowercase. None
/// when there is no id or several: then it can't be told whose is whose.
pub fn artist_ids(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(tagged) = open_tagged(path) else {
        return (None, None);
    };
    let one = |key: &ItemKey| {
        let mut ids: Vec<String> = tagged
            .tags()
            .iter()
            .flat_map(|t| t.get_strings(key))
            .flat_map(|s| s.split(['/', ';', ',', ' ', '\0']))
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty())
            .collect();
        ids.sort();
        ids.dedup();
        ids.pop().filter(|_| ids.is_empty())
    };
    (
        one(&ItemKey::MusicBrainzReleaseArtistId),
        one(&ItemKey::MusicBrainzArtistId),
    )
}

/// When an episode came out (Unix seconds), from its ID3 tag's release time.
/// Some podcast apps write that as "2/6/2025 11:43 AM", which is no ID3 time:
/// `lofty` leaves it out, and iTunes then takes 1 January of the year.
pub fn release_time(path: &Path) -> Option<i64> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 10];
    f.read_exact(&mut head).ok()?;
    let syncsafe = |b: &[u8]| b.iter().fold(0u32, |n, b| n << 7 | u32::from(b & 0x7F));
    // not one whose frames are scrambled or that has an extended header
    if &head[..3] != b"ID3" || !(3..=4).contains(&head[3]) || head[5] & 0xC0 != 0 {
        return None;
    }
    let mut left = u64::from(syncsafe(&head[6..]));
    while left > 10 {
        let mut frame = [0u8; 10];
        f.read_exact(&mut frame).ok()?;
        if frame[0] == 0 {
            return None; // padding
        }
        let size = if head[3] == 4 {
            syncsafe(&frame[4..8])
        } else {
            u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]])
        };
        left = left.checked_sub(10 + u64::from(size))?;
        if &frame[..4] != b"TDRL" {
            f.seek(SeekFrom::Current(i64::from(size))).ok()?;
            continue;
        }
        let mut text = vec![0u8; size.min(200) as usize];
        f.read_exact(&mut text).ok()?;
        // ASCII in any of ID3's encodings, past the byte that names it
        let text: String = text
            .iter()
            .skip(1)
            .filter(|b| b.is_ascii() && **b != 0)
            .map(|b| char::from(*b))
            .collect();
        return release_text(text.trim());
    }
    None
}

/// "2025-02-06T11:43:00" or "2/6/2025 11:43 AM", the month first. A bare year
/// says too little.
fn release_text(text: &str) -> Option<i64> {
    if !text.contains('/') {
        return text.get(..10).and_then(|_| crate::podcast::xml::date(text));
    }
    let mut words = text.split_whitespace();
    let mut day = words.next()?.split('/').map(|n| n.parse::<u32>().ok());
    let (m, d, y) = (day.next()??, day.next()??, day.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(1970..=2100).contains(&y) {
        return None;
    }
    let mut time = words.next().unwrap_or("0:00").split(':');
    let mut hour = time.next()?.parse::<u32>().ok()?;
    let minute = time.next()?.parse::<u32>().ok()?;
    match words.next().map(str::to_ascii_uppercase).as_deref() {
        Some("AM") => hour %= 12,
        Some("PM") => hour = hour % 12 + 12,
        _ => {}
    }
    if hour > 23 || minute > 59 {
        return None;
    }
    crate::podcast::xml::date(&format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:00Z"))
}

pub fn read(path: &Path) -> Result<TagInfo> {
    let ext = ext_of(&path.to_string_lossy());
    let tagged = open_tagged(path)?;
    let mut tags: Vec<&Tag> = Vec::new();
    if let Some(t) = tagged.primary_tag() {
        tags.push(t);
    }
    for t in tagged.tags() {
        if !tags.iter().any(|x| std::ptr::eq(*x, t)) {
            tags.push(t);
        }
    }

    let mut out = TagInfo {
        title: first_string(&tags, &ItemKey::TrackTitle),
        album: first_string(&tags, &ItemKey::AlbumTitle),
        album_artist: first_string(&tags, &ItemKey::AlbumArtist),
        composer: first_string(&tags, &ItemKey::Composer),
        grouping: {
            let g = first_string(&tags, &ItemKey::ContentGroup);
            if g.is_empty() {
                first_string(&tags, &ItemKey::AppleId3v2ContentGroup)
            } else {
                g
            }
        },
        comment: tags
            .iter()
            .filter_map(|t| t.comment())
            .map(|c| c.trim().to_string())
            .find(|c| !c.is_empty())
            .unwrap_or_default(),
        ..Default::default()
    };
    if let Some(t) = tags
        .iter()
        .find(|t| t.get_string(&ItemKey::TrackArtist).is_some())
    {
        out.artists = t
            .get_strings(&ItemKey::TrackArtist)
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
    }
    out.artist = out.artists.join(" & ");
    if let Some(t) = tags
        .iter()
        .find(|t| t.get_string(&ItemKey::Genre).is_some())
    {
        out.genres = split(t.get_strings(&ItemKey::Genre).map(str::to_string));
    }
    for t in &tags {
        out.track = if out.track == 0 {
            t.track().unwrap_or(0)
        } else {
            out.track
        };
        out.tracks = if out.tracks == 0 {
            t.track_total().unwrap_or(0)
        } else {
            out.tracks
        };
        out.disc = if out.disc == 0 {
            t.disk().unwrap_or(0)
        } else {
            out.disc
        };
        out.discs = if out.discs == 0 {
            t.disk_total().unwrap_or(0)
        } else {
            out.discs
        };
        out.year = if out.year == 0 {
            t.year().unwrap_or(0)
        } else {
            out.year
        };
    }
    if out.year == 0 {
        for key in [
            ItemKey::RecordingDate,
            ItemKey::Year,
            ItemKey::OriginalReleaseDate,
        ] {
            let y = leading_int(&first_string(&tags, &key));
            if y > 0 {
                out.year = y.min(9999);
                break;
            }
        }
    }
    let comp = first_string(&tags, &ItemKey::FlagCompilation).to_ascii_lowercase();
    out.compilation = matches!(comp.as_str(), "1" | "true" | "yes");
    let bpm = first_string(&tags, &ItemKey::IntegerBpm);
    let bpm = if bpm.is_empty() {
        first_string(&tags, &ItemKey::Bpm)
    } else {
        bpm
    };
    out.bpm = leading_int(&bpm);

    let props = tagged.properties();
    out.length_ms = props.duration().as_millis().min(u32::MAX as u128) as u32;
    out.bitrate = props
        .audio_bitrate()
        .or(props.overall_bitrate())
        .unwrap_or(0);
    out.samplerate = props.sample_rate().unwrap_or(0);
    out.channels = props.channels().unwrap_or(0) as u32;
    out.bits = props.bit_depth().unwrap_or(0) as u32;
    if ext == ".opus" {
        out.samplerate = 48_000; // Opus always decodes at 48 kHz
    }
    if matches!(ext.as_str(), ".m4a" | ".m4b") {
        if let Ok(mut f) = File::open(path) {
            if let Ok(mp4) = Mp4File::read_from(&mut f, ParseOptions::new().read_tags(false)) {
                out.codec = match mp4.properties().codec() {
                    Mp4Codec::ALAC => "alac".into(),
                    Mp4Codec::AAC => "aac".into(),
                    _ => String::new(),
                };
            }
        }
    }
    if ext == ".mp3" {
        out.vbr = mp3_is_vbr(path).unwrap_or(false);
    }
    Ok(out)
}

/// A Xing or VBRI header in the first MPEG frame marks a VBR file
/// ("Info" is the CBR variant of the Xing header).
fn mp3_is_vbr(path: &Path) -> std::io::Result<bool> {
    let mut f = File::open(path)?;
    let mut head = [0u8; 10];
    f.read_exact(&mut head)?;
    let mut start = 0u64;
    if &head[..3] == b"ID3" {
        let size = head[6..10]
            .iter()
            .fold(0u64, |acc, b| (acc << 7) | (*b as u64 & 0x7F));
        start = 10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 };
    }
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; 4096];
    let n = f.read(&mut buf)?;
    let buf = &buf[..n];
    Ok(buf.windows(4).any(|w| w == b"Xing" || w == b"VBRI"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wav_with_a_bad_info_list_still_gives_its_id3_tags() {
        use lofty::config::WriteOptions;
        use lofty::tag::{Tag, TagExt, TagType};
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("t.wav");
        // one second of 8 kHz 16-bit mono silence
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
        std::fs::write(&p, &wav).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Wonderwall".into());
        tag.set_album("Morning Glory?".into());
        tag.set_track(3);
        tag.save_to_path(&p, WriteOptions::default()).unwrap();
        // a LIST INFO chunk whose key lofty refuses
        let mut bytes = std::fs::read(&p).unwrap();
        let mut list = b"LIST".to_vec();
        list.extend(16u32.to_le_bytes());
        list.extend(b"INFO\x01\x02\x03\x04");
        list.extend(4u32.to_le_bytes());
        list.extend(b"abc\0");
        bytes.extend(&list);
        let riff = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&riff.to_le_bytes());
        std::fs::write(&p, &bytes).unwrap();
        assert!(lofty::read_from_path(&p).is_err(), "lofty alone refuses it");
        let t = read(&p).unwrap();
        assert_eq!(
            (t.title.as_str(), t.album.as_str(), t.track),
            ("Wonderwall", "Morning Glory?", 3)
        );
        assert_eq!((t.samplerate, t.length_ms), (8_000, 1_000));
    }

    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(ext_of("Music/A/B/01 Song.FLAC"), ".flac");
        assert_eq!(ext_of("Music/.hidden"), "");
        assert!(is_media("x.mp3"));
        assert!(!is_media("cover.jpg"));
    }

    #[test]
    fn playability_by_firmware() {
        let cd = TagInfo {
            bits: 16,
            samplerate: 44_100,
            channels: 2,
            ..Default::default()
        };
        let hires = TagInfo {
            bits: 24,
            samplerate: 96_000,
            channels: 2,
            ..Default::default()
        };
        assert!(playable(".mp3", &cd, Firmware::Stock));
        assert!(playable(".wav", &cd, Firmware::Stock));
        assert!(!playable(".wav", &hires, Firmware::Stock));
        assert!(!playable(".flac", &cd, Firmware::Stock));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Firmware::resolve("", dir.path()), Firmware::Stock);
        std::fs::create_dir_all(dir.path().join("Reprise/Firmware")).unwrap();
        assert_eq!(Firmware::resolve("", dir.path()), Firmware::RepriseOs);
        assert_eq!(Firmware::resolve("stock", dir.path()), Firmware::Stock);
        assert_eq!(
            Firmware::resolve("RepriseOS", Path::new("/nonexistent")),
            Firmware::RepriseOs
        );
        assert!(playable(".flac", &hires, Firmware::RepriseOs));
        assert!(!playable(".dsf", &cd, Firmware::RepriseOs));
    }

    #[test]
    fn genre_split() {
        assert_eq!(
            split(["Rock; Pop".to_string(), "Pop".to_string()].into_iter()),
            vec!["Rock", "Pop"]
        );
    }

    #[test]
    fn release_times_podcast_apps_write() {
        let at = |s: &str| crate::podcast::xml::date(s);
        assert_eq!(
            release_text("2/6/2025 11:43 AM"),
            at("2025-02-06T11:43:00Z")
        );
        assert_eq!(
            release_text("12/26/2024 3:50 PM"),
            at("2024-12-26T15:50:00Z")
        );
        assert_eq!(
            release_text("6/5/2025 12:05 AM"),
            at("2025-06-05T00:05:00Z")
        );
        assert_eq!(
            release_text("2025-02-06T11:43:00"),
            at("2025-02-06T11:43:00Z")
        );
        for no in [
            "",
            "2025",
            "26/12/2024 6:00 AM",
            "2/6",
            "2/6/2025 x:1",
            "soon",
        ] {
            assert_eq!(release_text(no), None, "{no}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.mp3");
        let mut frames = Vec::new();
        for (id, text) in [(b"TYER", "\x002022"), (b"TDRL", "\x002/6/2025 11:43 AM")] {
            frames.extend(id);
            frames.extend((text.len() as u32).to_be_bytes());
            frames.extend([0, 0]);
            frames.extend(text.as_bytes());
        }
        frames.extend([0; 30]);
        let mut file = b"ID3\x03\0\0\0\0\0".to_vec();
        file.push(frames.len() as u8);
        file.extend(&frames);
        std::fs::write(&path, &file).unwrap();
        assert_eq!(release_time(&path), at("2025-02-06T11:43:00Z"));
        std::fs::write(&path, &file[..40]).unwrap();
        assert_eq!(release_time(&path), None);
    }
}
