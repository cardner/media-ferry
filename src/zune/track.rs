//! A track as a Zune lists it over MTP: its tags, plays and rating.

use std::collections::HashMap;

use super::device::{AnyValue, Session, ZuneError};
use super::listing::{Props, EVERY_OBJECT};

/// Audio formats a Zune keeps music in.
pub const MUSIC_FORMATS: [(u16, &str); 4] = [
    (0x3009, "MP3"),
    (0xB901, "WMA"),
    (0xB215, "M4A"),
    (0xB903, "AAC"),
];

/// Use Count: plays, all told.
pub const USE_COUNT: u16 = 0xDC91;

/// Rating: see [`HEART`] and [`BROKEN_HEART`].
pub const RATING: u16 = 0xDC8A;

/// Set on podcast episodes (it refers to the series).
pub const PODCAST_REF: u16 = 0xDA9E;

pub(super) mod prop {
    pub const OBJECT_SIZE: u16 = 0xDC04;
    pub const OBJECT_FILE_NAME: u16 = 0xDC07;
    pub const NAME: u16 = 0xDC44;
    pub const ARTIST: u16 = 0xDC46;
    pub const TRACK: u16 = 0xDC8B;
    pub const ALBUM_NAME: u16 = 0xDC9A;
    pub const ALBUM_ARTIST: u16 = 0xDC9B;
}

/// One track on the Zune.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceTrack {
    pub handle: u32,
    pub format: u16,
    pub file_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: u16,
    pub size: u64,
    /// Times played on the Zune, all told (Use Count).
    pub plays: u32,
    /// 0 none, 8 heart, 3 broken heart (see `zune::stats`).
    pub rating: u8,
    pub duration_ms: u32,
    /// A podcast episode (it refers to a podcast series).
    pub podcast: bool,
}

