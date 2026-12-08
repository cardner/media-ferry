//! Apple iTunesDB for iPods (Classic 6G/6.5G/7G, hash58), so the Apple-side
//! firmware of a Rockbox dual-boot iPod lists the music this app copies.
//!
//! A Rust port of morgenman/RepriseOS-Sync-Tool (`ipodsync`) @ 477c54f, GPL-3.0.
//! This file follows `ipodsync/sync.py` (`sync`, `scan`, `unchanged`, `fits`,
//! `unify_spellings`, `read_playlists`); album art is in `artwork_write`. Not
//! ported yet: podcasts, videos, Genius, and FAT 8.3 short names.
//!
//! The music files are not moved: they stay where the copy step put them and
//! the database points at them. The iPod must already have an iTunesDB signed
//! for its GUID (restore or initialise it once in Finder/iTunes); every record
//! this code does not understand is kept byte for byte.

pub mod artwork;
pub mod artwork_write;
pub mod build;
pub mod cache;
pub mod chunk;
pub mod collate;
pub mod device;
pub mod hash58;
pub mod playcounts;
pub mod tags;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use build::{apply_tracks, track_from_tags, Rng, Track};
use cache::{now, Cache, ContentKey, Row};
use chunk::ITunesDb;
pub use tags::Firmware;

/// Seconds from 1904-01-01 (Mac epoch) to 1970-01-01.
pub const MAC_EPOCH_OFFSET: i64 = 2_082_844_800;

pub const CACHE_PATH: &str = ".walkman-sync/ipod.sqlite";
pub const PLAYLISTS: &str = "Playlists";
/// RepriseOS builds paths in a 258-byte buffer ...
const PATH_MAX_UTF8: usize = 257;
/// ... and reads at most 256 UTF-16 units back from the DB.
const PATH_MAX_UTF16: usize = 256;

#[derive(Clone, Debug)]
pub struct Options {
    /// Folders below the iPod root to index, e.g. `["Music"]`.
    pub folders: Vec<String>,
    pub firmware: Firmware,
    /// FireWire GUID override (16 hex digits); detected when None.
    pub guid: Option<String>,
    pub dry_run: bool,
    pub allow_mass_removal: bool,
    /// Write album artwork (ArtworkDB + .ithmb files).
    pub artwork: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            folders: vec!["Music".into()],
            firmware: Firmware::Stock,
            guid: None,
            dry_run: false,
            allow_mass_removal: false,
            artwork: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub logs: Vec<String>,
    /// The new iTunesDB was written (or, on a dry run, built and verified).
    pub ok: bool,
    pub tracks: usize,
    pub added: usize,
    pub moved: usize,
    pub updated: usize,
    pub removed: usize,
    pub merged_plays: usize,
    /// Refused because too many known tracks vanished.
    pub mass_removal_blocked: bool,
}

impl Outcome {
    fn log(&mut self, m: impl Into<String>) {
        self.logs.push(m.into());
    }
    fn fail(mut self, m: impl Into<String>) -> Self {
        self.log(m);
        self.ok = false;
        self
    }
}

fn mtime_secs(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Media files below `folders`, as root-relative '/' paths -> (size, mtime).
pub fn scan(root: &Path, folders: &[String]) -> BTreeMap<String, (u64, i64)> {
    let mut found = BTreeMap::new();
    for folder in folders {
        let base = root.join(folder);
        let walker = walkdir::WalkDir::new(&base)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));
        for entry in walker.flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy();
            if !tags::is_media(&name) {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if let Ok(md) = entry.metadata() {
                found.insert(rel, (md.len(), mtime_secs(&md)));
            }
        }
    }
    found
}

/// FAT stores local time, so a timezone/DST change shifts every mtime by whole hours.
pub fn unchanged(row: &Row, size: u64, mtime: i64) -> bool {
    unchanged_stat(row.size, row.mtime, size, mtime)
}

pub fn unchanged_stat(old_size: u64, old_mtime: i64, size: u64, mtime: i64) -> bool {
    let d = (old_mtime - mtime).abs();
    old_size == size && (d <= 2 || (d % 3600 <= 2 && d <= 14 * 3600))
}

pub fn fits(rel: &str) -> bool {
    let p = format!("/{rel}");
    p.len() <= PATH_MAX_UTF8 && p.encode_utf16().count() <= PATH_MAX_UTF16
}

