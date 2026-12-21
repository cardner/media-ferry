//! What is on a Zune, as library files.
//!
//! A Zune has no paths, so its tracks are listed over MTP with their tags and
//! matched to the library:
//!
//! 1. a track this computer put there (or matched before) is found by its
//!    device handle in the catalog's `zune_objects` table;
//! 2. any other track whose tags match one library file is **adopted**: it is
//!    kept as that file, so a sync does not upload it a second time;
//! 3. the rest were put there by other software. They are counted and left
//!    alone: a sync never deletes them.
//!
//! The matched tracks are written to the catalog as the player's files, under
//! the library file's path, so Preview and the copy plan work as for any other
//! player.

use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;

use super::device::{self, AnyValue, Session, ZuneError};
use crate::catalog::{self, Catalog, FileRow, ZuneObject};

/// Audio formats a Zune keeps music in.
pub const MUSIC_FORMATS: [(u16, &str); 4] = [
    (0x3009, "MP3"),
    (0xB901, "WMA"),
    (0xB215, "M4A"),
    (0xB903, "AAC"),
];

mod prop {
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
    /// Every music track on the Zune, with its tags: one GetObjectPropList per
    /// format. `progress` hears each format as it starts.
    pub fn music_tracks(
        &mut self,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Vec<DeviceTrack>, ZuneError> {
        let mut out = Vec::new();
        for (format, name) in MUSIC_FORMATS {
            progress(&format!("reading {name} tracks"));
            let props = self.prop_list(0xFFFF_FFFF, format, 0)?;
            out.extend(
                props
                    .into_iter()
                    .map(|(handle, p)| track_from_props(handle, format, &p)),
            );
        }
        out.sort_by_key(|t| t.handle);
        Ok(out)
    }
}

fn track_from_props(handle: u32, format: u16, p: &HashMap<u16, AnyValue>) -> DeviceTrack {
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
        plays: n(super::stats::USE_COUNT).min(u32::MAX as u64) as u32,
        rating: n(super::stats::RATING).min(255) as u8,
        duration_ms: n(crate::zune::objects::zprop::DURATION).min(u32::MAX as u64) as u32,
        podcast: n(super::stats::PODCAST_REF) != 0,
    }
}

/// A tag folded for matching: Unicode NFKC, lowercase, letters and digits only.
fn fold(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// The library file a track on the Zune is, and how it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    pub object: ZuneObject,
    pub track: DeviceTrack,
}

#[derive(Debug, Default)]
pub struct Matching {
    /// Tracks known from the table, still on the device.
    pub known: Vec<Matched>,
    /// Tracks matched to a library file by their tags this time.
    pub adopted: Vec<Matched>,
    /// Tracks other software put on the Zune that match no library file.
    pub foreign: Vec<DeviceTrack>,
    /// Table rows whose track is gone from the device.
    pub gone: usize,
}

impl Matching {
    /// The `zune_objects` rows to keep.
    pub fn objects(&self) -> Vec<ZuneObject> {
        self.known
            .iter()
            .chain(&self.adopted)
            .map(|m| m.object.clone())
            .collect()
    }

    /// The player's files for the catalog, under library paths.
    pub fn rows(&self) -> Vec<FileRow> {
        self.known
            .iter()
            .chain(&self.adopted)
            .map(|m| FileRow {
                rel: m.object.rel.clone(),
                size: m.object.size,
                content_key: m.object.content_key.clone(),
                artist: m.track.artist.clone(),
                title: m.track.title.clone(),
                album: m.track.album.clone(),
                track_no: m.track.track_no as i32,
                album_artist: m.track.album_artist.clone(),
                ..FileRow::default()
            })
            .collect()
    }
}

