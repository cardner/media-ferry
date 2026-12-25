//! Tracks, artist objects and album objects on a Zune, laid out as the Zune
//! software writes them (and as squirt does):
//!
//! - track files at `Music/<Album Artist>/<Album>/NN Title.ext`;
//! - artist objects (format 0xB218) at `Artists/<Artist>.art`;
//! - album objects (format 0xBA03) at `Albums/<Album Artist>--<Album>.alb`,
//!   linked to their artist (0xDAB9), holding the cover (0xDC86, a JPEG within
//!   240×240) and referencing their tracks;
//! - tracks link to their album artist (0xDAB9) and album (0xDABB). A track
//!   with no links is filed under "Unknown Artist" / "Unknown Album".
//!
//! Everything goes through [`Link`], so the layout is tested against a fake
//! device in memory.

use std::collections::HashMap;

use squirt_mtp::container::op;
use squirt_mtp::dataset::{encode_string, Reader};
use squirt_mtp::device::prop;

use super::device::{AnyValue, Session, ZuneError};

/// The storage root, as a parent handle.
pub const ROOT: u32 = 0xFFFF_FFFF;

pub mod format {
    pub const FOLDER: u16 = 0x3001;
    pub const MP3: u16 = 0x3009;
    pub const WMA: u16 = 0xB901;
    pub const M4A: u16 = 0xB215;
    pub const ARTIST: u16 = 0xB218;
    pub const ALBUM: u16 = 0xBA03;
    /// Abstract audio/video playlist: its tracks are its references.
    pub const PLAYLIST: u16 = 0xBA05;
    pub const JPEG: u16 = 0x3801;
    /// A podcast (the Zune software calls it a series).
    pub const SHOW: u16 = 0xBA0B;
}

/// A property's value, as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropValue {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Str(String),
    /// Text as an array of 16-bit characters, for addresses and descriptions,
    /// which can be longer than a string's 254. Sent with a NUL at its end:
    /// without one the Zune reads on past it.
    Long(String),
}

impl PropValue {
    fn datatype(&self) -> u16 {
        match self {
            Self::U8(_) => 0x0002,
            Self::U16(_) => 0x0004,
            Self::U32(_) => 0x0006,
            Self::U64(_) => 0x0008,
            Self::Str(_) => 0xFFFF,
            Self::Long(_) => 0x4004,
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::U8(v) => vec![*v],
            Self::U16(v) => v.to_le_bytes().to_vec(),
            Self::U32(v) => v.to_le_bytes().to_vec(),
            Self::U64(v) => v.to_le_bytes().to_vec(),
            Self::Str(v) => encode_string(v),
            Self::Long(v) => {
                let chars: Vec<u16> = v.encode_utf16().chain([0]).collect();
                let mut out = (chars.len() as u32).to_le_bytes().to_vec();
                chars.iter().for_each(|c| out.extend(c.to_le_bytes()));
                out
            }
        }
    }
}

/// An ObjectPropList dataset for a new object.
fn encode_prop_list(props: &[(u16, PropValue)]) -> Vec<u8> {
    let mut out = (props.len() as u32).to_le_bytes().to_vec();
    for (code, value) in props {
        out.extend(0u32.to_le_bytes());
        out.extend(code.to_le_bytes());
        out.extend(value.datatype().to_le_bytes());
        out.extend(value.encode());
    }
    out
}

pub mod zprop {
    pub use squirt_mtp::device::prop::*;
    /// Handle of the linked artist object (Microsoft vendor property).
    pub const ARTIST_REF: u16 = 0xDAB9;
    /// Handle of the linked album object (Microsoft vendor property).
    pub const ALBUM_REF: u16 = 0xDABB;
    pub const SAMPLE_FORMAT: u16 = 0xDC81;
    pub const SAMPLE_DATA: u16 = 0xDC86;
    pub const DATE_AUTHORED: u16 = 0xDC47;
    pub const DESCRIPTION: u16 = 0xDC48;
    /// Both 1 on every podcast the Zune software made.
    pub const SHOW_KIND: u16 = 0xDA9C;
    pub const SHOW_STATE: u16 = 0xDA9D;
    /// Handle of an episode's podcast.
    pub const SHOW_REF: u16 = 0xDA9E;
    /// A podcast's feed, or an episode's file.
    pub const SOURCE_URL: u16 = 0xDD60;
    pub const SHOW_NAME: u16 = 0xDA9A;
    /// What an audio file is; [`AUDIO_PODCAST`] for an episode. It reads back
    /// as 0, but without it the Zune files an episode as a song.
    pub const META_GENRE: u16 = 0xDC95;
    pub const AUDIO_PODCAST: u16 = 64;
    /// Milliseconds into an episode it was left at.
    pub const PLACE: u16 = 0xDD62;
}

/// The device operations the writer needs. [`Session`] sends them over USB.
pub trait Link {
    /// The file names of `parent`'s children.
    fn children(&mut self, storage: u32, parent: u32) -> Result<Vec<(u32, String)>, ZuneError>;
    /// Creates an object. With `data`, its bytes are sent too; if sending
    /// them fails, the half-made object is deleted.
    fn create(
        &mut self,
        storage: u32,
        parent: u32,
        format: u16,
        props: &[(u16, PropValue)],
        data: Option<&[u8]>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<u32, ZuneError>;
    fn references(&mut self, handle: u32) -> Result<Vec<u32>, ZuneError>;
    fn set_references(&mut self, handle: u32, refs: &[u32]) -> Result<(), ZuneError>;
    /// A property's value as the device encodes it.
    fn prop_raw(&mut self, handle: u32, code: u16) -> Result<Vec<u8>, ZuneError>;
    fn set_prop(&mut self, handle: u32, code: u16, data: &[u8]) -> Result<(), ZuneError>;
    fn delete(&mut self, handle: u32) -> Result<(), ZuneError>;
    /// Whether the device takes objects of this format. The classic Zune
    /// has no artist objects (0xB218); the Zune HD does.
    fn supports(&self, format: u16) -> bool;
    /// The properties the device takes for `format`, or None when it won't
    /// say (then everything is sent). The classic Zune has no artist or album
    /// links on tracks: they join their album through its references.
    fn props_supported(&mut self, format: u16) -> Option<Vec<u16>>;
    /// The property `code` of every object of `format`. Podcasts are not among
    /// their folder's children, so this is how they are found.
    fn values(&mut self, format: u16, code: u16) -> Result<Vec<(u32, AnyValue)>, ZuneError>;
}

impl Link for Session {
    fn supports(&self, format: u16) -> bool {
        self.info.playback_formats.contains(&format)
    }

