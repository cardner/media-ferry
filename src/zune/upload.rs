//! A sync to a Zune: what the copy plan asks for, done over MTP.
//!
//! The plan is the same as for any player (`sync::build_copy_jobs` and the
//! stale files of the scan); this carries it out:
//!
//! 1. **moves** (a library file renamed since it was put on the Zune) only
//!    change the catalog: the track on the device is the same;
//! 2. **removals** delete tracks this computer put there, and tracks matched
//!    to the library when music is chosen for the player;
//! 3. **uploads** send MP3, WMA and AAC files as they are. Other formats are
//!    converted first (`convert`), or skipped and counted without ffmpeg.
//!
//! Then the Zune is listed again, so the catalog shows what is really on it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::convert::{Preset, Setup, Shape};
use super::device::{self, Session};
use super::objects::{format, Link, Track, Writer};
use super::{keys, library};
use crate::catalog::{Catalog, FileRow, ZuneObject};
use crate::ipod::tags;
use crate::library::Library;
use crate::storage::{self, target::Target};
use crate::sync::result::SyncResult;
use crate::util::ProgressFn;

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
    /// The library they are from, for what the catalog knows of them.
    pub library: Library,
}

/// What a library file becomes on the Zune.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ready {
    /// Sent as it is.
    Track(Track),
    /// Converted first: `track` describes an AAC copy, unless [`as_preset`]
    /// says otherwise. `what` is the source format ("FLAC", "ALAC", …).
    Convert {
        track: Track,
        what: String,
        shape: Shape,
    },
}

/// Describes `track` as a copy converted with `preset`.
pub fn as_preset(track: &mut Track, preset: Preset) {
    track.format = preset.format();
    track.extension = preset.extension().into();
}

/// How lossless files are converted: ffmpeg, and where the results are kept.
#[derive(Debug, Clone)]
pub struct Converter {
    pub ffmpeg: super::convert::Ffmpeg,
    pub cache: PathBuf,
    /// Lossless files stay so (WMA Lossless) instead of going to AAC.
    pub lossless: bool,
    /// The most bytes of results to keep.
    pub keep: u64,
}

