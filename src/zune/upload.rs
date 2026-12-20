//! A sync to a Zune: what the copy plan asks for, done over MTP.
//!
//! The plan is the same as for any player (`sync::build_copy_jobs` and the
//! stale files of the scan); this carries it out:
//!
//! 1. **moves** (a library file renamed since it was put on the Zune) only
//!    change the catalog: the track on the device is the same;
//! 2. **removals** delete tracks this computer put there, and tracks matched
//!    to the library when music is chosen for the player;
//! 3. **uploads** send MP3, WMA and AAC files as they are. Other formats need
//!    converting first, which this build does not do yet: they are skipped and
//!    counted.
//!
//! Then the Zune is listed again, so the catalog shows what is really on it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::device::{self, Session, ZuneError};
use super::objects::{format, Track, Writer};
use super::{keys, library};
use crate::catalog::{self, Catalog, FileRow, ZuneObject};
use crate::ipod::tags;
use crate::storage;
use crate::sync::SyncResult;

/// One library file to put on the Zune.
#[derive(Debug, Clone, Default)]
pub struct Upload {
    /// Full library path.
    pub src: String,
    /// Library-relative path (the catalog's name for it).
    pub rel: String,
    pub content_key: String,
    pub size: u64,
    /// What the progress panel shows.
    pub label: String,
}

/// What a sync asks of the Zune.
#[derive(Debug, Clone, Default)]
pub struct Work {
    pub uploads: Vec<Upload>,
    /// (old library rel, the file it is now).
    pub moves: Vec<(String, Upload)>,
    /// Library rels to take off the Zune.
    pub removals: Vec<String>,
}

/// What a library file becomes on the Zune.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ready {
    Track(Track),
    /// The Zune does not play it as it is (FLAC, ALAC, …): why.
    NeedsConverting(String),
}

/// The Zune format for a file, from its extension (and codec for `.m4a`).
pub fn zune_format(ext: &str, codec: &str) -> Option<(u16, &'static str)> {
    match ext {
        ".mp3" => Some((format::MP3, "mp3")),
        ".wma" => Some((format::WMA, "wma")),
        ".m4a" | ".mp4" if codec == "aac" => Some((format::M4A, "m4a")),
        _ => None,
    }
}