    fn props_supported(&mut self, format: u16) -> Option<Vec<u16>> {
        Session::props_supported(self, format).ok()
    }

    fn values(&mut self, format: u16, code: u16) -> Result<Vec<(u32, AnyValue)>, ZuneError> {
        let d = self.prop_list_of(0xFFFF_FFFF, format, code as u32, 0)?;
        let props = super::device::parse_prop_list(&d)
            .ok_or_else(|| ZuneError::Protocol("ObjectPropList was cut short".into()))?;
        Ok(props
            .into_iter()
            .filter_map(|(h, mut p)| Some((h, p.remove(&code)?)))
            .collect())
    }

    fn children(&mut self, storage: u32, parent: u32) -> Result<Vec<(u32, String)>, ZuneError> {
        if parent == ROOT {
            let handles = self.u32_array(op::GET_OBJECT_HANDLES, &[storage, 0, ROOT])?;
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                let raw = self.prop_raw(h, prop::OBJECT_FILE_NAME)?;
                out.push((h, decode_string(&raw)));
            }
            return Ok(out);
        }
        let (_, d) = self.transact(
            op::GET_OBJECT_PROP_LIST,
            &[parent, 0, prop::OBJECT_FILE_NAME as u32, 0, 1],
            None,
            &mut |_| {},
        )?;
        let props = super::device::parse_prop_list(&d)
            .ok_or_else(|| ZuneError::Protocol("ObjectPropList was cut short".into()))?;
        Ok(props
            .into_iter()
            .filter(|(h, _)| *h != parent)
            .filter_map(|(h, p)| match p.get(&prop::OBJECT_FILE_NAME) {
                Some(super::device::AnyValue::Str(name)) => Some((h, name.clone())),
                _ => None,
            })
            .collect())
    }

    fn create(
        &mut self,
        storage: u32,
        parent: u32,
        format: u16,
        props: &[(u16, PropValue)],
        data: Option<&[u8]>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<u32, ZuneError> {
        let size = data.map(|d| d.len() as u64).unwrap_or(0);
        let (params, _) = self.transact(
            op::SEND_OBJECT_PROP_LIST,
            &[
                storage,
                parent,
                format as u32,
                (size >> 32) as u32,
                size as u32,
            ],
            Some(&encode_prop_list(props)),
            &mut |_| {},
        )?;
        let handle = *params
            .get(2)
            .ok_or_else(|| ZuneError::Protocol("SendObjectPropList gave no handle".into()))?;
        // a handle can be one a deleted track had
        super::listing::forget(&self.found.serial, handle);
        if let Some(bytes) = data {
            if let Err(e) = self.transact(op::SEND_OBJECT, &[], Some(bytes), progress) {
                let _ = Link::delete(self, handle);
                return Err(e);
            }
        }
        Ok(handle)
    }

    fn references(&mut self, handle: u32) -> Result<Vec<u32>, ZuneError> {
        self.u32_array(op::GET_OBJECT_REFERENCES, &[handle])
    }

    fn set_references(&mut self, handle: u32, refs: &[u32]) -> Result<(), ZuneError> {
        self.transact(
            op::SET_OBJECT_REFERENCES,
            &[handle],
            Some(&encode_u32_array(refs)),
            &mut |_| {},
        )?;
        Ok(())
    }

    fn prop_raw(&mut self, handle: u32, code: u16) -> Result<Vec<u8>, ZuneError> {
        Ok(self
            .transact(
                op::GET_OBJECT_PROP_VALUE,
                &[handle, code as u32],
                None,
                &mut |_| {},
            )?
            .1)
    }

    fn set_prop(&mut self, handle: u32, code: u16, data: &[u8]) -> Result<(), ZuneError> {
        // ratings are read afresh each time anyway
        if code != super::track::RATING {
            super::listing::forget(&self.found.serial, handle);
        }
        self.transact(
            op::SET_OBJECT_PROP_VALUE,
            &[handle, code as u32],
            Some(data),
            &mut |_| {},
        )?;
        Ok(())
    }

    fn delete(&mut self, handle: u32) -> Result<(), ZuneError> {
        super::listing::forget(&self.found.serial, handle);
        self.transact(op::DELETE_OBJECT, &[handle, 0], None, &mut |_| {})?;
        Ok(())
    }
}

pub fn encode_u32_array(v: &[u32]) -> Vec<u8> {
    let mut out = (v.len() as u32).to_le_bytes().to_vec();
    v.iter().for_each(|r| out.extend(r.to_le_bytes()));
    out
}

fn decode_string(raw: &[u8]) -> String {
    Reader::new(raw).string().unwrap_or_default()
}

/// Text the Zune keeps as a string or as an array of characters.
pub fn long_text(v: &AnyValue) -> String {
    match v {
        AnyValue::Str(s) => s.clone(),
        AnyValue::Array(a) => {
            let chars: Vec<u16> = a
                .iter()
                .map(|&c| c as u16)
                .take_while(|&c| c != 0)
                .collect();
            String::from_utf16_lossy(&chars)
        }
        _ => String::new(),
    }
}

fn decode_u32(raw: &[u8]) -> Option<u32> {
    raw.get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// One track to put on the Zune.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub track_no: u16,
    pub disc: u16,
    pub discs: u16,
    pub year: u32,
    pub duration_ms: u32,
    /// MTP object format, one of [`format`]'s audio formats.
    pub format: u16,
    /// File extension without the dot.
    pub extension: String,
}

impl Track {
    /// The album artist the device files the track under.
    pub fn filed_artist(&self) -> &str {
        [&self.album_artist, &self.artist]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .map(|s| s.as_str())
            .unwrap_or("Unknown Artist")
    }

    pub fn filed_album(&self) -> &str {
        if self.album.trim().is_empty() {
            "Unknown Album"
        } else {
            &self.album
        }
    }

    /// The track number sent to the device. The Zune HD's disc number only
    /// takes 0 or 1, so on a multi-disc album disc 2 track 3 becomes 203.
    pub fn device_track_no(&self) -> u16 {
        let multi = self.discs > 1 || self.disc > 1;
        if multi && self.disc > 0 && self.track_no > 0 && self.track_no < 100 {
            self.disc * 100 + self.track_no
        } else {
            self.track_no
        }
    }