impl Converter {
    fn preset(&self, src: &str) -> Preset {
        Preset::for_ext(&tags::ext_of(src), self.lossless)
    }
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

/// The codec in an `.m4a`/`.mp4` file: "aac", "alac", or "" when it can't be
/// read. Reads only the file's structure, not its tags.
pub fn mp4_codec(path: &Path) -> String {
    use lofty::config::ParseOptions;
    use lofty::file::AudioFile;
    use lofty::mp4::{Mp4Codec, Mp4File};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    match Mp4File::read_from(&mut f, ParseOptions::new().read_tags(false))
        .map(|m| *m.properties().codec())
    {
        Ok(Mp4Codec::AAC) => "aac".into(),
        Ok(Mp4Codec::ALAC) => "alac".into(),
        _ => String::new(),
    }
}

/// Whether a library file needs converting before it can go on a Zune. An
/// `.m4a` is opened once to tell AAC from ALAC; the answer is kept in the
/// catalog by content key. One that can't be read counts as AAC: it is
/// checked again when it is sent.
pub fn needs_converting(cat: &Catalog, path: &Path, content_key: &str) -> bool {
    let ext = tags::ext_of(&path.to_string_lossy());
    if !matches!(ext.as_str(), ".m4a" | ".mp4") {
        return zune_format(&ext, "").is_none();
    }
    let codec = match cat.codec(content_key) {
        Some(c) => c,
        None => {
            let c = mp4_codec(&storage::on_disk(path));
            if !c.is_empty() {
                cat.set_codec(content_key, &c);
            }
            c
        }
    };
    codec == "alac"
}

/// Reads a library file's tags into a [`Track`]. Blank tags are filled from
/// `row` (the catalog's tags, which cover WMA: lofty can't read it), then from
/// the library path `rel` (`Artist/Album/NN Title.ext`).
pub fn prepare(path: &Path, rel: &str, row: Option<&FileRow>) -> Ready {
    let ext = tags::ext_of(&path.to_string_lossy());
    let info = tags::read(path).ok();
    let codec = info.as_ref().map(|i| i.codec.as_str()).unwrap_or("");
    let shape = info
        .as_ref()
        .map(|i| Shape {
            rate: i.samplerate,
            channels: i.channels,
        })
        .unwrap_or_default();
    let (fmt, extension, convert) = match zune_format(&ext, codec) {
        Some((f, e)) => (f, e, None),
        None => {
            let what = match (ext.as_str(), codec) {
                (".m4a" | ".mp4", "alac") => "ALAC".to_string(),
                (e, _) => e.trim_start_matches('.').to_ascii_uppercase(),
            };
            (format::M4A, "m4a", Some(what))
        }
    };
    let mut t = Track {
        format: fmt,
        extension: extension.into(),
        ..Track::default()
    };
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
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    fill(&mut t.title, &stem);
    match convert {
        None => Ready::Track(t),
        Some(what) => Ready::Convert {
            track: t,
            what,
            shape,
        },
    }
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
    let img = if img.width() > 240 || img.height() > 240 {
        img.thumbnail(240, 240)
    } else {
        img
    };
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

/// Carries out `work` on the Zune `on`. Writes need the MTPZ
/// handshake, so the key file in `key_setting` must be good.
pub fn run(
    on: &Target,
    key_setting: &str,
    setup: &Setup,
    cat: &mut Catalog,
    work: &Work,
    progress: ProgressFn,
) -> SyncResult {
    let mut result = SyncResult::default();
    let Some(serial) = device::serial_of(on.folder()).map(str::to_string) else {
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
    progress("Zune: reading plays", 0, 0);
    // a Zune that can't say what is on it isn't written to
    if let Err(e) = super::stats::record_plays(&mut session, cat, &serial, &mut result) {
        result.log(format!(
            "Zune: nothing changed — its songs could not be listed: {e}"
        ));
        return result;
    }
    let converter = converter_for(work, setup, cat, &mut result, progress);
    let mut table = cat.zune_objects(&serial);
    let mut w = Writer::new(&mut session, storage_id);
    apply(
        &serial,
        &mut w,
        &mut table,
        work,
        converter.as_ref(),
        cat,
        &mut result,
        progress,
    );
    if let Err(e) = cat.set_zune_objects(&serial, &table.values().cloned().collect::<Vec<_>>()) {
        result.log(format!("Zune: catalog not saved: {e}"));
    }
    drop(session);
    device::invalidate_disk_usage(on.folder());

    progress("Zune: listing what is on it now", 0, 0);
    match library::index(cat, &work.library, on.folder(), &mut |step| {
        progress(&format!("Zune: {step}"), 0, 0)
    }) {
        Ok(stats) => result.log(stats.summary()),
        Err(e) => result.log(format!("Zune: not listed again: {e}")),
    }
    result
}

/// ffmpeg for the uploads that need converting: found, or fetched where a
/// download exists. None (with the reason logged) when there's none, or when
/// nothing needs converting.
fn converter_for(
    work: &Work,
    setup: &Setup,
    cat: &Catalog,
    result: &mut SyncResult,
    progress: ProgressFn,
) -> Option<Converter> {
    let any = work
        .uploads
        .iter()
        .chain(work.moves.iter().map(|(_, u)| u))
        .any(|u| needs_converting(cat, Path::new(&u.src), &u.content_key));
    if !any {
        return None;
    }
    let found = match super::convert::find(&setup.ffmpeg) {
        Ok(f) => Ok(f),
        Err(why) if setup.ffmpeg.trim().is_empty() && super::convert::can_fetch() => {
            result.log(format!(
                "Zune: {why}; downloading one (LGPL build from github.com/BtbN/FFmpeg-Builds)"
            ));
            super::convert::fetch(&mut |got, total| progress("Downloading ffmpeg", got, total))
        }
        Err(why) => Err(why),
    };
    match found {
        Ok(ffmpeg) => {
            result.log(format!(
                "Zune: converting to {} with {}",
                Preset::for_ext("", setup.lossless).label(),
                super::convert::tool(&ffmpeg, setup.lossless)
            ));
            Some(Converter {
                ffmpeg,
                cache: super::convert::cache_dir(),
                lossless: setup.lossless,
                keep: setup.keep,
            })
        }
        Err(why) => {
            result.log(format!(
                "Zune: files that need converting are skipped — {why}"
            ));
            None
        }
    }
}

/// How many files are converted at once, ahead of sending.
fn batch_size() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 12)
}

/// The sync itself, on any [`Link`]. `table` is the
/// catalog's `zune_objects` for this Zune and is kept up to date; it is saved
/// to `cat` now and then, so an interrupted sync loses little.
#[allow(clippy::too_many_arguments)]
pub fn apply<L: Link>(
    serial: &str,
    w: &mut Writer<'_, L>,
    table: &mut HashMap<u32, ZuneObject>,
    work: &Work,
    converter: Option<&Converter>,
    cat: &mut Catalog,
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let mut uploads = follow_renames(table, &work.moves, result);
    remove(w, table, &work.removals, result, progress);
    uploads.extend(&work.uploads);
    let mut sending = Sending {
        w,
        table,
        converter,
        result,
        progress,
        total: uploads.iter().map(|u| u.size).sum(),
        done: 0,
        covers: HashMap::new(),
        converted: [(Preset::Lossless, 0), (Preset::Aac, 0)],
        skipped: HashMap::new(),
        no_room: None,
    };
    sending.send_all(serial, cat, &work.library, &uploads);
    sending.sum_up();
}

/// The track on the Zune that a library file is.
fn handle_of(table: &HashMap<u32, ZuneObject>, rel: &str) -> Option<u32> {
    let key = storage::fold_rel(rel);
    let mut tracks = table.values();
    let found = tracks.find(|o| storage::fold_rel(&o.rel) == key);
    found.map(|o| o.handle)
}

/// Moves: the catalog follows the library's new name. Returns those that are
/// not on the Zune, to be sent.
fn follow_renames<'a>(
    table: &mut HashMap<u32, ZuneObject>,
    moves: &'a [(String, Upload)],
    result: &mut SyncResult,
) -> Vec<&'a Upload> {
    let mut moved = 0;
    let mut absent = Vec::new();
    for (old, now) in moves {
        match handle_of(table, old).and_then(|h| table.get_mut(&h)) {
            Some(o) => {
                o.rel = now.rel.clone();
                o.content_key = now.content_key.clone();
                o.size = now.size;
                moved += 1;
            }
            None => absent.push(now),
        }
    }
    if moved > 0 {
        result.log(format!(
            "Zune: {moved} renamed in the library, kept on the Zune"
        ));
    }
    absent
}