impl Session {
    /// Every music track on the Zune, with its tags. `progress` hears each
    /// format as it starts, and how far the sizes are.
    pub fn music_tracks(
        &mut self,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Vec<DeviceTrack>, ZuneError> {
        let _span = crate::trace::span("zune.music_tracks");
        read_all(self, progress)
    }
}

/// [`Session::music_tracks`]: a GetObjectPropList per format and property
/// ([`TRACK_PROPS`]), as all properties at once can outlast the read timeout.
/// The sizes are asked track by track. A Zune looks each one up on its drive:
/// a first generation one with 3,354 tracks takes 29 s for all of them, and
/// the read gives up after 10.
pub(super) fn read_all<P: Props>(
    dev: &mut P,
    progress: &mut dyn FnMut(&str),
) -> Result<Vec<DeviceTrack>, ZuneError> {
    let mut out = Vec::new();
    for (format, name) in MUSIC_FORMATS {
        progress(&format!("reading {name} tracks"));
        let mut props: HashMap<u32, HashMap<u16, AnyValue>> = HashMap::new();
        for (i, &code) in TRACK_PROPS.iter().enumerate() {
            let got = dev.props(EVERY_OBJECT, format, code as u32)?;
            if i == 0 && got.is_empty() {
                break; // no tracks of this format
            }
            for (h, p) in got {
                props.entry(h).or_default().extend(p);
            }
        }
        let total = props.len();
        for (done, (&handle, p)) in props.iter_mut().enumerate() {
            if done > 0 && done % 100 == 0 {
                progress(&format!("reading {name} tracks, size {done} of {total}"));
            }
            let mut got = dev.props(handle, 0, prop::OBJECT_SIZE as u32)?;
            p.extend(got.remove(&handle).unwrap_or_default());
        }
        out.extend(
            props
                .into_iter()
                .map(|(handle, p)| track_from_props(handle, format, &p)),
        );
    }
    out.sort_by_key(|t| t.handle);
    Ok(out)
}

/// The track properties a sync reads (`track_from_props`), but for the size
/// ([`read_all`]); the file name first,
/// which every track has, so a format with none is known after one request.
const TRACK_PROPS: &[u16] = &[
    prop::OBJECT_FILE_NAME,
    prop::NAME,
    prop::ARTIST,
    prop::ALBUM_NAME,
    prop::ALBUM_ARTIST,
    prop::TRACK,
    USE_COUNT,
    RATING,
    super::objects::zprop::DURATION,
    PODCAST_REF,
];

pub(super) fn track_from_props(
    handle: u32,
    format: u16,
    p: &HashMap<u16, AnyValue>,
) -> DeviceTrack {
    let s = |code: u16| match p.get(&code) {
        Some(AnyValue::Str(v)) => v.trim().to_string(),
        _ => String::new(),
    };
    let n = |code: u16| match p.get(&code) {
        Some(AnyValue::Int(v)) => (*v).max(0) as u64,
        _ => 0,
    };
    DeviceTrack {
        handle,
        format,
        file_name: s(prop::OBJECT_FILE_NAME),
        title: s(prop::NAME),
        artist: s(prop::ARTIST),
        album: s(prop::ALBUM_NAME),
        album_artist: s(prop::ALBUM_ARTIST),
        track_no: n(prop::TRACK).min(u16::MAX as u64) as u16,
        size: n(prop::OBJECT_SIZE),
        plays: n(USE_COUNT).min(u32::MAX as u64) as u32,
        rating: n(RATING).min(255) as u8,
        duration_ms: n(super::objects::zprop::DURATION).min(u32::MAX as u64) as u32,
        podcast: n(PODCAST_REF) != 0,
    }
}

/// Ten tracks as a classic Zune sent them (GetObjectPropList), names and IDs
/// replaced: recorded by `record_tracks_for_replay` in tests/zune_hardware.rs.
#[cfg(test)]
pub(crate) const CLASSIC_FIXTURE: &[u8] =
    include_bytes!("../../tests/fixtures/zune/classic-tracks.mtp");

/// The tracks of [`CLASSIC_FIXTURE`], read as a sync reads them.
#[cfg(test)]
pub(crate) fn classic_tracks() -> Vec<DeviceTrack> {
    let objects = super::device::parse_prop_list(CLASSIC_FIXTURE).expect("the fixture parses");
    let mut out: Vec<DeviceTrack> = objects
        .iter()
        .map(|(&h, p)| {
            let format = match p.get(&super::objects::zprop::OBJECT_FORMAT) {
                Some(AnyValue::Int(f)) => *f as u16,
                _ => 0,
            };
            track_from_props(h, format, p)
        })
        .collect();
    out.sort_by_key(|t| t.handle);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replayed(handle: u32) -> DeviceTrack {
        classic_tracks()
            .into_iter()
            .find(|t| t.handle == handle)
            .unwrap()
    }

    #[test]
    fn replayed_classic_tracks_read_as_recorded() {
        let items = crate::zune::device::split_prop_list(CLASSIC_FIXTURE).unwrap();
        assert_eq!(items.len(), 450);
        assert_eq!(crate::zune::device::join_prop_list(&items), CLASSIC_FIXTURE);
        let tracks = classic_tracks();
        assert_eq!(tracks.len(), 10);

        // a track on a various-artists album
        let t = replayed(0x0100_010d);
        assert_eq!(
            (
                t.format,
                t.title.as_str(),
                t.artist.as_str(),
                t.album_artist.as_str()
            ),
            (0x3009, "Títle 1 — ünïcode", "Artist 5", "Artist 3")
        );
        assert_eq!((t.album.as_str(), t.track_no), ("Album 4", 9));
        assert_eq!(
            (t.plays, t.rating, t.duration_ms, t.size),
            (1, 0, 146_329, 5_853_184)
        );
        assert_eq!(t.file_name, "File 2.mp3");
        assert!(!t.podcast);
        // a hearted WMA, an AAC, a podcast episode
        let wma = replayed(0x0100_0240);
        assert_eq!((wma.format, wma.rating), (0xB901, 8));
        assert_eq!(replayed(0x0100_05f1).format, 0xB215);
        let pod = replayed(0x1000_0014);
        assert!(pod.podcast);
        assert_eq!((pod.album.as_str(), pod.track_no, pod.plays), ("", 0, 1));
        assert_eq!(replayed(0x0100_0157).track_no, 0);
    }

    #[test]
    fn props_become_a_track() {
        let p = HashMap::from([
            (prop::NAME, AnyValue::Str(" Army of Me ".into())),
            (prop::ARTIST, AnyValue::Str("Björk".into())),
            (prop::TRACK, AnyValue::Int(1)),
            (prop::OBJECT_SIZE, AnyValue::Int(8_000_000)),
        ]);
        let t = track_from_props(7, 0x3009, &p);
        assert_eq!(
            (t.handle, t.title.as_str(), t.track_no, t.size),
            (7, "Army of Me", 1, 8_000_000)
        );
        assert_eq!(t.album, "");
    }
}