    /// `NN Title.ext` (the device may rename it).
    pub fn file_name(&self) -> String {
        match self.device_track_no() {
            0 => format!("{}.{}", safe_name(&self.title), self.extension),
            n => format!("{n:02} {}.{}", safe_name(&self.title), self.extension),
        }
    }
}

/// Text as the Zune can show it. Its fonts cover Windows-1252, so
/// punctuation outside that set (U+2010 HYPHEN, thin spaces, primes, …)
/// shows as a box: it becomes the nearest character inside it, and invisible
/// characters are dropped. Letters are left alone.
/// A year worth sending: a Zune refuses a whole track (SendObjectPropList,
/// 0x2002) dated year 1, as a `0001-01-01` date tag reads.
pub fn plausible_year(year: u32) -> bool {
    (1800..=2100).contains(&year)
}

pub fn zune_text(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2043}' | '\u{2212}' | '\u{FE63}'
            | '\u{FF0D}' => Some('-'),
            '\u{2015}' => Some('\u{2014}'),
            '\u{2032}' | '\u{201B}' | '\u{02BC}' | '\u{FF07}' => Some('\''),
            '\u{2033}' | '\u{201F}' | '\u{FF02}' => Some('"'),
            '\u{2024}' => Some('.'),
            '\u{2044}' | '\u{2215}' => Some('/'),
            '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => Some(' '),
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' => None,
            c => Some(c),
        })
        .collect()
}

/// A playlist's name on the Zune: without emoji, which it has no letters for
/// ("🟠 New Music" → "New Music").
fn playlist_name(s: &str) -> String {
    let plain: String = zune_text(s)
        .chars()
        .filter(|&c| c <= '\u{FFFF}' && c != '\u{FE0F}')
        .collect();
    match plain.trim() {
        "" => zune_text(s),
        name => name.to_string(),
    }
}

/// A string made safe as a device file name.
pub fn safe_name(s: &str) -> String {
    let cleaned: String = zune_text(s)
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.').to_string();
    if trimmed.is_empty() {
        "_".into()
    } else {
        trimmed
    }
}

fn s(code: u16, v: &str) -> (u16, PropValue) {
    (code, PropValue::Str(zune_text(v)))
}

/// A podcast, as the Zune keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Show {
    pub title: String,
    pub author: String,
    /// Its feed.
    pub url: String,
}

/// One episode to put on the Zune.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Episode {
    pub title: String,
    pub author: String,
    pub description: String,
    /// Where its file came from.
    pub url: String,
    /// `YYYYMMDDTHHMMSS.0`, or empty.
    pub published: String,
    pub duration_ms: u32,
    /// MTP object format, one of [`format`]'s audio formats.
    pub format: u16,
    /// File extension without the dot.
    pub extension: String,
}

/// `s` cut to at most `max` UTF-16 units, as MTP counts them.
fn cut(s: &str, max: usize) -> String {
    let mut left = max;
    s.chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left -= c.len_utf16().min(left);
            fits
        })
        .collect()
}

/// A pushed track: its handle and its album object's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pushed {
    pub handle: u32,
    pub album: u32,
    pub cover_set: bool,
}

/// Writes tracks and their artist and album objects, remembering the folders
/// and objects it has looked up.
pub struct Writer<'a, L: Link> {
    link: &'a mut L,
    storage: u32,
    names: HashMap<u32, HashMap<String, u32>>,
    covered: HashMap<u32, bool>,
    props: HashMap<u16, Option<Vec<u16>>>,
}

impl<'a, L: Link> Writer<'a, L> {
    pub fn new(link: &'a mut L, storage: u32) -> Self {
        Writer {
            link,
            storage,
            names: HashMap::new(),
            covered: HashMap::new(),
            props: HashMap::new(),
        }
    }

    fn find(&mut self, parent: u32, name: &str) -> Result<Option<u32>, ZuneError> {
        if !self.names.contains_key(&parent) {
            let kids = self.link.children(self.storage, parent)?;
            self.names
                .insert(parent, kids.into_iter().map(|(h, n)| (n, h)).collect());
        }
        Ok(self.names[&parent].get(name).copied())
    }

    /// `props` without the ones the device doesn't take for `format`.
    fn taken(&mut self, format: u16, props: Vec<(u16, PropValue)>) -> Vec<(u16, PropValue)> {
        let link = &mut self.link;
        let ok = self
            .props
            .entry(format)
            .or_insert_with(|| link.props_supported(format));
        match ok {
            Some(ok) => props
                .into_iter()
                .filter(|(c, _)| *c == prop::OBJECT_FILE_NAME || ok.contains(c))
                .collect(),
            None => props,
        }
    }

    fn make(
        &mut self,
        parent: u32,
        format: u16,
        props: &[(u16, PropValue)],
    ) -> Result<u32, ZuneError> {
        let sent = self.taken(format, props.to_vec());
        let h = self
            .link
            .create(self.storage, parent, format, &sent, None, &mut |_| {})?;
        if let Some((_, PropValue::Str(name))) =
            props.iter().find(|(c, _)| *c == prop::OBJECT_FILE_NAME)
        {
            self.names
                .entry(parent)
                .or_default()
                .insert(name.clone(), h);
        }
        if format == format::FOLDER {
            self.names.insert(h, HashMap::new());
        }
        Ok(h)
    }

    /// Makes or updates the playlist `name` in Playlists, holding `tracks` in
    /// order. `existing` is its handle from an earlier sync; if that is gone (the
    /// playlist was deleted on the Zune) it is made again. Returns its handle.
    pub fn playlist(
        &mut self,
        existing: Option<u32>,
        name: &str,
        tracks: &[u32],
    ) -> Result<u32, ZuneError> {
        let still_there = existing.filter(|&h| self.link.prop_raw(h, prop::OBJECT_FORMAT).is_ok());
        let h = match still_there {
            Some(h) => h,
            None => {
                let dir = self.folder(ROOT, "Playlists")?;
                let shown = playlist_name(name);
                let file = format!("{}.pla", safe_name(&shown));
                self.make(
                    dir,
                    format::PLAYLIST,
                    &[s(prop::OBJECT_FILE_NAME, &file), s(prop::NAME, &shown)],
                )?
            }
        };
        self.link.set_references(h, tracks)?;
        Ok(h)
    }

