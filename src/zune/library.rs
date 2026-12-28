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

use super::device::{self, Session, ZuneError};
pub use super::track::{DeviceTrack, MUSIC_FORMATS};
use crate::catalog::{self, Catalog, FileRow, ZuneObject};
use crate::library::Library;

/// A tag folded for matching: Unicode NFKC, lowercase, letters and digits only.
fn letters_and_digits(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Content key given to a matched track that is its library file copied over
/// without converting (an ALAC or FLAC file sent as is, by other software or an
/// older sync): the Zune can't play it and skips it. Not the library's key, so
/// the plan sees a changed file and sends it again, converted.
pub const UNCONVERTED: &str = "unconverted";

/// Whether the Zune's `t` is a library file that needs converting
/// (`lossless`) copied over as it was: about its size, where a converted
/// AAC 256k copy is a quarter or so. A WMA is never one: it was converted, to
/// WMA Lossless when it is that big.
pub fn unconverted_copy(library_size: u64, lossless: bool, t: &DeviceTrack) -> bool {
    lossless
        && t.format != crate::zune::objects::format::WMA
        && library_size > 0
        && t.size.saturating_mul(4) >= library_size.saturating_mul(3)
}

/// Whether a library file is converted before it goes on a Zune, as far as
/// the catalog knows (an `.m4a` whose codec isn't known yet counts as AAC).
fn needs_converting(cat: &Catalog, rel: &str, content_key: &str) -> bool {
    match crate::ipod::tags::ext_of(rel).as_str() {
        ".mp3" | ".wma" => false,
        ".m4a" | ".mp4" => cat.codec(content_key).as_deref() == Some("alac"),
        _ => true,
    }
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
                object: ZuneObject {
                    format: t.format,
                    ..o.clone()
                },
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
            .entry((
                letters_and_digits(&row.album),
                letters_and_digits(&row.title),
            ))
            .or_default()
            .push(row);
    }

    for t in unknown {
        let candidates = by_album_title
            .get(&(letters_and_digits(&t.album), letters_and_digits(&t.title)))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let artists = [
            letters_and_digits(&t.artist),
            letters_and_digits(&t.album_artist),
        ];
        let same_artist = |row: &FileRow| {
            let lib = [
                letters_and_digits(&row.artist),
                letters_and_digits(&row.album_artist),
            ];
            artists.iter().any(|a| !a.is_empty() && lib.contains(a))
        };
        let same_track = |row: &FileRow| {
            t.track_no == 0 || row.track_no <= 0 || row.track_no as u16 == t.track_no
        };
        let found = candidates.iter().copied().find(|row| {
            same_artist(row) && same_track(row) && !taken.contains(&catalog_rel_key(&row.rel))
        });
        match found {
            // an episode is never a song, whatever its name
            Some(row) if !t.title.is_empty() && !t.podcast => {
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
                        format: t.format,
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
    /// Matched tracks copied over unconverted, which the Zune can't play: the
    /// next sync replaces them.
    pub unconverted: usize,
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
        if self.unconverted > 0 {
            s.push_str(&format!(
                "; {} matched but not converted, so the Zune can't play them: they are sent again, converted",
                self.unconverted
            ));
        }
        s
    }
}

/// Gives matched tracks that are unconverted copies the [`UNCONVERTED`] key,
/// so the plan replaces them. Tracks this computer sent are never marked.
/// Returns how many are marked.
fn mark_unconverted(cat: &Catalog, m: &mut Matching) -> usize {
    let mut n = 0;
    for found in m
        .adopted
        .iter_mut()
        .chain(m.known.iter_mut().filter(|k| k.object.adopted))
    {
        let o = &mut found.object;
        if o.content_key != UNCONVERTED
            && unconverted_copy(
                o.size,
                needs_converting(cat, &o.rel, &o.content_key),
                &found.track,
            )
        {
            o.content_key = UNCONVERTED.into();
        }
        if o.content_key == UNCONVERTED {
            n += 1;
        }
    }
    n
}

/// Lists the Zune behind `root`, matches its tracks, and writes the result to
/// the catalog as the player's files (kind `internal`). Reads the device only.
pub fn index(
    cat: &mut Catalog,
    library: &Library,
    root: &str,
    progress: &mut dyn FnMut(&str),
) -> Result<IndexStats, ZuneError> {
    let serial = device::serial_of(root)
        .ok_or(ZuneError::NotPlugged)?
        .to_string();
    progress("opening the Zune");
    let mut session = Session::open(&serial, None)?;
    let tracks = session.tracks(progress)?;
    drop(session);

    let table = cat.zune_objects(&serial);
    let library = library.rows(cat);
    let mut m = match_tracks(&tracks, &table, &library);
    let unconverted = mark_unconverted(cat, &mut m);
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
        unconverted,
    })
}