/// Matches the Zune's tracks to the table and the library (see the module doc).
pub fn match_tracks(
    tracks: &[DeviceTrack],
    table: &HashMap<u32, ZuneObject>,
    library: &[FileRow],
) -> Matching {
    let mut m = Matching::default();
    let mut taken: HashSet<String> = HashSet::new();
    let on_device: HashSet<u32> = tracks.iter().map(|t| t.handle).collect();
    m.gone = table.keys().filter(|h| !on_device.contains(h)).count();

    let mut unknown = Vec::new();
    for t in tracks {
        match table.get(&t.handle) {
            Some(o) if taken.insert(catalog_rel_key(&o.rel)) => m.known.push(Matched {
                object: o.clone(),
                track: t.clone(),
            }),
            _ => unknown.push(t),
        }
    }

    // (album, title) -> library files, for adoption.
    let mut by_album_title: HashMap<(String, String), Vec<&FileRow>> = HashMap::new();
    for row in library {
        if row.title.trim().is_empty() {
            continue;
        }
        by_album_title
            .entry((fold(&row.album), fold(&row.title)))
            .or_default()
            .push(row);
    }

    for t in unknown {
        let candidates = by_album_title
            .get(&(fold(&t.album), fold(&t.title)))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let artists = [fold(&t.artist), fold(&t.album_artist)];
        let same_artist = |row: &FileRow| {
            let lib = [fold(&row.artist), fold(&row.album_artist)];
            artists.iter().any(|a| !a.is_empty() && lib.contains(a))
        };
        let same_track = |row: &FileRow| {
            t.track_no == 0 || row.track_no <= 0 || row.track_no as u16 == t.track_no
        };
        let found = candidates.iter().copied().find(|row| {
            same_artist(row) && same_track(row) && !taken.contains(&catalog_rel_key(&row.rel))
        });
        match found {
            Some(row) if !t.title.is_empty() => {
                taken.insert(catalog_rel_key(&row.rel));
                m.adopted.push(Matched {
                    object: ZuneObject {
                        handle: t.handle,
                        rel: row.rel.clone(),
                        content_key: row.content_key.clone(),
                        size: row.size,
                        adopted: true,
                        title: t.title.clone(),
                        track_no: t.track_no,
                    },
                    track: t.clone(),
                });
            }
            _ => m.foreign.push(t.clone()),
        }
    }
    m
}

fn catalog_rel_key(rel: &str) -> String {
    crate::storage::fold_rel(rel)
}

/// What an index of the Zune found, for the log.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IndexStats {
    pub tracks: usize,
    /// Tracks this computer put on the Zune.
    pub known: usize,
    /// Tracks that were on the Zune already and are library files (matched
    /// now or before).
    pub adopted: usize,
    pub foreign: usize,
    pub gone: usize,
}

impl IndexStats {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Zune: {} tracks — {} synced from here, {} matched to the library",
            self.tracks, self.known, self.adopted
        );
        if self.foreign > 0 {
            s.push_str(&format!(
                ", {} from other software (left alone)",
                self.foreign
            ));
        }
        if self.gone > 0 {
            s.push_str(&format!(
                "; {} removed on the Zune since last time",
                self.gone
            ));
        }
        s
    }
}