/// Reads a library file's tags into a [`Track`]. Blank tags are filled from
/// `row` (the catalog's tags, which cover WMA: lofty can't read it), then from
/// the library path `rel` (`Artist/Album/NN Title.ext`).
pub fn prepare(path: &Path, rel: &str, row: Option<&FileRow>) -> Ready {
    let ext = tags::ext_of(&path.to_string_lossy());
    let info = tags::read(path).ok();
    let codec = info.as_ref().map(|i| i.codec.as_str()).unwrap_or("");
    let Some((fmt, extension)) = zune_format(&ext, codec) else {
        let what = match (ext.as_str(), codec) {
            (".m4a" | ".mp4", "alac") => "ALAC".to_string(),
            (e, _) => e.trim_start_matches('.').to_ascii_uppercase(),
        };
        return Ready::NeedsConverting(what);
    };
    let mut t = Track { format: fmt, extension: extension.into(), ..Track::default() };
    if let Some(i) = info {
        t.title = i.title;
        t.artist = i.artist;
        t.album = i.album;
        t.album_artist = i.album_artist;
        t.genre = i.genres.into_iter().next().unwrap_or_default();
        t.track_no = i.track.min(u16::MAX as u32) as u16;
        t.disc = i.disc.min(99) as u16;
        t.discs = i.discs.min(99) as u16;
        t.year = i.year;
        t.duration_ms = i.length_ms;
    }
    let fill = |field: &mut String, with: &str| {
        if field.trim().is_empty() {
            *field = with.trim().to_string();
        }
    };
    if let Some(r) = row {
        fill(&mut t.title, &r.title);
        fill(&mut t.artist, &r.artist);
        fill(&mut t.album, &r.album);
        fill(&mut t.album_artist, &r.album_artist);
        fill(&mut t.genre, &r.genre);
        if t.track_no == 0 {
            t.track_no = r.track_no.clamp(0, u16::MAX as i32) as u16;
        }
        if t.year == 0 {
            t.year = r.year.max(0) as u32;
        }
    }
    let parts: Vec<&str> = rel.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if parts.len() >= 3 {
        fill(&mut t.album_artist, parts[parts.len() - 3]);
        fill(&mut t.album, parts[parts.len() - 2]);
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    fill(&mut t.title, &stem);
    Ready::Track(t)
}

/// The album cover for a track, as the Zune takes it: a baseline JPEG within
/// 240×240. From the file's own picture, else a cover image in its folder.
pub fn cover_jpeg(path: &Path) -> Option<Vec<u8>> {
    let bytes = crate::ipod::artwork::embedded_image(path)
        .map(|e| e.data)
        .or_else(|| {
            let dir = path.parent()?;
            std::fs::read(crate::ipod::artwork::folder_image(dir)?).ok()
        })?;
    let img = image::load_from_memory(&bytes).ok()?;
    let img = if img.width() > 240 || img.height() > 240 { img.thumbnail(240, 240) } else { img };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(&img.to_rgb8())
        .ok()?;
    Some(out)
}

/// Failures in a row after which the sync stops (the Zune was unplugged, or
/// refuses everything).
const GIVE_UP_AFTER: usize = 3;
/// How often the catalog's table is saved during uploads.
const SAVE_EVERY: usize = 20;

/// Carries out `work` on the Zune behind `root`. Writes need the MTPZ
/// handshake, so the key file in `key_setting` must be good.
pub fn run(
    root: &str,
    key_setting: &str,
    cat: &mut Catalog,
    work: &Work,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> SyncResult {
    let mut result = SyncResult::default();
    let Some(serial) = device::serial_of(root).map(str::to_string) else {
        result.log("Zune: no Zune for this player");
        return result;
    };
    let keys = match keys::load(key_setting) {
        Ok(k) => k,
        Err(e) => {
            result.log(format!("Zune: nothing changed — {e}"));
            return result;
        }
    };
    progress("Zune: opening", 0, 0);
    let mut session = match Session::open(&serial, Some(&keys)) {
        Ok(s) => s,
        Err(e) => {
            result.log(format!("Zune: nothing changed — {e}"));
            return result;
        }
    };
    if session.asks_for_mtpz() && !session.trusted {
        result.log("Zune: nothing changed — the handshake did not run");
        return result;
    }
    let Some(&storage_id) = session.storages.first() else {
        result.log("Zune: nothing changed — it reports no storage");
        return result;
    };
    let mut table = cat.zune_objects(&serial);
    apply(&serial, &mut Writer::new(&mut session, storage_id), &mut table, work, cat, &mut result, progress);
    if let Err(e) = cat.set_zune_objects(&serial, &table.values().cloned().collect::<Vec<_>>()) {
        result.log(format!("Zune: catalog not saved: {e}"));
    }
    drop(session);
    device::invalidate_disk_usage(root);

    progress("Zune: listing what is on it now", 0, 0);
    match library::index(cat, root, &mut |step| progress(&format!("Zune: {step}"), 0, 0)) {
        Ok(stats) => result.log(stats.summary()),
        Err(e) => result.log(format!("Zune: not listed again: {e}")),
    }
    result
}

/// The sync itself, on any [`Link`](super::objects::Link). `table` is the
/// catalog's `zune_objects` for this Zune and is kept up to date; it is saved
/// to `cat` now and then, so an interrupted sync loses little.
pub fn apply<L: super::objects::Link>(
    serial: &str,
    w: &mut Writer<'_, L>,
    table: &mut HashMap<u32, ZuneObject>,
    work: &Work,
    cat: &mut Catalog,
    result: &mut SyncResult,
    progress: &mut dyn FnMut(&str, u64, u64),
) {
    let handle_of = |table: &HashMap<u32, ZuneObject>, rel: &str| {
        let key = storage::fold_rel(rel);
        table.values().find(|o| storage::fold_rel(&o.rel) == key).map(|o| o.handle)
    };

    // 1. moves: the catalog follows the library's new name
    let mut moved = 0;
    let mut uploads: Vec<&Upload> = Vec::new();
    for (old, now) in &work.moves {
        match handle_of(table, old).and_then(|h| table.get_mut(&h)) {
            Some(o) => {
                o.rel = now.rel.clone();
                o.content_key = now.content_key.clone();
                o.size = now.size;
                moved += 1;
            }
            None => uploads.push(now),
        }
    }
    if moved > 0 {
        result.log(format!("Zune: {moved} renamed in the library, kept on the Zune"));
    }

    // 2. removals
    let doomed: Vec<(u32, &String)> = work
        .removals
        .iter()
        .filter_map(|rel| handle_of(table, rel).map(|h| (h, rel)))
        .collect();
    if !doomed.is_empty() {
        progress("Zune: removing", 0, doomed.len() as u64);
        let handles: Vec<u32> = doomed.iter().map(|(h, _)| *h).collect();
        let deleted = w.delete_tracks(&handles);
        for (h, rel) in &doomed {
            if deleted.contains(h) {
                table.remove(h);
                result.log(format!("- {rel}"));
            } else {
                result.failed += 1;
                result.log(format!("! {rel}: not removed"));
            }
        }
        progress("Zune: removing", doomed.len() as u64, doomed.len() as u64);
    }

    // 3. uploads
    uploads.extend(&work.uploads);
    let total: u64 = uploads.iter().map(|u| u.size).sum();
    let mut done = 0u64;
    let mut converting: HashMap<String, usize> = HashMap::new();
    let mut covers: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
    let mut library: Option<HashMap<String, FileRow>> = None;
    let (mut in_a_row, mut since_save) = (0usize, 0usize);
    for (index, up) in uploads.iter().enumerate() {
        progress(&up.label, done, total);
        let path = PathBuf::from(&up.src);
        let lib = library.get_or_insert_with(|| {
            cat.files_for(catalog::KIND_SOURCE, None)
                .into_iter()
                .map(|r| (storage::fold_rel(&r.rel), r))
                .collect()
        });
        let track = match prepare(&path, &up.rel, lib.get(&storage::fold_rel(&up.rel))) {
            Ready::Track(t) => t,
            Ready::NeedsConverting(what) => {
                *converting.entry(what).or_default() += 1;
                result.skipped += 1;
                done += up.size;
                continue;
            }
        };
        let outcome = std::fs::read(&path)
            .map_err(|e| ZuneError::Protocol(format!("reading the library file: {e}")))
            .and_then(|bytes| {
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                let cover = covers.entry(dir).or_insert_with(|| cover_jpeg(&path));
                let base = done;
                let size = up.size;
                w.push(&track, &bytes, cover.as_deref(), &mut |sent| {
                    progress(&up.label, base + (sent as u64).min(size), total)
                })
            });
        done += up.size;
        match outcome {
            Ok(p) => {
                in_a_row = 0;
                // a changed file: the old track goes once the new one is on
                if let Some(old) = handle_of(table, &up.rel) {
                    w.delete_tracks(&[old]);
                    table.remove(&old);
                }
                table.insert(
                    p.handle,
                    ZuneObject {
                        handle: p.handle,
                        rel: up.rel.clone(),
                        content_key: up.content_key.clone(),
                        size: up.size,
                        adopted: false,
                        title: track.title.clone(),
                        track_no: track.device_track_no(),
                    },
                );
                result.copied += 1;
                result.log(format!("+ {}", up.rel));
            }
            Err(e) => {
                in_a_row += 1;
                result.failed += 1;
                result.log(format!("! {}: {e}", up.rel));
                if in_a_row >= GIVE_UP_AFTER {
                    let left = uploads.len() - index - 1;
                    result.log(format!("Zune: stopped after {GIVE_UP_AFTER} failures in a row; {left} not sent"));
                    break;
                }
            }
        }
        since_save += 1;
        if since_save >= SAVE_EVERY {
            since_save = 0;
            let _ = cat.set_zune_objects(serial, &table.values().cloned().collect::<Vec<_>>());
        }
    }
    progress("Zune: sent", total, total.max(1));
    let mut what: Vec<_> = converting.into_iter().collect();
    what.sort();
    if !what.is_empty() {
        let n: usize = what.iter().map(|(_, n)| n).sum();
        let kinds: Vec<String> = what.iter().map(|(k, n)| format!("{n} {k}")).collect();
        result.log(format!(
            "Zune: {n} file(s) skipped — they need converting first, which this build doesn't do yet ({})",
            kinds.join(", ")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zune::objects::fake::Fake;

    fn obj(handle: u32, rel: &str) -> ZuneObject {
        ZuneObject { handle, rel: rel.into(), content_key: "old".into(), ..ZuneObject::default() }
    }

    fn up(lib: &Path, rel: &str) -> Upload {
        Upload {
            src: lib.join(rel).to_string_lossy().into_owned(),
            rel: rel.into(),
            content_key: format!("key-{rel}"),
            size: 3,
            label: format!("+ {rel}"),
        }
    }

    #[test]
    fn a_sync_moves_removes_replaces_adds_and_skips_what_needs_converting() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["Art/Alb/01 New.mp3", "Art/Alb/02 Changed.mp3", "Art/Alb/03 Big.flac"] {
            std::fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            std::fs::write(lib.join(rel), b"abc").unwrap();
        }
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake::default();
        // what an earlier sync put there
        let mut w = Writer::new(&mut dev, 1);
        let t = |title: &str| Track {
            title: title.into(),
            album_artist: "Art".into(),
            album: "Alb".into(),
            format: format::MP3,
            extension: "mp3".into(),
            ..Track::default()
        };
        let old = w.push(&t("Old"), b"o", None, &mut |_| {}).unwrap().handle;
        let renamed = w.push(&t("Before"), b"b", None, &mut |_| {}).unwrap().handle;
        let changed = w.push(&t("Changed"), b"c", None, &mut |_| {}).unwrap().handle;
        let mut table = HashMap::from([
            (old, obj(old, "Art/Alb/old.mp3")),
            (renamed, obj(renamed, "Art/Alb/before.mp3")),
            (changed, obj(changed, "Art/Alb/02 Changed.mp3")),
        ]);
        let work = Work {
            uploads: vec![
                up(&lib, "Art/Alb/01 New.mp3"),
                up(&lib, "Art/Alb/02 Changed.mp3"),
                up(&lib, "Art/Alb/03 Big.flac"),
            ],
            moves: vec![("Art/Alb/before.mp3".into(), up(&lib, "Art/Alb/after.mp3"))],
            removals: vec!["Art/Alb/old.mp3".into(), "Not/On/zune.mp3".into()],
        };
        let mut result = SyncResult::default();
        let mut w = Writer::new(&mut dev, 1);
        apply("s", &mut w, &mut table, &work, &mut cat, &mut result, &mut |_, _, _| {});

        assert_eq!((result.copied, result.skipped, result.failed), (2, 1, 0), "{:?}", result.logs);
        let mut rels: Vec<&str> = table.values().map(|o| o.rel.as_str()).collect();
        rels.sort();
        assert_eq!(rels, ["Art/Alb/01 New.mp3", "Art/Alb/02 Changed.mp3", "Art/Alb/after.mp3"]);
        assert_eq!(table[&renamed].rel, "Art/Alb/after.mp3", "a move keeps the device track");
        assert!(!dev.objects.contains_key(&old), "removed");
        assert!(!dev.objects.contains_key(&changed), "the old version of a changed file is gone");
        let new_changed = table.values().find(|o| o.rel == "Art/Alb/02 Changed.mp3").unwrap();
        assert_eq!(new_changed.content_key, "key-Art/Alb/02 Changed.mp3");
        assert!(!new_changed.adopted);
        assert!(dev.by_path("Music/Art/Alb/01 New.mp3").is_some(), "{:?}", dev.paths());
        assert!(result.logs.iter().any(|l| l.contains("1 file(s) skipped") && l.contains("1 FLAC")), "{:?}", result.logs);
    }

    #[test]
    fn blank_tags_come_from_the_catalog_then_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("07 Song.mp3");
        std::fs::write(&f, b"not really mp3").unwrap();
        let row = FileRow { title: "Song!".into(), artist: "Feat".into(), track_no: 7, ..FileRow::default() };
        let Ready::Track(t) = prepare(&f, "Band/Record/07 Song.mp3", Some(&row)) else { panic!() };
        assert_eq!(
            (t.title.as_str(), t.artist.as_str(), t.album_artist.as_str(), t.album.as_str(), t.track_no),
            ("Song!", "Feat", "Band", "Record", 7)
        );
        let Ready::Track(t) = prepare(&f, "loose.mp3", None) else { panic!() };
        assert_eq!((t.title.as_str(), t.filed_artist()), ("07 Song", "Unknown Artist"));
        assert_eq!(prepare(&tmp.path().join("x.flac"), "x.flac", None), Ready::NeedsConverting("FLAC".into()));
    }

    #[test]
    fn formats_the_zune_plays_as_they_are() {
        assert_eq!(zune_format(".mp3", ""), Some((format::MP3, "mp3")));
        assert_eq!(zune_format(".m4a", "aac"), Some((format::M4A, "m4a")));
        assert_eq!(zune_format(".m4a", "alac"), None);
        assert_eq!(zune_format(".flac", ""), None);
    }
}