fn fold(text: &str) -> String {
    text.nfkc().collect::<String>().to_lowercase().trim().to_string()
}

/// One spelling per name. The firmware sorts case-insensitively but lists each
/// distinct string as its own entry, so 'System Of A Down' and 'System of a
/// Down' became two entries whose tracks interleaved. Each name takes the
/// spelling most of its tracks use (albums: per album artist). Returns the
/// number of tracks changed.
pub fn unify_spellings(tracks: &mut [Track]) -> usize {
    fn canonical<K: std::hash::Hash + Eq + Clone>(values: Vec<(K, String)>) -> HashMap<K, String> {
        let mut counts: HashMap<K, HashMap<String, usize>> = HashMap::new();
        for (k, v) in values {
            if !v.is_empty() {
                *counts.entry(k).or_default().entry(v).or_default() += 1;
            }
        }
        counts
            .into_iter()
            .map(|(k, c)| {
                let best = c.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0))).unwrap().0;
                (k, best)
            })
            .collect()
    }
    let names = canonical(
        tracks
            .iter()
            .flat_map(|t| [t.artist.clone(), t.album_artist.clone()])
            .map(|v| (fold(&v), v))
            .collect(),
    );
    let genres = canonical(tracks.iter().map(|t| (fold(&t.genre), t.genre.clone())).collect());
    let composers = canonical(tracks.iter().map(|t| (fold(&t.composer), t.composer.clone())).collect());
    let mut changed = vec![false; tracks.len()];
    let pick = |map: &HashMap<String, String>, v: &str| -> String {
        if v.is_empty() {
            String::new()
        } else {
            map.get(&fold(v)).cloned().unwrap_or_else(|| v.to_string())
        }
    };
    for (i, t) in tracks.iter_mut().enumerate() {
        let before = (t.artist.clone(), t.album_artist.clone(), t.genre.clone(), t.composer.clone());
        t.artist = pick(&names, &t.artist);
        t.album_artist = pick(&names, &t.album_artist);
        t.genre = pick(&genres, &t.genre);
        t.composer = pick(&composers, &t.composer);
        changed[i] = before != (t.artist.clone(), t.album_artist.clone(), t.genre.clone(), t.composer.clone());
    }
    let album_key = |t: &Track| {
        let who = if t.album_artist.is_empty() { &t.artist } else { &t.album_artist };
        (fold(who), fold(&t.album))
    };
    let albums = canonical(tracks.iter().map(|t| (album_key(t), t.album.clone())).collect());
    for (i, t) in tracks.iter_mut().enumerate() {
        if t.album.is_empty() {
            continue;
        }
        if let Some(new) = albums.get(&album_key(t)) {
            if *new != t.album {
                changed[i] = true;
                t.album = new.clone();
            }
        }
    }
    changed.iter().filter(|c| **c).count()
}

/// Lexically normalise a '/'-separated path ("a/./b/../c" -> "a/c").
fn normpath(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out.join("/")
}

fn playlist_key(p: &str) -> String {
    const DASHES: [char; 7] = ['\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}'];
    p.nfc()
        .collect::<String>()
        .to_lowercase()
        .chars()
        .map(|c| if DASHES.contains(&c) { '-' } else { c })
        .collect()
}