#[cfg(test)]
mod tests {
    use super::super::track::classic_tracks;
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
            format: 0x3009,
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
    fn replayed_tracks_match_their_library_files() {
        let tracks = classic_tracks();
        // the library has every track but the podcast, under its album artist
        let library: Vec<FileRow> = tracks
            .iter()
            .filter(|t| !t.podcast)
            .map(|t| {
                let rel = format!(
                    "{}/{}/{:02} {}.flac",
                    t.album_artist, t.album, t.track_no, t.title
                );
                lib(&rel, &t.artist, &t.album, &t.title, t.track_no as i32)
            })
            .collect();
        let m = match_tracks(&tracks, &HashMap::new(), &library);
        assert_eq!(m.adopted.len(), 9, "{:?}", m.foreign);
        assert_eq!(m.foreign.len(), 1);
        assert!(m.foreign[0].podcast);
        let various = m
            .adopted
            .iter()
            .filter(|a| a.object.rel.starts_with("Artist 3/Album 4/"))
            .count();
        assert_eq!(
            various, 5,
            "the various-artists album, under its album artist"
        );
    }

    #[test]
    fn a_lossless_file_copied_over_as_is_is_not_kept() {
        let t = |size| DeviceTrack {
            size,
            ..dev(
                1,
                "Alkaline Trio",
                "From Here to Infirmary",
                "Mr. Chainsaw",
                2,
            )
        };
        // the library's ALAC file is 26.4 MB; the Zune's copy is it, tags off
        assert!(unconverted_copy(26_360_538, true, &t(26_300_045)));
        // converted to AAC 256k: about a quarter
        assert!(!unconverted_copy(26_360_538, true, &t(7_400_000)));
        // a WMA Lossless copy is as big, and plays
        let wma = DeviceTrack {
            format: 0xB901,
            ..t(27_000_000)
        };
        assert!(!unconverted_copy(26_360_538, true, &wma));
        // an AAC or MP3 library file is sent as it is
        assert!(!unconverted_copy(8_000_000, false, &t(8_000_000)));
    }

    #[test]
    fn matched_alac_copies_are_marked_and_aac_ones_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut alac = lib(
            "Alkaline Trio/Infirmary/02 Mr. Chainsaw.m4a",
            "Alkaline Trio",
            "Infirmary",
            "Mr. Chainsaw",
            2,
        );
        alac.size = 26_360_538;
        alac.content_key = "mp4-alac".into();
        cat.set_codec("mp4-alac", "alac");
        let mut aac = lib(
            "Doughboys/Crush/01 Shine.m4a",
            "Doughboys",
            "Crush",
            "Shine",
            1,
        );
        aac.size = 5_000_000;
        aac.content_key = "mp4-aac".into();
        cat.set_codec("mp4-aac", "aac");
        let mut on_zune = vec![
            dev(1, "Alkaline Trio", "Infirmary", "Mr. Chainsaw", 2),
            dev(2, "Doughboys", "Crush", "Shine", 1),
        ];
        on_zune[0].size = 26_300_045;
        on_zune[1].size = 4_990_000;
        let mut m = match_tracks(&on_zune, &HashMap::new(), &[alac, aac]);
        assert_eq!(m.adopted.len(), 2);
        assert_eq!(mark_unconverted(&cat, &mut m), 1);
        let key = |h: u32| {
            m.adopted
                .iter()
                .find(|a| a.object.handle == h)
                .unwrap()
                .object
                .content_key
                .clone()
        };
        assert_eq!(key(1), UNCONVERTED);
        assert_eq!(key(2), "mp4-aac");
        // a later listing finds the row in the table: still marked
        let table: HashMap<u32, ZuneObject> =
            m.objects().into_iter().map(|o| (o.handle, o)).collect();
        let mut again = match_tracks(&on_zune, &table, &[]);
        assert_eq!(mark_unconverted(&cat, &mut again), 1);
    }

    #[test]
    fn summary_wording() {
        let s = IndexStats {
            tracks: 10,
            known: 2,
            adopted: 5,
            foreign: 3,
            gone: 1,
            unconverted: 0,
        };
        assert_eq!(
            s.summary(),
            "Zune: 10 tracks — 2 synced from here, 5 matched to the library, 3 from other software (left alone); 1 removed on the Zune since last time"
        );
        let s = IndexStats {
            unconverted: 12,
            ..s
        };
        assert!(s.summary().ends_with("; 12 matched but not converted, so the Zune can't play them: they are sent again, converted"));
    }
}