    /// Deletes one object (a playlist Media Ferry made). Gone already is fine.
    pub fn remove_object(&mut self, handle: u32) -> Result<(), ZuneError> {
        if self.link.prop_raw(handle, prop::OBJECT_FORMAT).is_err() {
            return Ok(());
        }
        self.link.delete(handle)?;
        for names in self.names.values_mut() {
            names.retain(|_, h| *h != handle);
        }
        Ok(())
    }

    fn folder(&mut self, parent: u32, name: &str) -> Result<u32, ZuneError> {
        match self.find(parent, name)? {
            Some(h) => Ok(h),
            None => self.make(parent, format::FOLDER, &[s(prop::OBJECT_FILE_NAME, name)]),
        }
    }

    /// The artist object, on a Zune that has them.
    fn artist(&mut self, name: &str) -> Result<Option<u32>, ZuneError> {
        if !self.link.supports(format::ARTIST) {
            return Ok(None);
        }
        let dir = self.folder(ROOT, "Artists")?;
        let file = format!("{}.art", safe_name(name));
        match self.find(dir, &file)? {
            Some(h) => Ok(Some(h)),
            None => self
                .make(
                    dir,
                    format::ARTIST,
                    &[s(prop::OBJECT_FILE_NAME, &file), s(prop::NAME, name)],
                )
                .map(Some),
        }
    }

    fn album(&mut self, t: &Track, artist: Option<u32>) -> Result<u32, ZuneError> {
        let dir = self.folder(ROOT, "Albums")?;
        let file = format!(
            "{}--{}.alb",
            safe_name(t.filed_artist()),
            safe_name(t.filed_album())
        );
        if let Some(h) = self.find(dir, &file)? {
            return Ok(h);
        }
        let mut props = vec![
            s(prop::OBJECT_FILE_NAME, &file),
            s(prop::NAME, t.filed_album()),
            s(prop::ARTIST, t.filed_artist()),
        ];
        if let Some(a) = artist {
            props.push((zprop::ARTIST_REF, PropValue::U32(a)));
        }
        if plausible_year(t.year) {
            props.push(s(
                zprop::DATE_AUTHORED,
                &format!("{:04}0101T000000.0", t.year),
            ));
        }
        let h = self.make(dir, format::ALBUM, &props)?;
        self.covered.insert(h, false);
        Ok(h)
    }

    fn has_cover(&mut self, album: u32) -> bool {
        if let Some(&c) = self.covered.get(&album) {
            return c;
        }
        let c = self
            .link
            .prop_raw(album, zprop::SAMPLE_DATA)
            .ok()
            .and_then(|raw| decode_u32(&raw))
            .is_some_and(|n| n > 0);
        self.covered.insert(album, c);
        c
    }