/// Playlists from `.m3u` / `.m3u8` files directly inside `folders` (relative to
/// the root). Entries may be relative to the playlist file, relative to the
/// iPod root, or absolute from the root ("/Music/..."). Returns None when no
/// folder holds a playlist file (existing playlists are then kept).
pub fn read_playlists(
    root: &Path,
    folders: &[String],
    ids: &HashMap<String, u32>,
    out: &mut Outcome,
) -> Option<Vec<(String, Vec<u32>)>> {
    // FAT32 is case-insensitive, so playlist paths may differ from the disk in case.
    let by_key: HashMap<String, u32> = ids.iter().map(|(p, i)| (playlist_key(p), *i)).collect();
    let mut found_any = false;
    let mut result: Vec<(String, Vec<u32>)> = Vec::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(root.join(folder)) else { continue };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let ext = tags::ext_of(&n);
                !n.starts_with('.') && (ext == ".m3u" || ext == ".m3u8") && p.is_file()
            })
            .collect();
        files.sort();
        for file in files {
            found_any = true;
            let name = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let raw = fs::read(&file).unwrap_or_default();
            let text = String::from_utf8_lossy(&raw);
            let text = text.trim_start_matches('\u{feff}');
            let (mut members, mut missing) = (Vec::new(), Vec::new());
            for line in text.lines() {
                let entry = line.trim().replace('\\', "/");
                if entry.is_empty() || entry.starts_with('#') {
                    continue;
                }
                let candidates = if let Some(abs) = entry.strip_prefix('/') {
                    vec![abs.to_string()]
                } else {
                    vec![normpath(&format!("{folder}/{entry}")), normpath(&entry)]
                };
                match candidates.iter().find_map(|c| by_key.get(&playlist_key(c))) {
                    Some(id) => members.push(*id),
                    None => missing.push(entry),
                }
            }
            let mut line = format!("  playlist {name:?}: {} tracks", members.len());
            if !missing.is_empty() {
                line.push_str(&format!(", {} not found", missing.len()));
            }
            out.log(line);
            for m in missing.iter().take(5) {
                out.log(format!("    not found: {m}"));
            }
            if let Some(existing) = result.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                existing.1 = members;
            } else {
                result.push((name, members));
            }
        }
    }
    found_any.then_some(result)
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("walkman-sync-new");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Index the music on a mounted iPod and write its iTunesDB.
pub fn sync_db(root: &Path, opts: &Options, progress: &mut dyn FnMut(&str, u64, u64)) -> Outcome {
    let mut out = Outcome::default();
    let t0 = std::time::Instant::now();
    let itunes = root.join(device::ITUNES_DIR);
    let db_path = itunes.join("iTunesDB");
    if !db_path.is_file() {
        return out.fail(format!(
            "{} not found: restore or set up the iPod once in Finder/iTunes, then sync again.",
            db_path.display()
        ));
    }
    // The tag cache is always kept (it only speeds up later runs); a dry run
    // never touches the iTunesDB or the device's Play Counts.
    let cache = match Cache::open(&root.join(CACHE_PATH)) {
        Ok(c) => c,
        Err(e) => return out.fail(format!("iPod cache: {e}")),
    };
    let guid = opts
        .guid
        .clone()
        .or_else(|| cache.get_meta("guid").and_then(|v| v.as_str().map(str::to_string)))
        .or_else(|| device::detect_guid(root));
    let Some(guid) = guid else {
        return out.fail("Could not find the iPod's FireWire GUID (iPod_Control/Device/SysInfo). Set ipod_guid in sync.json (16 hex digits, the iPod's USB serial).");
    };
    let fwid = match hash58::parse_guid(&guid) {
        Ok(f) => f,
        Err(e) => return out.fail(e.to_string()),
    };
    let _ = cache.set_meta("guid", serde_json::json!(guid));

    let current = match fs::read(&db_path) {
        Ok(b) => b,
        Err(e) => return out.fail(format!("read {}: {e}", db_path.display())),
    };
    if !hash58::verify(&current, &fwid) {
        return out.fail(format!(
            "The iTunesDB on the iPod is not signed for GUID {guid}; refusing to continue."
        ));
    }
    let mut template = match ITunesDb::from_bytes(&current) {
        Ok(db) => db,
        Err(e) => return out.fail(format!("iTunesDB: {e}")),
    };
    let mut rows = match cache.rows() {
        Ok(r) => r,
        Err(e) => return out.fail(format!("iPod cache: {e}")),
    };

    // 1. merge plays/skips/ratings recorded on the device since the last sync
    let pc_path = itunes.join("Play Counts");
    if pc_path.exists() && !opts.dry_run {
        let entries = fs::read(&pc_path)
            .map_err(anyhow::Error::from)
            .and_then(|b| playcounts::parse(&b));
        match entries {
            Err(e) => out.log(format!("Play Counts unreadable, ignored: {e}")),
            Ok(entries) => {
                let mhits = template.tracks();
                if entries.len() != mhits.len() {
                    out.log(format!(
                        "Play Counts has {} entries but the iTunesDB has {} tracks; ignoring it",
                        entries.len(),
                        mhits.len()
                    ));
                } else {
                    let ids: Vec<u32> = mhits.iter().map(|m| m.get_u32(0x10)).collect();
                    let by_id: HashMap<u32, String> = rows.values().map(|r| (r.id, r.path.clone())).collect();
                    for (pc, id) in entries.iter().zip(ids) {
                        let Some(row) = by_id.get(&id).and_then(|p| rows.get_mut(p)) else { continue };
                        if pc.plays > 0 || pc.skips > 0 || pc.rating.is_some_and(|r| r != row.rating) {
                            out.merged_plays += 1;
                        }
                        row.playcount += pc.plays;
                        row.skipcount += pc.skips;
                        row.last_played = row.last_played.max(pc.last_played);
                        row.last_skipped = row.last_skipped.max(pc.last_skipped);
                        if let Some(r) = pc.rating {
                            row.rating = r;
                        }
                        if pc.bookmark_ms != 0 {
                            row.bookmark = pc.bookmark_ms;
                        } else if pc.plays > 0 {
                            row.bookmark = 0;
                        }
                        let _ = cache.put(row);
                    }
                }
            }
        }
    }

    // 2. scan the disk and work out what changed
    progress("iPod: scanning", 0, 0);
    let found = scan(root, &opts.folders);
    let todo: Vec<String> = found
        .iter()
        .filter(|(p, (s, m))| rows.get(*p).map_or(true, |r| !unchanged(r, *s, *m)))
        .map(|(p, _)| p.clone())
        .collect();
    out.log(format!("iPod: {} files, {} new or changed", found.len(), todo.len()));
    let mut results: HashMap<String, (Option<tags::TagInfo>, Option<String>)> = HashMap::new();
    for (n, p) in todo.iter().enumerate() {
        progress(&format!("iPod: reading tags {p}"), n as u64, todo.len() as u64);
        let r = match tags::read(&root.join(p)) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e.to_string())),
        };
        results.insert(p.clone(), r);
    }

    // 3. update the cache: changed files keep their identity; vanished files may have moved
    let mut gone: BTreeMap<String, Row> = rows
        .iter()
        .filter(|(p, _)| !found.contains_key(*p))
        .map(|(p, r)| (p.clone(), r.clone()))
        .collect();
    // A drive that vanishes or remounts mid-scan looks like mass deletion; never
    // act on that without being told to.
    if gone.len() > 200usize.max(rows.len() / 10) && !opts.allow_mass_removal {
        out.mass_removal_blocked = true;
        let _ = cache.close();
        return out.fail(format!(
            "{} of {} known iPod tracks are missing; refusing to remove them (was the iPod unplugged?).",
            gone.len(),
            rows.len()
        ));
    }
    let mut moved_from: HashMap<ContentKey, String> = gone
        .values()
        .filter(|r| r.tags.is_some())
        .map(|r| (r.content_key(), r.path.clone()))
        .collect();
    let meta_next = cache.get_meta("next_id").and_then(|v| v.as_u64()).unwrap_or(1000) as u32;
    let mut next_id = rows.values().map(|r| r.id).max().unwrap_or(0).max(meta_next.saturating_sub(1)) + 1;
    let mut rng = Rng::from_entropy();
    for p in &todo {
        let (size, mtime) = found[p];
        let (t, err) = results.remove(p).unwrap_or((None, None));
        let mut row = match rows.remove(p) {
            Some(old) => {
                out.updated += 1;
                old
            }
            None => {
                let probe = Row { size, tags: t.clone(), ..Default::default() };
                let src = if t.is_some() { moved_from.remove(&probe.content_key()) } else { None };
                match src.and_then(|path| gone.remove(&path)) {
                    Some(old) => {
                        let _ = cache.delete(&old.path);
                        rows.remove(&old.path);
                        out.moved += 1;
                        old
                    }
                    None => {
                        out.added += 1;
                        let row = Row { id: next_id, dbid: rng.id63(), added: now(), ..Default::default() };
                        next_id += 1;
                        row
                    }
                }
            }
        };
        row.path = p.clone();
        row.size = size;
        row.mtime = mtime;
        row.tags = t;
        row.error = err;
        let _ = cache.put(&row);
        rows.insert(p.clone(), row);
    }
    for p in gone.keys() {
        rows.remove(p);
        let _ = cache.delete(p);
        out.removed += 1;
    }
    let _ = cache.set_meta("next_id", serde_json::json!(next_id));
    let _ = cache.commit();

    // 4. build the track list
    let mut tracks: Vec<Track> = Vec::new();
    let mut skipped_fmt: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut too_long: Vec<String> = Vec::new();
    let mut included: HashMap<String, u32> = HashMap::new();
    for p in found.keys() {
        let r = &rows[p];
        let Some(tg) = &r.tags else {
            errors.push((p.clone(), r.error.clone().unwrap_or_default()));
            continue;
        };
        let ext = tags::ext_of(p);
        if !tags::playable(&ext, tg, opts.firmware) {
            *skipped_fmt.entry(ext).or_default() += 1;
            continue;
        }
        if !fits(p) {
            too_long.push(p.clone());
            continue;
        }
        let mut t = track_from_tags(p, tg, r.size, r.mtime);
        t.id = r.id;
        t.dbid = r.dbid;
        t.added = r.added;
        t.playcount = r.playcount;
        t.skipcount = r.skipcount;
        t.rating = r.rating;
        t.last_played = r.last_played;
        t.last_skipped = r.last_skipped;
        t.bookmark_ms = r.bookmark;
        if opts.firmware == Firmware::Stock {
            t.stream_rate = 0;
            t.stream_channels = 0;
        }
        included.insert(p.clone(), r.id);
        tracks.push(t);
    }
    let respelled = unify_spellings(&mut tracks);
    let mut pl_folders = vec![PLAYLISTS.to_string()];
    pl_folders.extend(opts.folders.iter().cloned());
    let playlists = read_playlists(root, &pl_folders, &included, &mut out);

    // album art: .ithmb data is appended (and synced) here; the ArtworkDB is
    // written just before the iTunesDB, so a link never points at a missing image
    let mut artwork_db: Option<Vec<u8>> = None;
    if opts.artwork {
        let dbids: HashMap<u32, u64> = tracks.iter().map(|t| (t.id, t.dbid)).collect();
        let art_tracks: Vec<artwork_write::ArtTrack> = included
            .iter()
            .filter_map(|(p, id)| {
                Some(artwork_write::ArtTrack { id: *id, dbid: *dbids.get(id)?, path: p.clone() })
            })
            .collect();
        match artwork_write::build(root, &art_tracks, cache.conn(), !opts.dry_run, progress) {
            Ok(art) => {
                for t in tracks.iter_mut() {
                    if let Some((id, size)) = art.links.get(&t.id) {
                        t.art_id = *id;
                        t.art_size = *size;
                    }
                }
                out.logs.extend(art.logs);
                for d in art.without_art.iter().take(20) {
                    out.log(format!("    no art: {d}"));
                }
                if art.without_art.len() > 20 {
                    out.log(format!("    ... and {} more albums without art", art.without_art.len() - 20));
                }
                artwork_db = art.artwork_db;
            }
            Err(e) => out.log(format!("  artwork skipped: {e}")),
        }
        let _ = cache.commit();
    }

    progress("iPod: building iTunesDB", 0, 0);
    let tracks = match apply_tracks(&mut template, tracks, &mut rng, playlists.as_deref()) {
        Ok(t) => t,
        Err(e) => return out.fail(format!("iTunesDB build: {e}")),
    };
    let bytes = template.to_bytes();
    let signed = match hash58::sign(&bytes, &fwid) {
        Ok(s) => s,
        Err(e) => return out.fail(format!("iTunesDB sign: {e}")),
    };
    let round_trip = ITunesDb::from_bytes(&signed).map(|mut db| db.to_bytes() == signed);
    if !matches!(round_trip, Ok(true)) || !hash58::verify(&signed, &fwid) {
        return out.fail("internal error: the new iTunesDB does not round-trip; nothing written");
    }
    out.tracks = tracks.len();

    // 5. report and write
    out.log(format!(
        "iPod database: {} tracks (added {}, moved {}, re-read {}, removed {}; play stats merged for {})",
        out.tracks, out.added, out.moved, out.updated, out.removed, out.merged_plays
    ));
    if respelled > 0 {
        out.log(format!(
            "  {respelled} tracks use another spelling of their artist, album or genre (names that differ only in case)"
        ));
    }
    if !skipped_fmt.is_empty() {
        let list: Vec<String> = skipped_fmt.iter().map(|(e, n)| format!("{n} {e}")).collect();
        out.log(format!(
            "  not playable on {} firmware, left out of the iPod menus (Rockbox still plays them): {}",
            opts.firmware.name(),
            list.join(", ")
        ));
    }
    for (p, e) in errors.iter().take(20) {
        out.log(format!("  unreadable: {p}: {e}"));
    }
    if errors.len() > 20 {
        out.log(format!("  ... and {} more unreadable files", errors.len() - 20));
    }
    for p in &too_long {
        out.log(format!("  path too long for the iPod, left out: {p}"));
    }

    if opts.dry_run {
        let _ = cache.close();
        out.log("Dry run: iTunesDB not written.");
        out.ok = true;
        return out;
    }
    if !itunes.is_dir() {
        return out.fail(format!("{} is no longer mounted; nothing written", root.display()));
    }
    let bak = itunes.join("iTunesDB.bak");
    if !bak.exists() {
        if let Err(e) = fs::copy(&db_path, &bak) {
            return out.fail(format!("backup {}: {e}", bak.display()));
        }
    }
    if let Err(e) = fs::copy(&db_path, itunes.join("iTunesDB.prev")) {
        return out.fail(format!("backup iTunesDB.prev: {e}"));
    }
    if let Some(art) = &artwork_db {
        if let Err(e) = artwork_write::write_artwork_db(root, art) {
            return out.fail(format!("write ArtworkDB: {e}"));
        }
    }
    if let Err(e) = write_atomic(&db_path, &signed) {
        return out.fail(format!("write {}: {e}", db_path.display()));
    }
    if pc_path.exists() {
        let _ = fs::remove_file(&pc_path); // merged above; the device starts a fresh one
    }
    let _ = cache.close();
    out.log(format!(
        "Wrote {} ({:.1} MB, {:.0} s; previous copy: iTunesDB.prev). Eject the iPod before unplugging.",
        db_path.display(),
        signed.len() as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    ));
    out.ok = true;
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn fat_mtime_tolerance() {
        let row = Row { size: 10, mtime: 1_000_000, ..Default::default() };
        assert!(unchanged(&row, 10, 1_000_002));
        assert!(unchanged(&row, 10, 1_000_000 + 3600));
        assert!(unchanged(&row, 10, 1_000_000 - 14 * 3600));
        assert!(!unchanged(&row, 10, 1_000_000 + 15 * 3600));
        assert!(!unchanged(&row, 10, 1_000_100));
        assert!(!unchanged(&row, 11, 1_000_000));
    }

    #[test]
    fn path_limit() {
        assert!(fits("Music/A/B/01.mp3"));
        assert!(!fits(&format!("Music/{}.mp3", "x".repeat(260))));
        assert!(!fits(&format!("Music/{}.mp3", "é".repeat(130))));
    }

    #[test]
    fn spellings_unify() {
        let mk = |artist: &str, album: &str| Track { artist: artist.into(), album: album.into(), ..Default::default() };
        let mut ts = vec![
            mk("System of a Down", "Toxicity"),
            mk("System of a Down", "Toxicity"),
            mk("System Of A Down", "toxicity"),
        ];
        assert_eq!(unify_spellings(&mut ts), 1);
        assert!(ts.iter().all(|t| t.artist == "System of a Down" && t.album == "Toxicity"));
    }

    #[test]
    fn normpath_and_playlists() {
        assert_eq!(normpath("Music/./A/../B/c.mp3"), "Music/B/c.mp3");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("Music")).unwrap();
        fs::write(
            root.join("Music/Mix.m3u8"),
            "\u{feff}#EXTM3U\nArtist/Album/01.mp3\n/Music/Artist/Album/02 \u{2013} x.mp3\nmissing.mp3\n",
        )
        .unwrap();
        let ids: HashMap<String, u32> = [
            ("Music/Artist/Album/01.mp3".to_string(), 1000),
            ("Music/artist/album/02 - X.mp3".to_string(), 1001),
        ]
        .into();
        let mut out = Outcome::default();
        let pls = read_playlists(root, &["Playlists".into(), "Music".into()], &ids, &mut out).unwrap();
        assert_eq!(pls, vec![("Mix".to_string(), vec![1000, 1001])]);
        assert!(read_playlists(root, &["Playlists".into()], &ids, &mut out).is_none());
    }

    #[test]
    fn sync_without_database_fails_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let out = sync_db(dir.path(), &Options::default(), &mut |_, _, _| {});
        assert!(!out.ok);
        assert!(out.logs[0].contains("not found"));
    }

    #[test]
    fn end_to_end_on_fixture_ipod() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let guid = "000A27001234ABCD";
        fs::create_dir_all(root.join("iPod_Control/iTunes")).unwrap();
        fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
        fs::write(root.join("iPod_Control/Device/SysInfo"), format!("FirewireGuid: 0x{guid}\n")).unwrap();
        let fwid = hash58::parse_guid(guid).unwrap();
        let signed = hash58::sign(&chunk::tests::template(), &fwid).unwrap();
        fs::write(root.join("iPod_Control/iTunes/iTunesDB"), &signed).unwrap();
        // Unreadable "audio" is reported, not fatal; nothing in the DB.
        fs::create_dir_all(root.join("Music/A/B")).unwrap();
        fs::write(root.join("Music/A/B/01.mp3"), b"not really an mp3").unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.tracks, 0);
        assert!(out.logs.iter().any(|l| l.contains("unreadable")));
        let written = fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap();
        assert!(hash58::verify(&written, &fwid));
        assert!(root.join("iPod_Control/iTunes/iTunesDB.bak").exists());
        assert!(root.join(CACHE_PATH).exists());
        // A DB signed for another iPod is refused.
        let other = hash58::sign(&chunk::tests::template(), &hash58::parse_guid("000A27001234ABCE").unwrap()).unwrap();
        fs::write(root.join("iPod_Control/iTunes/iTunesDB"), other).unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(!out.ok);
    }

    /// `WALKMAN_SYNC_IPOD_ROOT=/Volumes/IPOD cargo test dry_run_on_real_ipod -- --ignored --nocapture`
    /// builds and signs the database for a real iPod without writing it (the tag cache
    /// on the iPod is updated).
    #[test]
    #[ignore]
    fn dry_run_on_real_ipod() {
        let root = std::env::var("WALKMAN_SYNC_IPOD_ROOT").expect("set WALKMAN_SYNC_IPOD_ROOT");
        let firmware = Firmware::resolve("", Path::new(&root));
        let opts = Options { dry_run: true, firmware, ..Default::default() };
        let out = sync_db(Path::new(&root), &opts, &mut |_, _, _| {});
        eprintln!("firmware: {}", firmware.name());
        for line in &out.logs {
            eprintln!("{line}");
        }
        assert!(out.ok);
    }

    /// A PCM WAV file with no tags.
    pub(crate) fn wav(rate: u32, bits: u16, ms: u32) -> Vec<u8> {
        let ch = 2u16;
        let block = ch * bits / 8;
        let data_len = rate * ms / 1000 * block as u32;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data_len).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(ch.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * block as u32).to_le_bytes());
        b.extend(block.to_le_bytes());
        b.extend(bits.to_le_bytes());
        b.extend(b"data");
        b.extend(data_len.to_le_bytes());
        b.resize(b.len() + data_len as usize, 0);
        b
    }

    pub(crate) fn fixture_ipod(root: &Path, guid: &str) -> [u8; 8] {
        fs::create_dir_all(root.join("iPod_Control/iTunes")).unwrap();
        fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
        fs::write(root.join("iPod_Control/Device/SysInfo"), format!("FirewireGuid: 0x{guid}\n")).unwrap();
        let fwid = hash58::parse_guid(guid).unwrap();
        let signed = hash58::sign(&chunk::tests::template(), &fwid).unwrap();
        fs::write(root.join("iPod_Control/iTunes/iTunesDB"), &signed).unwrap();
        fwid
    }

    pub(crate) fn db_track_ids(root: &Path) -> Vec<(u32, String)> {
        let bytes = fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap();
        let db = ITunesDb::from_bytes(&bytes).unwrap();
        db.tracks()
            .iter()
            .map(|m| {
                let loc = m.find(b"mhod").find(|o| o.get_u32(12) == build::LOCATION).unwrap();
                let units: Vec<u16> = loc.body[16..].chunks(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
                (m.get_u32(0x10), String::from_utf16_lossy(&units))
            })
            .collect()
    }

    #[test]
    fn sync_links_tracks_to_album_art() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let album = root.join("Music/Artist/Album");
        fs::create_dir_all(&album).unwrap();
        fs::write(album.join("01 One.wav"), wav(44_100, 16, 200)).unwrap();
        fs::write(album.join("02 Two.wav"), wav(44_100, 16, 200)).unwrap();
        let cover = {
            let img = image::RgbImage::from_pixel(300, 300, image::Rgb([10, 200, 30]));
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };
        fs::write(album.join("cover.png"), &cover).unwrap();
        let mut noop = |_: &str, _: u64, _: u64| {};
        let out = sync_db(root, &Options::default(), &mut noop);
        assert!(out.ok, "{:?}", out.logs);
        let bytes = fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap();
        let db = ITunesDb::from_bytes(&bytes).unwrap();
        let links: Vec<(u32, u32)> = db.tracks().iter().map(|m| (m.get_u32(0x160), m.get_u32(0x80))).collect();
        assert_eq!(links, vec![(0x64, cover.len() as u32); 2], "both tracks share one image");
        let art = fs::read(root.join("iPod_Control/Artwork/ArtworkDB")).unwrap();
        let (s, _) = artwork::dump_artwork_db(&art).unwrap();
        assert_eq!(s.images.len(), 1);
        assert_eq!(s.images[0].0, 0x64);
        let first_dbid: Vec<u64> = db.tracks().iter().map(|m| m.get_u32(0x70) as u64 | (m.get_u32(0x74) as u64) << 32).collect();
        assert!(first_dbid.contains(&s.images[0].1), "image names one of the album's tracks");

        // ipod_artwork: false leaves Artwork/ alone and links nothing
        let opts = Options { artwork: false, ..Default::default() };
        fs::remove_dir_all(root.join("iPod_Control/Artwork")).unwrap();
        assert!(sync_db(root, &opts, &mut noop).ok);
        assert!(!root.join("iPod_Control/Artwork").exists());
        let db = ITunesDb::from_bytes(&fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap()).unwrap();
        assert!(db.tracks().iter().all(|m| m.get_u32(0x160) == 0));
    }

    #[test]
    fn real_audio_sync_keeps_ids_across_moves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fwid = fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/Artist/Album")).unwrap();
        fs::write(root.join("Music/Artist/Album/01 One.wav"), wav(44_100, 16, 200)).unwrap();
        fs::write(root.join("Music/Artist/Album/02 Two.wav"), wav(44_100, 16, 300)).unwrap();
        fs::write(root.join("Music/Artist/Album/03 HiRes.wav"), wav(96_000, 24, 100)).unwrap();
        fs::write(root.join("Music/Mix.m3u8"), "Artist/Album/02 Two.wav\nArtist/Album/01 One.wav\n").unwrap();

        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!((out.tracks, out.added), (2, 3), "{:?}", out.logs);
        assert!(out.logs.iter().any(|l| l.contains("1 .wav")), "hi-res WAV left out on stock: {:?}", out.logs);
        let first = db_track_ids(root);
        assert_eq!(
            first,
            vec![
                (1000, ":Music:Artist:Album:01 One.wav".to_string()),
                (1001, ":Music:Artist:Album:02 Two.wav".to_string()),
            ]
        );
        let bytes = fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap();
        assert!(hash58::verify(&bytes, &fwid));
        let db = ITunesDb::from_bytes(&bytes).unwrap();
        let list = &db.root.children[db.sections()[&2]].children[0];
        assert_eq!(list.children.len(), 2, "master + Mix");

        // Second run: nothing changed, nothing re-read.
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok);
        assert_eq!((out.added, out.updated, out.moved), (0, 0, 0));

        // Move a file: it keeps its track id.
        fs::create_dir_all(root.join("Music/Artist/Other")).unwrap();
        fs::rename(root.join("Music/Artist/Album/02 Two.wav"), root.join("Music/Artist/Other/02 Two.wav")).unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!((out.moved, out.removed), (1, 0), "{:?}", out.logs);
        assert!(db_track_ids(root).contains(&(1001, ":Music:Artist:Other:02 Two.wav".to_string())));

        // RepriseOS firmware includes the hi-res file.
        let opts = Options { firmware: Firmware::RepriseOs, ..Default::default() };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert_eq!(out.tracks, 3, "{:?}", out.logs);
    }

    #[test]
    fn mass_removal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        for i in 0..250u32 {
            cache
                .put(&Row { path: format!("Music/{i}.wav"), id: 1000 + i, dbid: 1 + i as u64, ..Default::default() })
                .unwrap();
        }
        cache.close().unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(!out.ok && out.mass_removal_blocked);
        let opts = Options { allow_mass_removal: true, ..Default::default() };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.removed, 250);
    }
}