/// Lists the Zune behind `root`, matches its tracks, and writes the result to
/// the catalog as the player's files (kind `internal`). Reads the device only.
pub fn index(
    cat: &mut Catalog,
    root: &str,
    progress: &mut dyn FnMut(&str),
) -> Result<IndexStats, ZuneError> {
    let serial = device::serial_of(root)
        .ok_or(ZuneError::NotPlugged)?
        .to_string();
    progress("opening the Zune");
    let mut session = Session::open(&serial, None)?;
    let tracks = session.music_tracks(progress)?;
    drop(session);

    let table = cat.zune_objects(&serial);
    let library = cat.files_for(catalog::KIND_SOURCE, None);
    let m = match_tracks(&tracks, &table, &library);
    let db = |e: rusqlite::Error| ZuneError::Protocol(format!("catalog: {e}"));
    cat.set_zune_objects(&serial, &m.objects()).map_err(db)?;
    cat.replace_dest_rows(catalog::KIND_INTERNAL, root, &m.rows())
        .map_err(db)?;
    let matched_before = m.known.iter().filter(|k| k.object.adopted).count();
    Ok(IndexStats {
        tracks: tracks.len(),
        known: m.known.len() - matched_before,
        adopted: m.adopted.len() + matched_before,
        foreign: m.foreign.len(),
        gone: m.gone,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(rel: &str, artist: &str, album: &str, title: &str, track: i32) -> FileRow {
        FileRow {
            rel: rel.into(),
            size: 30_000_000,
            content_key: format!("flac-{rel}"),
            artist: artist.into(),
            album: album.into(),
            title: title.into(),
            track_no: track,
            ..FileRow::default()
        }
    }

    fn dev(handle: u32, artist: &str, album: &str, title: &str, track: u16) -> DeviceTrack {
        DeviceTrack {
            handle,
            format: 0x3009,
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            track_no: track,
            size: 8_000_000,
            ..DeviceTrack::default()
        }
    }

    fn library() -> Vec<FileRow> {
        vec![
            lib(
                "Björk/Post/01 Army of Me.flac",
                "Björk",
                "Post",
                "Army of Me",
                1,
            ),
            lib(
                "Björk/Post/02 Hyperballad.flac",
                "Björk",
                "Post",
                "Hyperballad",
                2,
            ),
            lib("Various/Hits/01 Intro.flac", "A", "Hits", "Intro", 1),
            lib("Various/Hits/09 Intro.flac", "B", "Hits", "Intro", 9),
        ]
    }

    #[test]
    fn tracks_with_matching_tags_are_adopted_others_left_alone() {
        let tracks = vec![
            dev(10, "BJORK", "post", "Army Of Me", 1),
            dev(11, "Björk", "Post", "Hyperballad", 2),
            dev(12, "Someone", "Elsewhere", "Not In Library", 1),
        ];
        let m = match_tracks(&tracks, &HashMap::new(), &library());
        let adopted: Vec<_> = m.adopted.iter().map(|x| x.object.rel.as_str()).collect();
        assert_eq!(adopted, ["Björk/Post/02 Hyperballad.flac"]);
        // "BJORK" is not "Björk": a different artist name is not adopted.
        assert_eq!(
            m.foreign.iter().map(|t| t.handle).collect::<Vec<_>>(),
            [10, 12]
        );
        let o = &m.adopted[0].object;
        assert!(o.adopted);
        assert_eq!(
            (o.handle, o.size, o.content_key.as_str()),
            (11, 30_000_000, "flac-Björk/Post/02 Hyperballad.flac")
        );
    }

    #[test]
    fn folding_ignores_case_spacing_and_punctuation() {
        let tracks = vec![dev(1, "björk ", "POST", "army of me!", 1)];
        let m = match_tracks(&tracks, &HashMap::new(), &library());
        assert_eq!(m.adopted.len(), 1);
    }

    #[test]
    fn track_number_and_artist_pick_between_same_titles() {
        let tracks = vec![
            dev(1, "B", "Hits", "Intro", 9),
            dev(2, "A", "Hits", "Intro", 0),
        ];
        let m = match_tracks(&tracks, &HashMap::new(), &library());
        let rels: Vec<_> = m.adopted.iter().map(|x| x.object.rel.as_str()).collect();
        assert_eq!(
            rels,
            ["Various/Hits/09 Intro.flac", "Various/Hits/01 Intro.flac"]
        );
    }

    #[test]
    fn one_library_file_is_adopted_once() {
        let tracks = vec![
            dev(1, "Björk", "Post", "Hyperballad", 2),
            dev(2, "Björk", "Post", "Hyperballad", 2),
        ];
        let m = match_tracks(&tracks, &HashMap::new(), &library());
        assert_eq!(m.adopted.len(), 1);
        assert_eq!(m.foreign.len(), 1);
    }

    #[test]
    fn known_handles_win_and_missing_ones_are_counted() {
        let known = ZuneObject {
            handle: 5,
            rel: "Björk/Post/01 Army of Me.flac".into(),
            content_key: "old-key".into(),
            size: 123,
            ..ZuneObject::default()
        };
        let gone = ZuneObject {
            handle: 99,
            rel: "x/y.flac".into(),
            ..ZuneObject::default()
        };
        let table = HashMap::from([(5, known.clone()), (99, gone)]);
        // Handle 5 is known even though its tags no longer match anything.
        let tracks = vec![dev(5, "Renamed", "Changed", "Other", 0)];
        let m = match_tracks(&tracks, &table, &library());
        assert_eq!(m.known.len(), 1);
        assert_eq!(m.known[0].object, known);
        assert_eq!(m.gone, 1);
        let rows = m.rows();
        assert_eq!(rows[0].rel, "Björk/Post/01 Army of Me.flac");
        assert_eq!(
            (rows[0].size, rows[0].content_key.as_str()),
            (123, "old-key")
        );
    }

    #[test]
    fn untitled_tracks_are_never_adopted() {
        let mut library = library();
        library.push(lib("x/untitled.flac", "Björk", "Post", "", 3));
        let m = match_tracks(&[dev(1, "Björk", "Post", "", 3)], &HashMap::new(), &library);
        assert!(m.adopted.is_empty());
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

    #[test]
    fn summary_wording() {
        let s = IndexStats {
            tracks: 10,
            known: 2,
            adopted: 5,
            foreign: 3,
            gone: 1,
        };
        assert_eq!(
            s.summary(),
            "Zune: 10 tracks — 2 synced from here, 5 matched to the library, 3 from other software (left alone); 1 removed on the Zune since last time"
        );
    }
}