fn remove<L: Link>(
    w: &mut Writer<'_, L>,
    table: &mut HashMap<u32, ZuneObject>,
    removals: &[String],
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let doomed: Vec<(u32, &String)> = removals
        .iter()
        .filter_map(|rel| handle_of(table, rel).map(|h| (h, rel)))
        .collect();
    if doomed.is_empty() {
        return;
    }
    progress("Zune: removing", 0, doomed.len() as u64);
    let handles: Vec<u32> = doomed.iter().map(|(h, _)| *h).collect();
    let mut span = crate::trace::span("zune.delete_tracks");
    span.rows(handles.len());
    let deleted = w.delete_tracks(&handles);
    drop(span);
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

/// The uploads of a sync while they are sent.
struct Sending<'a, 'w, 'p, L: Link> {
    w: &'a mut Writer<'w, L>,
    table: &'a mut HashMap<u32, ZuneObject>,
    converter: Option<&'a Converter>,
    result: &'a mut SyncResult,
    progress: ProgressFn<'p>,
    /// Bytes, as the library's files are, which is how the plan counts.
    total: u64,
    done: u64,
    /// By library folder.
    covers: HashMap<PathBuf, Option<Vec<u8>>>,
    converted: [(Preset, usize); 2],
    /// Files not sent as they need converting, by kind.
    skipped: HashMap<String, usize>,
    /// Set when the disk runs short: no more converting this sync.
    no_room: Option<String>,
}