    /// Puts one track on the Zune with its artist and album objects. `cover`
    /// (a JPEG within 240×240) is set when the album has none yet.
    pub fn push(
        &mut self,
        t: &Track,
        bytes: &[u8],
        cover: Option<&[u8]>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Pushed, ZuneError> {
        let music = self.folder(ROOT, "Music")?;
        let artist_dir = self.folder(music, &safe_name(t.filed_artist()))?;
        let album_dir = self.folder(artist_dir, &safe_name(t.filed_album()))?;
        // Tracks link to the album artist, so "A feat. B" adds no artist of its own.
        let artist = self.artist(t.filed_artist())?;
        let album = self.album(t, artist)?;

        let mut props = vec![
            s(prop::OBJECT_FILE_NAME, &t.file_name()),
            s(prop::NAME, &t.title),
            s(
                prop::ARTIST,
                if t.artist.is_empty() {
                    t.filed_artist()
                } else {
                    &t.artist
                },
            ),
            s(prop::ALBUM_NAME, t.filed_album()),
            s(prop::ALBUM_ARTIST, t.filed_artist()),
            (prop::DURATION, PropValue::U32(t.duration_ms)),
            (zprop::ALBUM_REF, PropValue::U32(album)),
        ];
        if let Some(a) = artist {
            props.push((zprop::ARTIST_REF, PropValue::U32(a)));
        }
        if t.device_track_no() > 0 {
            props.push((prop::TRACK, PropValue::U16(t.device_track_no())));
        }
        if !t.genre.is_empty() {
            props.push(s(prop::GENRE, &t.genre));
        }
        if plausible_year(t.year) {
            props.push(s(
                zprop::DATE_AUTHORED,
                &format!("{:04}0101T000000.0", t.year),
            ));
        }
        let props = self.taken(t.format, props);
        let handle = self.link.create(
            self.storage,
            album_dir,
            t.format,
            &props,
            Some(bytes),
            progress,
        )?;

        // A track out of its album is missing from the classic's Albums
        // menu, so one that can't be linked is taken off again.
        let linked = self.link.references(album).and_then(|mut refs| {
            if refs.contains(&handle) {
                return Ok(());
            }
            refs.push(handle);
            self.link.set_references(album, &refs)
        });
        if let Err(e) = linked {
            return Err(match self.link.delete(handle) {
                Ok(()) => e,
                Err(_) => {
                    ZuneError::Protocol(format!("{e}; the track was sent but is not in its album"))
                }
            });
        }
        let mut cover_set = false;
        if let Some(jpeg) = cover {
            if !self.has_cover(album) {
                // A cover the device refuses does not undo the track.
                cover_set = self.set_cover(album, jpeg);
                self.covered.insert(album, true);
            }
        }
        Ok(Pushed {
            handle,
            album,
            cover_set,
        })
    }

    pub(super) fn parent_of(&mut self, handle: u32) -> Option<u32> {
        let raw = self.link.prop_raw(handle, prop::PARENT_OBJECT).ok()?;
        decode_u32(&raw).filter(|&p| p != 0 && p != ROOT)
    }

    /// Deletes `folder` if it is an empty one inside `Podcasts`.
    pub(super) fn tidy_podcast_folder(&mut self, folder: u32) {
        let podcasts = self.find(ROOT, "Podcasts").ok().flatten();
        if podcasts.is_none() || self.parent_of(folder) != podcasts {
            return;
        }
        let empty = self
            .link
            .children(self.storage, folder)
            .is_ok_and(|kids| kids.is_empty());
        if empty {
            let _ = self.remove_object(folder);
        }
    }

    /// The podcast's object, found by its feed or its name, or made. Shows the
    /// Zune software made are used as they are.
    fn show(&mut self, show: &Show, cover: Option<&[u8]>) -> Result<u32, ZuneError> {
        for (code, wanted) in [
            (zprop::SOURCE_URL, show.url.clone()),
            (prop::NAME, cut(&zune_text(&show.title), 200)),
        ] {
            let found = self.link.values(format::SHOW, code)?;
            let same = |v: &AnyValue| !wanted.is_empty() && long_text(v) == wanted;
            if let Some((h, _)) = found.iter().find(|(_, v)| same(v)) {
                return Ok(*h);
            }
        }
        let dir = self.folder(ROOT, "Series")?;
        let title = cut(&show.title, 200);
        let h = self.make(
            dir,
            format::SHOW,
            &[
                s(
                    prop::OBJECT_FILE_NAME,
                    &format!("{}.ser", cut(&safe_name(&title), 100)),
                ),
                s(prop::NAME, &title),
                s(prop::ARTIST, &cut(&show.author, 200)),
                (zprop::SHOW_KIND, PropValue::U8(1)),
                (zprop::SHOW_STATE, PropValue::U32(1)),
                (zprop::SOURCE_URL, PropValue::Long(show.url.clone())),
            ],
        )?;
        if let Some(jpeg) = cover {
            self.set_cover(h, jpeg);
        }
        Ok(h)
    }

    /// Sets an album's or podcast's picture. False when the Zune refuses it.
    fn set_cover(&mut self, object: u32, jpeg: &[u8]) -> bool {
        let mut data = (jpeg.len() as u32).to_le_bytes().to_vec();
        data.extend_from_slice(jpeg);
        let set = self
            .link
            .set_prop(object, zprop::SAMPLE_DATA, &data)
            .is_ok();
        if set {
            let format = format::JPEG.to_le_bytes();
            let _ = self.link.set_prop(object, zprop::SAMPLE_FORMAT, &format);
        }
        set
    }

    /// Puts one episode on the Zune, under Podcasts, with its podcast made if
    /// it isn't there yet. `cover` is a JPEG within 240×240. Returns the
    /// episode's handle.
    pub fn push_episode(
        &mut self,
        show: &Show,
        e: &Episode,
        bytes: &[u8],
        cover: Option<&[u8]>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<u32, ZuneError> {
        let podcasts = self.folder(ROOT, "Podcasts")?;
        let dir = self.folder(podcasts, &cut(&safe_name(&show.title), 100))?;
        let series = self.show(show, cover)?;
        let title = cut(&e.title, 200);
        let stem = cut(&safe_name(&title), 100);
        let mut file = format!("{stem}.{}", e.extension);
        let mut n = 2;
        while self.find(dir, &file)?.is_some() {
            file = format!("{stem} ({n}).{}", e.extension);
            n += 1;
        }
        let mut props = vec![
            s(prop::OBJECT_FILE_NAME, &file),
            s(prop::NAME, &title),
            s(prop::ARTIST, &cut(&e.author, 200)),
            (prop::DURATION, PropValue::U32(e.duration_ms)),
            (zprop::META_GENRE, PropValue::U16(zprop::AUDIO_PODCAST)),
            (zprop::SHOW_REF, PropValue::U32(series)),
            s(zprop::SHOW_NAME, &cut(&show.title, 200)),
            (zprop::PLACE, PropValue::U32(0)),
            (zprop::SOURCE_URL, PropValue::Long(e.url.clone())),
            (
                zprop::DESCRIPTION,
                PropValue::Long(cut(&zune_text(&e.description), 1000)),
            ),
        ];
        if !e.published.is_empty() {
            props.push(s(zprop::DATE_AUTHORED, &e.published));
        }
        let props = self.taken(e.format, props);
        let h = self
            .link
            .create(self.storage, dir, e.format, &props, Some(bytes), progress)?;
        self.names.entry(dir).or_default().insert(file, h);
        Ok(h)
    }

    /// Deletes tracks, takes them out of their albums, deletes albums left
    /// empty, then album and artist folders left empty (never `Music`). The
    /// classic Zune keeps an emptied album object until the session ends,
    /// then removes it itself.
    /// A track already gone counts as deleted. Returns the handles deleted.
    pub fn delete_tracks(&mut self, tracks: &[u32]) -> Vec<u32> {
        let mut deleted = Vec::new();
        let mut albums: Vec<u32> = Vec::new();
        let mut folders: Vec<u32> = Vec::new();
        for &t in tracks {
            let album = self
                .link
                .prop_raw(t, zprop::ALBUM_REF)
                .ok()
                .and_then(|r| decode_u32(&r));
            let parent = self
                .link
                .prop_raw(t, prop::PARENT_OBJECT)
                .ok()
                .and_then(|r| decode_u32(&r));
            if parent.is_none() && album.is_none() {
                deleted.push(t); // not on the device any more
                continue;
            }
            if self.link.delete(t).is_err() {
                continue;
            }
            deleted.push(t);
            if let Some(a) = album.filter(|&a| a != 0 && !albums.contains(&a)) {
                albums.push(a);
            }
            if let Some(p) = parent.filter(|&p| p != 0 && p != ROOT && !folders.contains(&p)) {
                folders.push(p);
            }
        }
        for a in albums {
            let Ok(refs) = self.link.references(a) else {
                continue; // the device removed it already
            };
            let left: Vec<u32> = refs
                .iter()
                .copied()
                .filter(|r| !deleted.contains(r))
                .collect();
            if left.is_empty() {
                let _ = self.link.delete(a);
            } else if left.len() != refs.len() {
                let _ = self.link.set_references(a, &left);
            }
        }
        // album folders, then the artist folders above them
        for _ in 0..2 {
            let mut next = Vec::new();
            for f in folders {
                let Ok(kids) = self.link.children(self.storage, f) else {
                    continue;
                };
                if !kids.is_empty() {
                    continue;
                }
                let parent = self
                    .link
                    .prop_raw(f, prop::PARENT_OBJECT)
                    .ok()
                    .and_then(|r| decode_u32(&r));
                let name = parent
                    .and_then(|p| self.link.prop_raw(p, prop::OBJECT_FILE_NAME).ok())
                    .map(|r| decode_string(&r))
                    .unwrap_or_default();
                if self.link.delete(f).is_err() {
                    continue;
                }
                if let Some(p) =
                    parent.filter(|&p| p != ROOT && name != "Music" && !next.contains(&p))
                {
                    next.push(p);
                }
            }
            folders = next;
        }
        self.names.clear();
        self.covered.clear();
        deleted
    }
}

#[cfg(test)]
pub mod fake {
    //! A Zune in memory, for tests.
    use super::*;

    #[derive(Debug, Clone, Default)]
    pub struct Object {
        pub parent: u32,
        pub format: u16,
        pub props: HashMap<u16, PropValue>,
        pub data: Vec<u8>,
        pub refs: Vec<u32>,
        pub raw: HashMap<u16, Vec<u8>>,
    }

    impl Object {
        pub fn name(&self) -> String {
            match self.props.get(&prop::OBJECT_FILE_NAME) {
                Some(PropValue::Str(s)) => s.clone(),
                _ => String::new(),
            }
        }
        pub fn str(&self, code: u16) -> String {
            match self.props.get(&code) {
                Some(PropValue::Str(s)) => s.clone(),
                _ => String::new(),
            }
        }
        pub fn u32(&self, code: u16) -> u32 {
            match self.props.get(&code) {
                Some(PropValue::U32(v)) => *v,
                Some(PropValue::U16(v)) => *v as u32,
                _ => 0,
            }
        }
    }

    #[derive(Default)]
    pub struct Fake {
        pub objects: HashMap<u32, Object>,
        pub next: u32,
        /// SendObject fails for data this long.
        pub fail_send_len: Option<usize>,
        /// Formats it refuses, as the classic Zune refuses artist objects.
        pub unsupported: Vec<u16>,
        /// Properties it takes, per format (all when not listed).
        pub props: HashMap<u16, Vec<u16>>,
        /// How each send of a file goes, in turn: `Some(code)` fails it with
        /// that MTP response, `None` (or an empty script) lets it through.
        pub send_script: std::collections::VecDeque<Option<u16>>,
        /// After this many files have gone through, the Zune is unplugged
        /// while the next one is sent: that and every later call fails.
        pub unplug_after: Option<usize>,
        /// Files that went through.
        pub sent: usize,
        /// Unplugged.
        pub gone: bool,
        /// How each SetObjectReferences goes, in turn, as `send_script`.
        pub link_script: std::collections::VecDeque<Option<u16>>,
        /// Objects it will not delete.
        pub undeletable: Vec<u32>,
    }

    impl Fake {
        pub fn path_of(&self, mut h: u32) -> String {
            let mut parts = Vec::new();
            while let Some(o) = self.objects.get(&h) {
                parts.push(o.name());
                h = o.parent;
            }
            parts.reverse();
            parts.join("/")
        }
        pub fn by_path(&self, path: &str) -> Option<u32> {
            self.objects
                .keys()
                .copied()
                .find(|&h| self.path_of(h) == path)
        }
        pub fn paths(&self) -> Vec<String> {
            let mut v: Vec<String> = self.objects.keys().map(|&h| self.path_of(h)).collect();
            v.sort();
            v
        }
    }

    fn missing() -> ZuneError {
        ZuneError::Protocol("response 0x2009".into())
    }

    impl Fake {
        /// Fails the call when the Zune has been unplugged.
        fn plugged(&self) -> Result<(), ZuneError> {
            if self.gone {
                return Err(ZuneError::Protocol("io: device disconnected".into()));
            }
            Ok(())
        }
    }

    impl Link for Fake {
        fn supports(&self, format: u16) -> bool {
            !self.unsupported.contains(&format)
        }
        fn props_supported(&mut self, format: u16) -> Option<Vec<u16>> {
            self.props.get(&format).cloned()
        }
        fn values(&mut self, format: u16, code: u16) -> Result<Vec<(u32, AnyValue)>, ZuneError> {
            self.plugged()?;
            Ok(self
                .objects
                .iter()
                .filter(|(_, o)| o.format == format)
                .filter_map(|(&h, o)| {
                    let v = match o.props.get(&code)? {
                        PropValue::Str(s) | PropValue::Long(s) => AnyValue::Str(s.clone()),
                        PropValue::U8(n) => AnyValue::Int(i128::from(*n)),
                        PropValue::U16(n) => AnyValue::Int(i128::from(*n)),
                        PropValue::U32(n) => AnyValue::Int(i128::from(*n)),
                        PropValue::U64(n) => AnyValue::Int(i128::from(*n)),
                    };
                    Some((h, v))
                })
                .collect())
        }
        fn children(&mut self, _: u32, parent: u32) -> Result<Vec<(u32, String)>, ZuneError> {
            self.plugged()?;
            if parent != ROOT && !self.objects.contains_key(&parent) {
                return Err(missing());
            }
            Ok(self
                .objects
                .iter()
                .filter(|(_, o)| o.parent == parent)
                .map(|(&h, o)| (h, o.name()))
                .collect())
        }
        fn create(
            &mut self,
            _: u32,
            parent: u32,
            format: u16,
            props: &[(u16, PropValue)],
            data: Option<&[u8]>,
            progress: &mut dyn FnMut(usize),
        ) -> Result<u32, ZuneError> {
            self.plugged()?;
            if !self.supports(format) {
                return Err(ZuneError::Protocol(
                    "SendObjectPropList: response 0x2016".into(),
                ));
            }
            if let Some(ok) = self.props.get(&format) {
                if props.iter().any(|(c, _)| !ok.contains(c)) {
                    return Err(ZuneError::Protocol(
                        "SendObjectPropList: response 0xa801".into(),
                    ));
                }
            }
            if data.map(<[u8]>::len) == self.fail_send_len && data.is_some() {
                return Err(ZuneError::Protocol("SendObject: response 0x2002".into()));
            }
            if data.is_some() && self.unplug_after.is_some_and(|n| self.sent >= n) {
                self.gone = true;
                self.plugged()?;
            }
            if data.is_some() {
                if let Some(code) = self.send_script.pop_front().flatten() {
                    return Err(ZuneError::Protocol(format!(
                        "SendObject: response {code:#06x}"
                    )));
                }
                self.sent += 1;
            }
            self.next += 1;
            let h = self.next;
            let o = Object {
                parent,
                format,
                props: props.iter().cloned().collect(),
                data: data.unwrap_or_default().to_vec(),
                ..Object::default()
            };
            if let Some(d) = data {
                progress(d.len());
            }
            self.objects.insert(h, o);
            Ok(h)
        }
        fn references(&mut self, h: u32) -> Result<Vec<u32>, ZuneError> {
            self.plugged()?;
            self.objects
                .get(&h)
                .map(|o| o.refs.clone())
                .ok_or_else(missing)
        }
        fn set_references(&mut self, h: u32, refs: &[u32]) -> Result<(), ZuneError> {
            self.plugged()?;
            if let Some(code) = self.link_script.pop_front().flatten() {
                return Err(ZuneError::Protocol(format!(
                    "SetObjectReferences: response {code:#06x}"
                )));
            }
            self.objects.get_mut(&h).ok_or_else(missing)?.refs = refs.to_vec();
            Ok(())
        }
        fn prop_raw(&mut self, h: u32, code: u16) -> Result<Vec<u8>, ZuneError> {
            self.plugged()?;
            let o = self.objects.get(&h).ok_or_else(missing)?;
            if let Some(r) = o.raw.get(&code) {
                return Ok(r.clone());
            }
            Ok(match (code, o.props.get(&code)) {
                (prop::PARENT_OBJECT, _) => o.parent.to_le_bytes().to_vec(),
                (_, Some(v)) => v.encode(),
                (_, None) => 0u32.to_le_bytes().to_vec(),
            })
        }
        fn set_prop(&mut self, h: u32, code: u16, data: &[u8]) -> Result<(), ZuneError> {
            self.plugged()?;
            self.objects
                .get_mut(&h)
                .ok_or_else(missing)?
                .raw
                .insert(code, data.to_vec());
            Ok(())
        }
        fn delete(&mut self, h: u32) -> Result<(), ZuneError> {
            self.plugged()?;
            if self.undeletable.contains(&h) {
                return Err(ZuneError::Protocol("response 0x2002".into()));
            }
            self.objects.remove(&h).map(|_| ()).ok_or_else(missing)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;

    #[test]
    fn playlist_names_lose_their_emoji() {
        assert_eq!(playlist_name("🟠 New Music"), "New Music");
        assert_eq!(playlist_name("❤️ Björk 2024"), "❤ Björk 2024");
        assert_eq!(playlist_name("🟠"), "🟠");
    }

    pub fn track(title: &str, no: u16) -> Track {
        Track {
            title: title.into(),
            artist: "Björk".into(),
            album: "Post".into(),
            album_artist: "Björk".into(),
            track_no: no,
            year: 1995,
            duration_ms: 1000,
            format: format::MP3,
            extension: "mp3".into(),
            ..Track::default()
        }
    }

    #[test]
    fn a_track_lands_in_music_with_its_artist_and_album_objects() {
        let mut dev = Fake::default();
        let mut w = Writer::new(&mut dev, 0x10001);
        let a = w
            .push(&track("Army of Me", 1), b"one", Some(b"jpeg"), &mut |_| {})
            .unwrap();
        let b = w
            .push(
                &track("Hyperballad", 2),
                b"two",
                Some(b"jpeg2"),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(a.album, b.album, "one album object");
        assert!(a.cover_set && !b.cover_set, "the cover is set once");
        assert_eq!(
            dev.paths(),
            [
                "Albums",
                "Albums/Björk--Post.alb",
                "Artists",
                "Artists/Björk.art",
                "Music",
                "Music/Björk",
                "Music/Björk/Post",
                "Music/Björk/Post/01 Army of Me.mp3",
                "Music/Björk/Post/02 Hyperballad.mp3",
            ]
        );
        let album = &dev.objects[&a.album];
        assert_eq!(album.refs, [a.handle, b.handle]);
        assert_eq!(album.str(zprop::DATE_AUTHORED), "19950101T000000.0");
        let artist = dev.by_path("Artists/Björk.art").unwrap();
        assert_eq!(album.u32(zprop::ARTIST_REF), artist);
        let t = &dev.objects[&a.handle];
        assert_eq!(
            (t.u32(zprop::ALBUM_REF), t.u32(zprop::ARTIST_REF)),
            (a.album, artist)
        );
        assert_eq!(t.data, b"one");
        let mut cover = 4u32.to_le_bytes().to_vec();
        cover.extend(b"jpeg");
        assert_eq!(album.raw[&zprop::SAMPLE_DATA], cover);
    }

    #[test]
    fn a_zune_without_artist_objects_gets_albums_only() {
        // what the classic Zune under test reports
        let classic = HashMap::from([
            (
                format::ALBUM,
                vec![
                    prop::OBJECT_FILE_NAME,
                    prop::NAME,
                    prop::ARTIST,
                    zprop::SAMPLE_DATA,
                    zprop::SAMPLE_FORMAT,
                ],
            ),
            (
                format::MP3,
                vec![
                    prop::OBJECT_FILE_NAME,
                    prop::NAME,
                    prop::ARTIST,
                    prop::ALBUM_NAME,
                    prop::ALBUM_ARTIST,
                    prop::TRACK,
                    prop::GENRE,
                    prop::DURATION,
                    zprop::DATE_AUTHORED,
                ],
            ),
        ]);
        let mut dev = Fake {
            unsupported: vec![format::ARTIST],
            props: classic,
            ..Fake::default()
        };
        let a = Writer::new(&mut dev, 1)
            .push(&track("A", 1), b"a", None, &mut |_| {})
            .unwrap();
        assert!(
            !dev.paths().iter().any(|p| p.starts_with("Artists")),
            "{:?}",
            dev.paths()
        );
        // no links on the track: it joins its album through the album's references
        let t = &dev.objects[&a.handle];
        assert_eq!((t.u32(zprop::ALBUM_REF), t.u32(zprop::ARTIST_REF)), (0, 0));
        assert_eq!(t.str(prop::ALBUM_NAME), "Post");
        assert_eq!(t.str(zprop::DATE_AUTHORED), "19950101T000000.0");
        let album = &dev.objects[&a.album];
        assert_eq!(
            (
                album.u32(zprop::ARTIST_REF),
                album.str(zprop::DATE_AUTHORED).as_str()
            ),
            (0, "")
        );
        assert_eq!(album.refs, [a.handle]);
    }

    #[test]
    fn punctuation_the_zune_cannot_show_is_replaced() {
        assert_eq!(zune_text("Anti\u{2010}Flag"), "Anti-Flag");
        assert_eq!(zune_text("a\u{2009}b\u{200B}c"), "a bc");
        // in Windows-1252, so kept: curly quotes, en/em dashes, letters
        assert_eq!(
            zune_text("Gato’s – “Björk” — Ærø"),
            "Gato’s – “Björk” — Ærø"
        );
        let mut t = track("Hyper\u{2010}ballad", 1);
        t.artist = "Anti\u{2010}Flag".into();
        let mut dev = Fake::default();
        let p = Writer::new(&mut dev, 1)
            .push(&t, b"a", None, &mut |_| {})
            .unwrap();
        let o = &dev.objects[&p.handle];
        assert_eq!(
            (o.str(prop::NAME).as_str(), o.str(prop::ARTIST).as_str()),
            ("Hyper-ballad", "Anti-Flag")
        );
        assert_eq!(o.name(), "01 Hyper-ballad.mp3");
    }

    #[test]
    fn existing_folders_and_objects_are_reused() {
        let mut dev = Fake::default();
        Writer::new(&mut dev, 1)
            .push(&track("A", 1), b"a", None, &mut |_| {})
            .unwrap();
        let before = dev.objects.len();
        // a new writer looks the folders up on the device
        Writer::new(&mut dev, 1)
            .push(&track("B", 2), b"b", None, &mut |_| {})
            .unwrap();
        assert_eq!(dev.objects.len(), before + 1, "only the track is new");
    }

    #[test]
    fn untagged_tracks_go_under_unknown_and_discs_number_from_100() {
        let mut t = track("x/y", 3);
        t.album_artist.clear();
        t.artist.clear();
        t.album.clear();
        t.disc = 2;
        t.discs = 2;
        assert_eq!(t.file_name(), "203 x_y.mp3");
        let mut dev = Fake::default();
        Writer::new(&mut dev, 1)
            .push(&t, b"a", None, &mut |_| {})
            .unwrap();
        assert!(
            dev.by_path("Music/Unknown Artist/Unknown Album/203 x_y.mp3")
                .is_some(),
            "{:?}",
            dev.paths()
        );
    }

    #[test]
    fn a_failed_send_leaves_no_track() {
        let mut dev = Fake {
            fail_send_len: Some(3),
            ..Fake::default()
        };
        let err = Writer::new(&mut dev, 1).push(&track("A", 1), b"bad", None, &mut |_| {});
        assert!(err.is_err());
        assert!(!dev.paths().iter().any(|p| p.ends_with(".mp3")));
    }

    #[test]
    fn deleting_tidies_albums_and_folders_but_keeps_music() {
        let mut dev = Fake::default();
        let (a, b, other) = {
            let mut w = Writer::new(&mut dev, 1);
            let a = w.push(&track("A", 1), b"a", None, &mut |_| {}).unwrap();
            let b = w.push(&track("B", 2), b"b", None, &mut |_| {}).unwrap();
            let mut o = track("C", 1);
            o.album = "Debut".into();
            let other = w.push(&o, b"c", None, &mut |_| {}).unwrap();
            (a, b, other)
        };
        let gone = Writer::new(&mut dev, 1).delete_tracks(&[a.handle]);
        assert_eq!(gone, [a.handle]);
        assert_eq!(
            dev.objects[&a.album].refs,
            [b.handle],
            "taken out of the album"
        );

        let gone = Writer::new(&mut dev, 1).delete_tracks(&[b.handle, 999]);
        assert_eq!(
            gone,
            [b.handle, 999],
            "a track already gone counts as deleted"
        );
        assert!(
            !dev.objects.contains_key(&a.album),
            "the empty album is deleted"
        );
        assert!(dev.by_path("Music/Björk/Post").is_none());
        assert!(dev.by_path("Music/Björk").is_some(), "Debut is still there");

        Writer::new(&mut dev, 1).delete_tracks(&[other.handle]);
        assert!(dev.by_path("Music/Björk").is_none());
        assert!(dev.by_path("Music").is_some(), "Music is never deleted");
    }
}

#[cfg(test)]
mod year_tests {
    #[test]
    fn a_year_one_date_is_not_sent() {
        assert!(!super::plausible_year(0));
        assert!(!super::plausible_year(1));
        assert!(super::plausible_year(1959));
        assert!(super::plausible_year(2026));
    }
}

#[cfg(test)]
mod podcast_tests {
    use super::fake::Fake;
    use super::*;

    #[test]
    fn an_episode_goes_under_its_podcast() {
        let mut z = Fake::default();
        let show = Show {
            title: "Salt: Tide".into(),
            author: "Ann".into(),
            url: "https://salt.example/rss".into(),
        };
        let e = Episode {
            title: "One?".into(),
            url: "https://salt.example/1.mp3".into(),
            description: "x".repeat(3000),
            published: "20260102T030405.0".into(),
            duration_ms: 5000,
            format: format::MP3,
            extension: "mp3".into(),
            ..Episode::default()
        };
        let mut w = Writer::new(&mut z, 1);
        let one = w
            .push_episode(&show, &e, b"abc", Some(b"jpg"), &mut |_| {})
            .unwrap();
        // another session, and a second episode of the same name
        let two = Writer::new(&mut z, 1)
            .push_episode(&show, &e, b"abc", None, &mut |_| {})
            .unwrap();
        assert_eq!(z.path_of(one), "Podcasts/Salt_ Tide/One_.mp3");
        assert_eq!(z.path_of(two), "Podcasts/Salt_ Tide/One_ (2).mp3");
        let series = z.by_path("Series/Salt_ Tide.ser").unwrap();
        assert_eq!(z.objects[&one].u32(zprop::SHOW_REF), series);
        assert_eq!(z.objects[&two].u32(zprop::SHOW_REF), series);
        assert_eq!(
            z.objects
                .values()
                .filter(|o| o.format == format::SHOW)
                .count(),
            1
        );
    }

    #[test]
    fn long_text_ends_in_a_nul() {
        assert_eq!(
            PropValue::Long("ab".into()).encode(),
            [3, 0, 0, 0, 97, 0, 98, 0, 0, 0]
        );
        let list = encode_prop_list(&[(0xDA9C, PropValue::U8(1))]);
        assert_eq!(list, [1, 0, 0, 0, 0, 0, 0, 0, 0x9C, 0xDA, 2, 0, 1]);
    }
}