impl<L: Link> Sending<'_, '_, '_, L> {
    /// In batches: the batch's lossless files are converted at once (in
    /// parallel), then its files are sent one by one.
    fn send_all(
        &mut self,
        serial: &str,
        cat: &mut Catalog,
        library: &Library,
        uploads: &[&Upload],
    ) {
        let library: HashMap<String, FileRow> = library
            .rows(cat)
            .into_iter()
            .map(|r| (storage::fold_rel(&r.rel), r))
            .collect();
        let (mut in_a_row, mut since_save, mut processed) = (0usize, 0usize, 0usize);
        for batch in uploads.chunks(batch_size()) {
            let span = crate::trace::span("zune.read_tags");
            let ready: Vec<Ready> = batch
                .iter()
                .map(|up| {
                    let row = library.get(&storage::fold_rel(&up.rel));
                    prepare(Path::new(&up.src), &up.rel, row)
                })
                .collect();
            drop(span);
            let mut converted = self.convert(batch, &ready);
            for (i, (up, ready)) in batch.iter().zip(ready).enumerate() {
                processed += 1;
                (self.progress)(&up.label, self.done, self.total);
                let file = self.file_to_send(up, ready, converted.remove(&i));
                let sent = file.map(|(track, bytes)| self.send(up, &track, &bytes));
                self.done += up.size;
                match sent {
                    Some(true) => in_a_row = 0,
                    Some(false) => in_a_row += 1,
                    None => continue,
                }
                if in_a_row >= GIVE_UP_AFTER {
                    let left = uploads.len() - processed;
                    self.result.log(format!(
                        "Zune: stopped after {GIVE_UP_AFTER} failures in a row; {left} not sent"
                    ));
                    return;
                }
                since_save += 1;
                if since_save >= SAVE_EVERY {
                    since_save = 0;
                    let tracks: Vec<ZuneObject> = self.table.values().cloned().collect();
                    let _ = cat.set_zune_objects(serial, &tracks);
                }
            }
            if let Some(conv) = self.converter {
                super::convert::prune(&conv.cache, conv.keep);
            }
        }
    }

    /// The converted copies of a batch, by their place in it. Files without one
    /// here are not converted: there is no ffmpeg, or no room for them.
    fn convert(
        &mut self,
        batch: &[&Upload],
        ready: &[Ready],
    ) -> HashMap<usize, Result<PathBuf, String>> {
        let to_convert: Vec<(usize, Shape)> = (ready.iter().enumerate())
            .filter_map(|(i, r)| match r {
                Ready::Convert { shape, .. } => Some((i, *shape)),
                Ready::Track(_) => None,
            })
            .collect();
        let Some(conv) = self.converter else {
            return HashMap::new();
        };
        if to_convert.is_empty() || self.no_room.is_some() {
            return HashMap::new();
        }
        if let Err(why) = super::convert::room(&conv.cache) {
            self.result.log(format!("Zune: converting stopped — {why}"));
            self.no_room = Some(why);
            return HashMap::new();
        }
        (self.progress)(
            &format!("Converting {} file(s)", to_convert.len()),
            self.done,
            self.total,
        );
        use rayon::prelude::*;
        let mut span = crate::trace::span("zune.convert_batch");
        span.rows(to_convert.len());
        to_convert
            .par_iter()
            .map(|&(i, shape)| {
                let up = batch[i];
                let out = super::convert::converted(
                    &conv.ffmpeg,
                    &conv.cache,
                    Path::new(&up.src),
                    &up.content_key,
                    shape,
                    conv.preset(&up.src),
                );
                (i, out)
            })
            .collect()
    }

    /// The track and its bytes. None when it is left out, or cannot be read or
    /// converted: that is the file's problem, not the Zune's. It counts as
    /// failed, but doesn't stop the sync.
    fn file_to_send(
        &mut self,
        up: &Upload,
        ready: Ready,
        converted: Option<Result<PathBuf, String>>,
    ) -> Option<(Track, Vec<u8>)> {
        let (track, file) = match (ready, converted) {
            (Ready::Track(track), _) => (track, Ok(PathBuf::from(&up.src))),
            (Ready::Convert { mut track, .. }, Some(file)) => {
                if let Some(conv) = self.converter {
                    let preset = conv.preset(&up.src);
                    as_preset(&mut track, preset);
                    if file.is_ok() {
                        let mut counts = self.converted.iter_mut();
                        if let Some((_, n)) = counts.find(|(p, _)| *p == preset) {
                            *n += 1;
                        }
                    }
                }
                (track, file)
            }
            (Ready::Convert { what, .. }, None) => {
                *self.skipped.entry(what).or_default() += 1;
                self.result.skipped += 1;
                return None;
            }
        };
        let bytes = file.and_then(|file| {
            let _span = crate::trace::span("zune.read_file");
            std::fs::read(&file).map_err(|e| format!("could not read {}: {e}", file.display()))
        });
        match bytes {
            Ok(bytes) => Some((track, bytes)),
            Err(e) => {
                self.result.failed += 1;
                self.result.log(format!("! {}: {e}", up.rel));
                None
            }
        }
    }

    /// Puts one track on the Zune, and whether it took it.
    fn send(&mut self, up: &Upload, track: &Track, bytes: &[u8]) -> bool {
        let src = PathBuf::from(&up.src);
        let dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
        let cover = self.covers.entry(dir).or_insert_with(|| {
            let _span = crate::trace::span("zune.cover");
            cover_jpeg(&src)
        });
        let span = crate::trace::span("zune.send_track");
        let (base, total, size) = (self.done, self.total, up.size);
        let sending = bytes.len().max(1) as u64;
        let progress = &mut self.progress;
        // progress counts the library file's size, as the plan does
        let pushed = self.w.push(track, bytes, cover.as_deref(), &mut |sent| {
            progress(
                &up.label,
                base + (sent as u64).min(sending) * size / sending,
                total,
            )
        });
        drop(span);
        let on_zune = match pushed {
            Ok(p) => p.handle,
            Err(e) => {
                self.result.failed += 1;
                self.result.log(format!("! {}: {e}", up.rel));
                return false;
            }
        };
        // a changed file: the old track goes once the new one is on
        if let Some(old) = handle_of(self.table, &up.rel) {
            self.w.delete_tracks(&[old]);
            self.table.remove(&old);
        }
        self.table.insert(
            on_zune,
            ZuneObject {
                handle: on_zune,
                rel: up.rel.clone(),
                content_key: up.content_key.clone(),
                size: up.size,
                adopted: false,
                title: track.title.clone(),
                track_no: track.device_track_no(),
                format: track.format,
            },
        );
        self.result.copied += 1;
        self.result.log(format!("+ {}", up.rel));
        true
    }

    /// The last lines of the log: what was converted, and what was left out.
    fn sum_up(self) {
        (self.progress)("Zune: sent", self.total, self.total.max(1));
        for (preset, n) in self.converted.into_iter().filter(|(_, n)| *n > 0) {
            self.result
                .log(format!("Zune: {n} file(s) converted to {}", preset.label()));
        }
        if self.skipped.is_empty() {
            return;
        }
        let mut what: Vec<_> = self.skipped.into_iter().collect();
        what.sort();
        let n: usize = what.iter().map(|(_, n)| n).sum();
        let kinds: Vec<String> = what.iter().map(|(k, n)| format!("{n} {k}")).collect();
        let why = match (self.no_room, self.converter) {
            (Some(why), _) => why,
            (None, Some(_)) => "not converted".into(),
            (None, None) => "there's no ffmpeg".into(),
        };
        self.result.log(format!(
            "Zune: {n} file(s) skipped — they need converting: {why} ({})",
            kinds.join(", ")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zune::objects::fake::Fake;

    fn obj(handle: u32, rel: &str) -> ZuneObject {
        ZuneObject {
            handle,
            rel: rel.into(),
            content_key: "old".into(),
            ..ZuneObject::default()
        }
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
    fn files_that_cannot_be_read_do_not_stop_the_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let good = "Art/Alb/05 Here.mp3";
        std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
        std::fs::write(lib.join(good), b"abc").unwrap();
        let mut uploads: Vec<Upload> = (1..=4)
            .map(|i| up(&lib, &format!("Art/Alb/0{i} Gone.mp3")))
            .collect();
        uploads.push(up(&lib, good));
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake::default();
        let mut table = HashMap::new();
        let mut result = SyncResult::default();
        let work = Work {
            uploads,
            ..Work::default()
        };
        let mut w = Writer::new(&mut dev, 1);
        apply(
            "s",
            &mut w,
            &mut table,
            &work,
            None,
            &mut cat,
            &mut result,
            &mut |_, _, _| {},
        );
        assert_eq!((result.copied, result.failed), (1, 4), "{:?}", result.logs);
        assert!(
            !result.logs.iter().any(|l| l.contains("stopped")),
            "{:?}",
            result.logs
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("! Art/Alb/01 Gone.mp3: could not read")),
            "{:?}",
            result.logs
        );
    }

    /// Six MP3s in a library folder, and the uploads that send them.
    fn six_tracks(lib: &Path) -> Vec<Upload> {
        (1..=6)
            .map(|i| {
                let rel = format!("Art/Alb/0{i} Song.mp3");
                std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
                std::fs::write(lib.join(&rel), vec![b'x'; 10 + i]).unwrap();
                up(lib, &rel)
            })
            .collect()
    }

    fn send(
        dev: &mut Fake,
        table: &mut HashMap<u32, ZuneObject>,
        cat: &mut Catalog,
        uploads: Vec<Upload>,
    ) -> SyncResult {
        let mut result = SyncResult::default();
        let work = Work {
            uploads,
            ..Work::default()
        };
        let mut w = Writer::new(dev, 1);
        apply(
            "s",
            &mut w,
            table,
            &work,
            None,
            cat,
            &mut result,
            &mut |_, _, _| {},
        );
        result
    }

    #[test]
    fn an_unplugged_zune_stops_the_sync_and_the_next_one_sends_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let uploads = six_tracks(&lib);
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake {
            unplug_after: Some(2),
            ..Fake::default()
        };
        let mut table = HashMap::new();
        let result = send(&mut dev, &mut table, &mut cat, uploads.clone());
        assert_eq!((result.copied, result.failed), (2, 3), "{:?}", result.logs);
        assert!(
            result
                .logs
                .iter()
                .any(|l| l == "Zune: stopped after 3 failures in a row; 1 not sent"),
            "{:?}",
            result.logs
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("! Art/Alb/03 Song.mp3: the Zune was unplugged")),
            "{:?}",
            result.logs
        );
        assert_eq!(table.len(), 2, "what was sent is kept");

        // plugged back in: the plan leaves out what is on it already
        dev.unplug_after = None;
        dev.gone = false;
        let rest: Vec<Upload> = uploads
            .into_iter()
            .filter(|u| !table.values().any(|o| o.rel == u.rel))
            .collect();
        assert_eq!(rest.len(), 4);
        let result = send(&mut dev, &mut table, &mut cat, rest);
        assert_eq!((result.copied, result.failed), (4, 0), "{:?}", result.logs);
        let mut on_zune: Vec<String> = dev
            .paths()
            .into_iter()
            .filter(|p| p.ends_with(".mp3"))
            .collect();
        on_zune.dedup();
        assert_eq!(on_zune.len(), 6, "each track once: {on_zune:?}");
        assert_eq!(table.len(), 6);
    }

    /// The catalog is saved now and then, so a computer that goes off in the
    /// middle of a sync knows most of what it sent.
    #[test]
    fn the_catalog_is_saved_during_a_long_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
        let uploads: Vec<Upload> = (1..=SAVE_EVERY + 1)
            .map(|i| {
                let rel = format!("Art/Alb/{i:02} Song.mp3");
                std::fs::write(lib.join(&rel), b"abc").unwrap();
                up(&lib, &rel)
            })
            .collect();
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let (mut dev, mut table) = (Fake::default(), HashMap::new());
        let result = send(&mut dev, &mut table, &mut cat, uploads);
        assert_eq!((result.copied, result.failed), (21, 0), "{:?}", result.logs);
        assert_eq!(table.len(), 21);
        assert_eq!(cat.zune_objects("s").len(), SAVE_EVERY);
    }

    /// A song renamed in the library that is not on the Zune after all.
    #[test]
    fn a_renamed_song_that_is_not_on_the_zune_is_sent() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let mut songs = six_tracks(&lib);
        let work = Work {
            library: Library::default(),
            moves: vec![("Art/Alb/before.mp3".into(), songs.remove(5))],
            uploads: vec![songs.remove(0)],
            removals: Vec::new(),
        };
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let (mut dev, mut table) = (Fake::default(), HashMap::new());
        let mut result = SyncResult::default();
        let mut shown = Vec::new();
        apply(
            "s",
            &mut Writer::new(&mut dev, 1),
            &mut table,
            &work,
            None,
            &mut cat,
            &mut result,
            &mut |what, done, total| shown.push(format!("{what} {done}/{total}")),
        );
        assert_eq!(
            result.logs,
            ["+ Art/Alb/06 Song.mp3", "+ Art/Alb/01 Song.mp3"]
        );
        // counted by the size of the library's files
        shown.dedup();
        assert_eq!(
            shown,
            [
                "+ Art/Alb/06 Song.mp3 0/6",
                "+ Art/Alb/06 Song.mp3 3/6",
                "+ Art/Alb/01 Song.mp3 3/6",
                "+ Art/Alb/01 Song.mp3 6/6",
                "Zune: sent 6/6",
            ]
        );
    }

    #[test]
    fn a_track_the_zune_keeps_stays_in_the_catalog() {
        let tmp = tempfile::tempdir().unwrap();
        let songs = six_tracks(&tmp.path().join("lib"));
        let rels: Vec<String> = songs[..2].iter().map(|u| u.rel.clone()).collect();
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let (mut dev, mut table) = (Fake::default(), HashMap::new());
        send(&mut dev, &mut table, &mut cat, songs[..2].to_vec());
        let kept = table.values().find(|o| o.rel == rels[0]).unwrap().handle;
        dev.undeletable.push(kept);
        let mut result = SyncResult::default();
        let work = Work {
            removals: rels.clone(),
            ..Work::default()
        };
        apply(
            "s",
            &mut Writer::new(&mut dev, 1),
            &mut table,
            &work,
            None,
            &mut cat,
            &mut result,
            &mut |_, _, _| {},
        );
        let expected = [
            format!("! {}: not removed", rels[0]),
            format!("- {}", rels[1]),
        ];
        assert_eq!(result.logs, expected);
        assert_eq!(result.failed, 1);
        assert_eq!(table.keys().collect::<Vec<_>>(), [&kept]);
    }

    #[test]
    fn one_failed_send_does_not_count_toward_giving_up() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        // busy, busy, ok, busy, busy, ok: never three in a row
        let mut dev = Fake {
            send_script: [
                Some(0x2019),
                Some(0x2019),
                None,
                Some(0x2019),
                Some(0x2019),
                None,
            ]
            .into(),
            ..Fake::default()
        };
        let mut table = HashMap::new();
        let result = send(&mut dev, &mut table, &mut cat, six_tracks(&lib));
        assert_eq!((result.copied, result.failed), (2, 4), "{:?}", result.logs);
        assert!(
            !result.logs.iter().any(|l| l.contains("stopped")),
            "{:?}",
            result.logs
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("! Art/Alb/01 Song.mp3: the Zune is busy")),
            "{:?}",
            result.logs
        );
    }

    #[test]
    fn a_full_zune_stops_the_sync_and_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake {
            send_script: [None, Some(0x200C), Some(0x200C), Some(0x200C)].into(),
            ..Fake::default()
        };
        let mut table = HashMap::new();
        let result = send(&mut dev, &mut table, &mut cat, six_tracks(&lib));
        assert_eq!((result.copied, result.failed), (1, 3), "{:?}", result.logs);
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("! Art/Alb/02 Song.mp3: the Zune is full")),
            "{:?}",
            result.logs
        );
        assert!(
            result.logs.iter().any(|l| l.ends_with("; 2 not sent")),
            "{:?}",
            result.logs
        );
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn a_track_that_cannot_join_its_album_is_taken_off_again() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake {
            link_script: [None, Some(0x2019)].into(),
            ..Fake::default()
        };
        let mut table = HashMap::new();
        let uploads: Vec<Upload> = six_tracks(&lib).into_iter().take(3).collect();
        let result = send(&mut dev, &mut table, &mut cat, uploads);
        assert_eq!((result.copied, result.failed), (2, 1), "{:?}", result.logs);
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("! Art/Alb/02 Song.mp3: the Zune is busy")),
            "{:?}",
            result.logs
        );
        assert!(
            dev.by_path("Music/Art/Alb/02 Song.mp3").is_none(),
            "{:?}",
            dev.paths()
        );
        let album = dev
            .objects
            .values()
            .find(|o| o.format == format::ALBUM)
            .unwrap();
        assert_eq!(album.refs.len(), 2, "the two sent tracks are in the album");
    }

    #[test]
    fn a_sync_moves_removes_replaces_adds_and_skips_what_needs_converting() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in [
            "Art/Alb/01 New.mp3",
            "Art/Alb/02 Changed.mp3",
            "Art/Alb/03 Big.flac",
        ] {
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
        let renamed = w
            .push(&t("Before"), b"b", None, &mut |_| {})
            .unwrap()
            .handle;
        let changed = w
            .push(&t("Changed"), b"c", None, &mut |_| {})
            .unwrap()
            .handle;
        let mut table = HashMap::from([
            (old, obj(old, "Art/Alb/old.mp3")),
            (renamed, obj(renamed, "Art/Alb/before.mp3")),
            (changed, obj(changed, "Art/Alb/02 Changed.mp3")),
        ]);
        let work = Work {
            library: Library::default(),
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
        apply(
            "s",
            &mut w,
            &mut table,
            &work,
            None,
            &mut cat,
            &mut result,
            &mut |_, _, _| {},
        );

        assert_eq!(
            (result.copied, result.skipped, result.failed),
            (2, 1, 0),
            "{:?}",
            result.logs
        );
        let mut rels: Vec<&str> = table.values().map(|o| o.rel.as_str()).collect();
        rels.sort();
        assert_eq!(
            rels,
            [
                "Art/Alb/01 New.mp3",
                "Art/Alb/02 Changed.mp3",
                "Art/Alb/after.mp3"
            ]
        );
        assert_eq!(
            table[&renamed].rel, "Art/Alb/after.mp3",
            "a move keeps the device track"
        );
        assert!(!dev.objects.contains_key(&old), "removed");
        assert!(
            !dev.objects.contains_key(&changed),
            "the old version of a changed file is gone"
        );
        let new_changed = table
            .values()
            .find(|o| o.rel == "Art/Alb/02 Changed.mp3")
            .unwrap();
        assert_eq!(new_changed.content_key, "key-Art/Alb/02 Changed.mp3");
        assert!(!new_changed.adopted);
        assert!(
            dev.by_path("Music/Art/Alb/01 New.mp3").is_some(),
            "{:?}",
            dev.paths()
        );
        assert!(
            result.logs.iter().any(|l| l.contains("1 file(s) skipped")
                && l.contains("1 FLAC")
                && l.contains("no ffmpeg")),
            "{:?}",
            result.logs
        );
    }

    #[test]
    fn blank_tags_come_from_the_catalog_then_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("07 Song.mp3");
        std::fs::write(&f, b"not really mp3").unwrap();
        let row = FileRow {
            title: "Song!".into(),
            artist: "Feat".into(),
            track_no: 7,
            ..FileRow::default()
        };
        let Ready::Track(t) = prepare(&f, "Band/Record/07 Song.mp3", Some(&row)) else {
            panic!()
        };
        assert_eq!(
            (
                t.title.as_str(),
                t.artist.as_str(),
                t.album_artist.as_str(),
                t.album.as_str(),
                t.track_no
            ),
            ("Song!", "Feat", "Band", "Record", 7)
        );
        let Ready::Track(t) = prepare(&f, "loose.mp3", None) else {
            panic!()
        };
        assert_eq!(
            (t.title.as_str(), t.filed_artist()),
            ("07 Song", "Unknown Artist")
        );
        let Ready::Convert { track, what, .. } =
            prepare(&tmp.path().join("x.flac"), "A/B/x.flac", None)
        else {
            panic!()
        };
        assert_eq!(
            (what.as_str(), track.format, track.extension.as_str()),
            ("FLAC", format::M4A, "m4a")
        );
        assert_eq!(track.filed_artist(), "A");
    }

    #[test]
    fn the_codec_of_an_m4a_is_remembered_by_content_key() {
        let tmp = tempfile::tempdir().unwrap();
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let m4a = tmp.path().join("a.m4a");
        std::fs::write(&m4a, b"not an mp4").unwrap();
        // unreadable: counts as AAC, and nothing is remembered
        assert!(!needs_converting(&cat, &m4a, "k1"));
        assert_eq!(cat.codec("k1"), None);
        cat.set_codec("k1", "alac");
        assert!(
            needs_converting(&cat, &m4a, "k1"),
            "the remembered answer is used"
        );
        assert!(needs_converting(&cat, &tmp.path().join("b.flac"), "k2"));
        assert!(!needs_converting(&cat, &tmp.path().join("c.mp3"), "k3"));
    }

    /// Runs the ffmpeg on this computer, if there is one.
    #[test]
    fn lossless_files_are_converted_and_sent_as_aac() {
        sent_converted(Preset::Aac, u64::MAX);
        sent_converted(Preset::Aac, 0);
    }

    #[test]
    fn a_player_set_to_lossless_gets_wma_lossless() {
        sent_converted(Preset::Lossless, u64::MAX);
    }

    fn sent_converted(preset: Preset, keep: u64) {
        let Ok(ffmpeg) = crate::zune::convert::find("") else {
            eprintln!("no ffmpeg here: skipped");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let rel = "Art/Alb/01 Tone.wav";
        std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
        // half a second of silence, 16-bit mono 8 kHz
        let data = vec![0u8; 8_000];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for v in [1u16, 1] {
            wav.extend(v.to_le_bytes());
        }
        for v in [8_000u32, 16_000] {
            wav.extend(v.to_le_bytes());
        }
        for v in [2u16, 16] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(&data);
        std::fs::write(lib.join(rel), &wav).unwrap();
        let conv = Converter {
            ffmpeg,
            cache: tmp.path().join("cache"),
            lossless: preset == Preset::Lossless,
            keep,
        };
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut dev = Fake::default();
        let mut table = HashMap::new();
        let work = Work {
            uploads: vec![up(&lib, rel)],
            ..Work::default()
        };
        let mut result = SyncResult::default();
        let mut w = Writer::new(&mut dev, 1);
        apply(
            "s",
            &mut w,
            &mut table,
            &work,
            Some(&conv),
            &mut cat,
            &mut result,
            &mut |_, _, _| {},
        );
        assert_eq!(
            (result.copied, result.skipped, result.failed),
            (1, 0, 0),
            "{:?}",
            result.logs
        );
        let h = dev
            .by_path(&format!("Music/Art/Alb/01 Tone.{}", preset.extension()))
            .expect("sent with its new extension");
        assert_eq!(dev.objects[&h].format, preset.format());
        let cached = crate::zune::convert::cache_path(
            &conv.cache,
            &format!("key-{rel}"),
            Path::new(""),
            preset,
        );
        assert!(!dev.objects[&h].data.is_empty());
        match keep {
            0 => assert!(!cached.exists(), "kept, though none should be"),
            _ => assert_eq!(
                std::fs::read(&cached).unwrap(),
                dev.objects[&h].data,
                "the converted file was sent"
            ),
        }
        let o = table.values().next().unwrap();
        assert_eq!(
            (o.rel.as_str(), o.size, o.format),
            (rel, 3, preset.format()),
            "the catalog keeps the library file's size"
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| *l == format!("Zune: 1 file(s) converted to {}", preset.label())),
            "{:?}",
            result.logs
        );
    }

    #[test]
    fn formats_the_zune_plays_as_they_are() {
        assert_eq!(zune_format(".mp3", ""), Some((format::MP3, "mp3")));
        assert_eq!(zune_format(".m4a", "aac"), Some((format::M4A, "m4a")));
        assert_eq!(zune_format(".m4a", "alac"), None);
        assert_eq!(zune_format(".flac", ""), None);
    }
}
