//! Apple iTunesDB for iPods (Classic 6G/6.5G/7G, hash58), so the Apple-side
//! firmware of a Rockbox dual-boot iPod lists the music this app copies.
//!
//! A Rust port of morgenman/RepriseOS-Sync-Tool (`ipodsync`) @ 477c54f, GPL-3.0.
//! This file follows `ipodsync/sync.py` (`sync`, `scan`, `unchanged`, `fits`,
//! `unify_spellings`, `read_playlists`); album art is in `artwork_write`. Not
//! ported yet: videos, Genius, and FAT 8.3 short names.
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
pub mod covers_inbox;
pub mod device;
pub mod hash58;
pub mod otg;
pub mod playcounts;
pub mod ratings;
pub mod remote;
pub mod rockwheel;
pub mod scrobble;
pub mod tagcache;
pub mod tags;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::util::{atomic, clock, ProgressFn};
use build::{apply_tracks, track_from_tags, Rng, Track};
use cache::{Cache, ContentKey, Row};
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
    /// Files the sync just removed on purpose (root-relative, '/'-separated,
    /// lowercase): they do not count towards the mass-removal guard.
    pub expected_removed: std::collections::HashSet<String>,
    /// Write album artwork (ArtworkDB + .ithmb files).
    pub artwork: bool,
    /// Library album folders to take covers from, by root-relative track
    /// path (lowercase), for tracks stored under short names.
    pub cover_dirs: HashMap<String, PathBuf>,
    /// Show plays counted elsewhere (ListenBrainz): each track's play count is
    /// the larger of the device's own and the remote one. Off ignores the
    /// stored remote figures (they are kept).
    pub remote_plays: bool,
    /// Where to refresh remote plays from; None keeps the stored figures.
    pub plays_source: Option<remote::PlaysSource>,
    /// On-The-Go as a like button: its tracks are rated 5 stars and the
    /// On-The-Go lists are cleared. Off keeps On-The-Go, pointed at the new track order.
    pub otg_likes: bool,
    /// The podcast episodes this app put on the iPod.
    pub episodes: Vec<build::Episode>,
    /// On an iPod without a Podcasts menu, list the podcasts iTunes put there
    /// by show too, as this app's are.
    pub all_podcasts_by_show: bool,
    /// List artists by album artist: a track with an album artist shows under
    /// it, and its own artist credit moves into the title ('feat. X').
    pub album_artists: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            folders: vec!["Music".into()],
            firmware: Firmware::Stock,
            guid: None,
            dry_run: false,
            allow_mass_removal: false,
            expected_removed: std::collections::HashSet::new(),
            artwork: true,
            cover_dirs: HashMap::new(),
            remote_plays: false,
            plays_source: None,
            otg_likes: false,
            episodes: Vec::new(),
            all_podcasts_by_show: false,
            album_artists: true,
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
    /// Tracks whose play count comes from ListenBrainz.
    pub remote_tracks: usize,
    /// Plays from `Play Counts` added to the scrobble log.
    pub queued_scrobbles: usize,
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

const SHORT_NAME_CHARS: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Where a file lives inside the iPod's music folder: `F00`..`F49` and a
/// 6-character name, as Finder and iTunes do. RepriseOS skips tracks once
/// their paths grow long (the budget shrinks as the library grows), so music
/// is never stored under its library path. `rel` is the library path (or the
/// old path on the iPod); the same `rel` always gives the same name.
pub fn short_path(rel: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let rel = rel.replace('\\', "/");
    // macOS and SMB shares hand out decomposed names, playlists composed ones
    let key: String = rel
        .trim_matches('/')
        .nfc()
        .collect::<String>()
        .to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    let folder = h % 50;
    let mut n = h / 50;
    let mut name = String::with_capacity(6);
    for _ in 0..6 {
        name.push(SHORT_NAME_CHARS[(n % 36) as usize] as char);
        n /= 36;
    }
    let file = rel.rsplit('/').next().unwrap_or("");
    match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("F{folder:02}/{name}.{}", ext.to_ascii_lowercase())
        }
        _ => format!("F{folder:02}/{name}"),
    }
}

/// A path inside the music folder that is already in the `Fnn/` layout.
/// Whether music in this folder (root-relative, or a full path) is stored
/// under short `Fnn/NAME` paths: only inside `iPod_Control`, which Apple's
/// firmware reads. A RockWheel iPod's `/Music` keeps the library's names.
pub fn uses_short_names(folder: &str) -> bool {
    folder
        .split(['/', '\\'])
        .any(|part| part.eq_ignore_ascii_case(device::CONTROL_DIR))
}

pub fn is_short_layout(rel: &str) -> bool {
    let first = rel
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .as_bytes();
    rel.contains('/')
        && first.len() == 3
        && (first[0] | 0x20) == b'f'
        && first[1].is_ascii_digit()
        && first[2].is_ascii_digit()
}

/// Move every media file in `folder` (root-relative, e.g. "iPod_Control/Music")
/// that is not yet in the `Fnn/` layout to its `short_path`. Files are renamed,
/// never copied or deleted; the iPod cache follows them so they keep their
/// track ids and play counts. Returns (old, new) root-relative paths.
pub fn migrate_to_short_paths(
    root: &Path,
    folder: &str,
    logs: &mut Vec<String>,
) -> Vec<(String, String)> {
    let mut moved = Vec::new();
    let found = scan(root, &[folder.to_string()]);
    let prefix = format!("{}/", folder.trim_matches('/'));
    let mut clashes = 0usize;
    for old in found.keys() {
        let Some(inner) = old.strip_prefix(&prefix) else {
            continue;
        };
        if is_short_layout(inner) {
            continue;
        }
        let new = format!("{prefix}{}", short_path(inner));
        if root.join(&new).exists() {
            clashes += 1;
            continue;
        }
        moved.push((old.clone(), new));
    }
    let moved = relocate(root, moved);
    if !moved.is_empty() {
        logs.push(format!(
            "iPod: moved {} file(s) to short Fnn/ paths",
            moved.len()
        ));
    }
    if clashes > 0 {
        logs.push(format!(
            "iPod: {clashes} file(s) not moved: their short name is taken"
        ));
    }
    moved
}

/// Rename root-relative files `(old, new)`, dropping macOS's `._` sidecar,
/// and move their iPod cache rows along so they keep track ids and play
/// counts. Returns the pairs that moved.
pub fn relocate(root: &Path, pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut moved = Vec::new();
    for (old, new) in pairs {
        let (from, to) = (root.join(&old), root.join(&new));
        if to.exists() || !from.is_file() {
            continue;
        }
        if let Some(dir) = to.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if fs::rename(&from, &to).is_err() {
            continue;
        }
        if let (Some(dir), Some(name)) = (from.parent(), from.file_name()) {
            let side = dir.join(format!("._{}", name.to_string_lossy()));
            if side.is_file() {
                let _ = fs::remove_file(side);
            }
        }
        moved.push((old, new));
    }
    if !moved.is_empty() {
        if let Ok(cache) = Cache::open(&root.join(CACHE_PATH)) {
            if let Ok(mut rows) = cache.rows() {
                for (old, new) in &moved {
                    if let Some(mut row) = rows.remove(old) {
                        let _ = cache.delete(old);
                        row.path = new.clone();
                        let _ = cache.put(&row);
                    }
                }
                let _ = cache.commit();
            }
            let _ = cache.close();
        }
    }
    moved
}

/// Loose key for spotting the same song stored twice under different names.
fn same_song_key(tg: &tags::TagInfo) -> Option<String> {
    let letters = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let artist = if tg.album_artist.is_empty() {
        &tg.artist
    } else {
        &tg.album_artist
    };
    let (a, b, t) = (letters(artist), letters(&tg.album), letters(&tg.title));
    (!t.is_empty() && !b.is_empty()).then(|| format!("{a}\u{1}{b}\u{1}{t}"))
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
            let Ok(rel) = entry.path().strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if let Ok(md) = entry.metadata() {
                found.insert(rel, (md.len(), clock::modified(&md).as_secs() as i64));
            }
        }
    }
    found
}

/// Re-key cached rows whose music folder moved (`Music/A/x.m4a` ->
/// `iPod_Control/Music/A/x.m4a`) when the size matches, so a relocated
/// library keeps its track ids and needs no tag reads.
fn relocate_rows(
    rows: &mut BTreeMap<String, Row>,
    found: &BTreeMap<String, (u64, i64)>,
    folders: &[String],
    cache: &Cache,
) -> usize {
    let tail_of_found = |p: &str| {
        folders.iter().find_map(|f| {
            let f = f.trim_matches('/');
            (p.len() > f.len()
                && p.as_bytes()[f.len()] == b'/'
                && p[..f.len()].eq_ignore_ascii_case(f))
            .then(|| p[f.len() + 1..].to_lowercase())
        })
    };
    let by_tail: HashMap<String, &String> = found
        .keys()
        .filter_map(|p| Some((tail_of_found(p)?, p)))
        .collect();
    let stale: Vec<String> = rows
        .keys()
        .filter(|p| !found.contains_key(*p))
        .cloned()
        .collect();
    let mut moved = 0;
    for old in stale {
        let Some((_, tail)) = old.split_once('/') else {
            continue;
        };
        let Some(new) = by_tail.get(&tail.to_lowercase()) else {
            continue;
        };
        if rows.contains_key(*new) || found[*new].0 != rows[&old].size {
            continue;
        }
        let mut row = rows.remove(&old).unwrap();
        let _ = cache.delete(&old);
        row.path = (*new).clone();
        let _ = cache.put(&row);
        rows.insert(row.path.clone(), row);
        moved += 1;
    }
    moved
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

fn tag_key(text: &str) -> String {
    text.nfkc()
        .collect::<String>()
        .to_lowercase()
        .trim()
        .to_string()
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
                let best = c
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
                    .unwrap()
                    .0;
                (k, best)
            })
            .collect()
    }
    let names = canonical(
        tracks
            .iter()
            .flat_map(|t| [t.artist.clone(), t.album_artist.clone()])
            .map(|v| (tag_key(&v), v))
            .collect(),
    );
    let genres = canonical(
        tracks
            .iter()
            .map(|t| (tag_key(&t.genre), t.genre.clone()))
            .collect(),
    );
    let composers = canonical(
        tracks
            .iter()
            .map(|t| (tag_key(&t.composer), t.composer.clone()))
            .collect(),
    );
    let mut changed = vec![false; tracks.len()];
    let pick = |map: &HashMap<String, String>, v: &str| -> String {
        if v.is_empty() {
            String::new()
        } else {
            map.get(&tag_key(v))
                .cloned()
                .unwrap_or_else(|| v.to_string())
        }
    };
    for (i, t) in tracks.iter_mut().enumerate() {
        let before = (
            t.artist.clone(),
            t.album_artist.clone(),
            t.genre.clone(),
            t.composer.clone(),
        );
        t.artist = pick(&names, &t.artist);
        t.album_artist = pick(&names, &t.album_artist);
        t.genre = pick(&genres, &t.genre);
        t.composer = pick(&composers, &t.composer);
        changed[i] = before
            != (
                t.artist.clone(),
                t.album_artist.clone(),
                t.genre.clone(),
                t.composer.clone(),
            );
    }
    let album_key = |t: &Track| {
        let who = if t.album_artist.is_empty() {
            &t.artist
        } else {
            &t.album_artist
        };
        (tag_key(who), tag_key(&t.album))
    };
    let albums = canonical(
        tracks
            .iter()
            .map(|t| (album_key(t), t.album.clone()))
            .collect(),
    );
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

/// Artists menu by album artist. The firmware lists every distinct artist
/// string, so 'Drake feat. Rihanna' was its own entry beside 'Drake'. A track
/// with an album artist takes it as its artist, and the credit that drops moves
/// into the title so Now Playing still shows it:
///
/// * 'Drake feat. Rihanna' on a Drake album: 'Song (feat. Rihanna)';
/// * 'Drake & Future' / 'Drake, Future' / 'Drake x Future': 'Song (with Future)';
/// * 'Drake vs. Future': 'Song (vs. Future)';
/// * an artist that does not start with the album artist: 'Song [Pharrell Williams]'.
///
/// A title already naming the credit is left as it is. Compilations (flag set,
/// or a 'Various Artists' album artist) keep their track artists. Only the
/// iTunesDB changes: the files keep their tags. Returns the number of tracks changed.
pub fn artists_by_album_artist(tracks: &mut [Track]) -> usize {
    let joiner = regex::Regex::new(
        r"(?i)^[\s,;/&+(\[]*(?:(?:(feat\.?|ft\.?|featuring)|(vs\.?|versus)|(with|and|x))\s+)?",
    )
    .expect("joiner");
    let alnum = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let mut changed = 0;
    for t in tracks.iter_mut() {
        let album_artist = t.album_artist.trim();
        let artist = t.artist.trim();
        let aa = alnum(album_artist);
        if t.compilation || aa.is_empty() || artist.is_empty() || alnum(artist) == aa {
            continue;
        }
        if matches!(aa.as_str(), "variousartists" | "various" | "va") {
            continue;
        }
        // The album artist as a whole-word prefix of the artist, case-insensitive.
        let n = album_artist.chars().count();
        let head: String = artist.chars().take(n).collect();
        let rest: String = artist.chars().skip(n).collect();
        let prefixed =
            tag_key(&head) == tag_key(album_artist) && !rest.starts_with(char::is_alphanumeric);
        let credit = if prefixed {
            let caps = joiner
                .captures(&rest)
                .expect("joiner matches the empty string");
            let name = rest[caps.get(0).map_or(0, |m| m.end())..].trim();
            let name = name.trim_end_matches([')', ']']).trim();
            if name.is_empty() {
                None
            } else if caps.get(1).is_some() {
                Some((name.to_string(), format!("(feat. {name})")))
            } else if caps.get(2).is_some() {
                Some((name.to_string(), format!("(vs. {name})")))
            } else {
                Some((name.to_string(), format!("(with {name})")))
            }
        } else {
            Some((artist.to_string(), format!("[{artist}]")))
        };
        if let Some((name, suffix)) = credit {
            if !alnum(&t.title).contains(&alnum(&name)) {
                t.title = format!("{} {suffix}", t.title.trim_end());
            }
        }
        t.artist = album_artist.to_string();
        changed += 1;
    }
    changed
}

/// Lexically normalise a '/'-separated path ("a/./b/../c" -> "a/c").
pub(crate) fn normpath(p: &str) -> String {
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
    const DASHES: [char; 7] = [
        '\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}',
    ];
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
        let Ok(entries) = fs::read_dir(root.join(folder)) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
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
                    // "/Music/x" from a Rockbox-era playlist: the music may now
                    // live in another indexed folder (iPod_Control/Music).
                    let mut c = vec![abs.to_string()];
                    if let Some((_, rest)) = abs.split_once('/') {
                        c.extend(folders.iter().map(|f| format!("{f}/{rest}")));
                    }
                    c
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
            if let Some(existing) = result
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                existing.1 = members;
            } else {
                result.push((name, members));
            }
        }
    }
    found_any.then_some(result)
}

const REMOTE_SEEN_META: &str = "remote_newest_listen";
/// Unix time of the last iTunesDB this tool wrote.
const LAST_WRITE_META: &str = "last_db_write";

/// Queue `Play Counts` plays as scrobbles for tracks ListenBrainz has plays of
/// (any stored remote figure), minus plays a scrobble log already holds.
fn queue_device_scrobbles(
    root: &Path,
    cache: &Cache,
    plays: &[(Row, u32, i64)],
    out: &mut Outcome,
) {
    let Ok(known) = cache.remote_plays() else {
        return;
    };
    let plays: Vec<scrobble::DevicePlay> = plays
        .iter()
        .filter(|(r, _, _)| known.contains_key(&r.id))
        .map(|(row, plays, last_played)| scrobble::DevicePlay {
            row,
            plays: *plays,
            last_played: *last_played,
        })
        .collect();
    if plays.is_empty() {
        return;
    }
    let since = cache
        .get_meta(LAST_WRITE_META)
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let q = scrobble::queue(&plays, &scrobble::read_logs(root), since);
    if let Err(e) = scrobble::append(&root.join(scrobble::LOG), scrobble::LOG_HEADER, &q.entries) {
        out.log(format!(
            "Play Counts: could not add plays to {}: {e}",
            scrobble::LOG
        ));
        return;
    }
    out.queued_scrobbles = q.entries.len();
    if !q.entries.is_empty() || q.dropped > 0 {
        let mut line = format!(
            "Play Counts: {} plays queued as scrobbles ({} with estimated times; {} already logged)",
            q.entries.len(),
            q.approximate,
            q.already_logged
        );
        if q.dropped > 0 {
            line.push_str(&format!(
                "; {} left out (no room before the last sync)",
                q.dropped
            ));
        }
        out.log(line);
    }
}

/// Refresh the stored remote plays from `opts.plays_source` (not on a dry run)
/// and return them by track id. A failed fetch keeps the stored figures.
fn remote_plays(
    cache: &Cache,
    rows: &BTreeMap<String, Row>,
    opts: &Options,
    out: &mut Outcome,
) -> HashMap<u32, (u32, i64)> {
    let stored = match cache.remote_plays() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("ListenBrainz play counts: cache unreadable ({e})"));
            return HashMap::new();
        }
    };
    let Some(source) = opts.plays_source.as_ref().filter(|_| !opts.dry_run) else {
        return stored;
    };
    let since = cache
        .get_meta(REMOTE_SEEN_META)
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let fetched = match source.fetch(since) {
        Ok(f) => f,
        Err(e) => {
            out.log(format!("ListenBrainz play counts not updated: {e}"));
            return stored;
        }
    };
    let (fresh, report) = remote::match_plays(rows.values(), &fetched, &stored);
    let newest = fetched
        .recent
        .iter()
        .map(|l| l.last_played)
        .max()
        .unwrap_or(0)
        .max(since);
    if cache.set_remote_plays(&fresh).is_err() {
        out.log("ListenBrainz play counts: could not save them in the iPod cache");
    }
    let _ = cache.set_meta(REMOTE_SEEN_META, serde_json::json!(newest));
    let _ = cache.commit();
    if fetched.counts.is_empty() {
        out.log(
            "ListenBrainz play counts: no stats yet (ListenBrainz computes them about once a day)",
        );
    } else {
        out.log(format!(
            "ListenBrainz play counts: {} of {} top recordings matched {} iPod tracks",
            report.matched,
            fetched.counts.len(),
            report.tracks
        ));
    }
    fresh
}

/// Plays and place (ms) of the podcasts on an iPod, by lowercase path relative
/// to its root: what its iTunesDB says, and what was played since.
pub fn podcast_places(root: &Path) -> anyhow::Result<HashMap<String, (u32, u64)>> {
    let itunes = root.join(device::ITUNES_DIR);
    let db = ITunesDb::from_bytes(&fs::read(itunes.join("iTunesDB"))?)?;
    let mut podcasts = build::Podcasts::of(&db);
    match fs::read(itunes.join("Play Counts")) {
        Ok(bytes) => {
            let entries = playcounts::parse(&bytes)?;
            let mhits = db.tracks();
            if entries.len() == mhits.len() {
                for (pc, m) in entries.iter().zip(mhits) {
                    podcasts.played(m.get_u32(0x10), pc);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(podcasts.places())
}

/// How an iPod wants its iTunesDB signed.
enum Seal {
    /// With hash58, for this FireWire GUID.
    Hash58([u8; 8]),
    /// Not at all: its software is older than the signature. What iTunes put
    /// in the fields stays there.
    None,
}

impl Seal {
    /// Err: why the iTunesDB `current` can't be replaced.
    fn of(root: &Path, guid: Option<String>, current: &[u8]) -> Result<Self, String> {
        if device::is_early(root) {
            return Ok(Self::None);
        }
        let Some(guid) = guid.or_else(|| device::detect_guid(root)) else {
            return Err("Could not find the iPod's FireWire GUID (iPod_Control/Device/SysInfo). Set ipod_guid in sync.json (16 hex digits, the iPod's USB serial).".into());
        };
        let fwid = hash58::parse_guid(&guid).map_err(|e| e.to_string())?;
        if !hash58::verify(current, &fwid) {
            return Err(format!(
                "The iTunesDB on the iPod is not signed for GUID {guid}; refusing to continue."
            ));
        }
        Ok(Self::Hash58(fwid))
    }
}

fn saved_guid(cache: &Cache) -> Option<String> {
    let guid = cache.get_meta("guid")?;
    guid.as_str().map(str::to_string)
}

/// Why `sync_db` would refuse this iPod's iTunesDB, to know it before
/// anything is copied. Reads only. None also when there is no iTunesDB.
pub fn refusal(root: &Path, guid: Option<String>) -> Option<String> {
    let current = fs::read(root.join(device::ITUNES_DIR).join("iTunesDB")).ok()?;
    let cache = root.join(CACHE_PATH);
    let guid = guid.or_else(|| {
        let cache = cache.is_file().then(|| Cache::open(&cache).ok())??;
        let guid = saved_guid(&cache);
        let _ = cache.close();
        guid
    });
    Seal::of(root, guid, &current).err()
}

/// Index the music on a mounted iPod and write its iTunesDB.
pub fn sync_db(root: &Path, opts: &Options, progress: ProgressFn) -> Outcome {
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
    let current = match fs::read(&db_path) {
        Ok(b) => b,
        Err(e) => return out.fail(format!("read {}: {e}", db_path.display())),
    };
    let guid = opts.guid.clone().or_else(|| saved_guid(&cache));
    let seal = match Seal::of(root, guid, &current) {
        Ok(seal) => seal,
        Err(why) => return out.fail(why),
    };
    if let Seal::Hash58(fwid) = &seal {
        let guid = hex::encode_upper(fwid);
        let _ = cache.set_meta("guid", serde_json::json!(guid));
    }
    let early = matches!(seal, Seal::None);
    let mut template = match ITunesDb::from_bytes(&current) {
        Ok(db) => db,
        Err(e) => return out.fail(format!("iTunesDB: {e}")),
    };
    let mut rows = match cache.rows() {
        Ok(r) => r,
        Err(e) => return out.fail(format!("iPod cache: {e}")),
    };

    // podcasts are carried over, never read as songs
    let mut podcasts = build::Podcasts::of(&template);
    let podcast_ids: HashSet<u32> = podcasts.mhits.iter().map(|m| m.get_u32(0x10)).collect();
    podcasts
        .mhits
        .retain(|m| root.join(build::location_of(m)).is_file());
    let mut podcast_files: HashSet<String> = podcasts
        .mhits
        .iter()
        .map(|m| build::location_of(m).to_lowercase())
        .collect();
    let new_episodes: Vec<&build::Episode> = opts
        .episodes
        .iter()
        .filter(|e| root.join(&e.path).is_file())
        .filter(|e| podcast_files.insert(e.path.to_lowercase()))
        .collect();
    if !podcast_files.is_empty() {
        let known: Vec<String> = rows
            .keys()
            .filter(|p| podcast_files.contains(&p.to_lowercase()))
            .cloned()
            .collect();
        for p in known {
            rows.remove(&p);
            let _ = cache.delete(&p);
        }
    }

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
                    let by_id: HashMap<u32, String> =
                        rows.values().map(|r| (r.id, r.path.clone())).collect();
                    let mut device_plays: Vec<(Row, u32, i64)> = Vec::new();
                    for (pc, id) in entries.iter().zip(ids) {
                        // one just removed is no song either
                        if podcasts.played(id, pc) || podcast_ids.contains(&id) {
                            continue;
                        }
                        let Some(row) = by_id.get(&id).and_then(|p| rows.get_mut(p)) else {
                            continue;
                        };
                        if pc.plays > 0 {
                            device_plays.push((row.clone(), pc.plays, pc.last_played));
                        }
                        if pc.plays > 0
                            || pc.skips > 0
                            || pc.rating.is_some_and(|r| r != row.rating)
                        {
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
                    if opts.remote_plays {
                        queue_device_scrobbles(root, &cache, &device_plays, &mut out);
                    }
                }
            }
        }
    }

    // 1b. ratings the likes sync queued; after the merge, so Play Counts cannot undo them
    if !opts.dry_run {
        match ratings::apply_intents(&cache, &mut rows) {
            Ok(0) => {}
            Ok(n) => out.log(format!("Likes: {n} star rating(s) updated")),
            Err(e) => out.log(format!("Likes: queued ratings not applied: {e}")),
        }
    }

    // 1c. On-The-Go lists point at positions in the iTunesDB being replaced
    let old_ids: Vec<u32> = template.tracks().iter().map(|m| m.get_u32(0x10)).collect();
    let otg_files = otg::read(&itunes, &old_ids);
    if opts.otg_likes && !opts.dry_run && !otg_files.is_empty() {
        let by_id: HashMap<u32, String> = rows.values().map(|r| (r.id, r.path.clone())).collect();
        let mut rated = 0;
        for id in otg_files.iter().flat_map(|f| f.ids()) {
            let Some(row) = by_id.get(&id).and_then(|p| rows.get_mut(p)) else {
                continue;
            };
            if row.rating < ratings::LIKED {
                row.rating = ratings::LIKED;
                let _ = cache.put(row);
                rated += 1;
            }
        }
        out.log(format!(
            "On-The-Go: {rated} track(s) rated 5 stars (liked); On-The-Go will be cleared"
        ));
    }

    // 2. scan the disk and work out what changed
    progress("iPod: scanning", 0, 0);
    let mut found = scan(root, &opts.folders);
    found.retain(|p, _| !podcast_files.contains(&p.to_lowercase()));
    out.moved += relocate_rows(&mut rows, &found, &opts.folders, &cache);
    let todo: Vec<String> = found
        .iter()
        .filter(|(p, (s, m))| rows.get(*p).is_none_or(|r| !unchanged(r, *s, *m)))
        .map(|(p, _)| p.clone())
        .collect();
    out.log(format!(
        "iPod: {} files, {} new or changed",
        found.len(),
        todo.len()
    ));
    let mut results: HashMap<String, (Option<tags::TagInfo>, Option<String>)> = HashMap::new();
    for (n, p) in todo.iter().enumerate() {
        progress(
            &format!("iPod: reading tags {p}"),
            n as u64,
            todo.len() as u64,
        );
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
    // Files the sync removed on purpose (a narrower selection) are expected.
    let unexpected = gone
        .keys()
        .filter(|p| {
            !opts
                .expected_removed
                .contains(&p.replace('\\', "/").to_lowercase())
        })
        .count();
    if unexpected > 200usize.max(rows.len() / 10) && !opts.allow_mass_removal {
        out.mass_removal_blocked = true;
        let _ = cache.close();
        return out.fail(format!(
            "{} of {} known iPod tracks are missing; refusing to remove them (was the iPod unplugged?).",
            unexpected,
            rows.len()
        ));
    }
    let mut moved_from: HashMap<ContentKey, String> = gone
        .values()
        .filter(|r| r.tags.is_some())
        .map(|r| (r.content_key(), r.path.clone()))
        .collect();
    let meta_next = cache
        .get_meta("next_id")
        .and_then(|v| v.as_u64())
        .unwrap_or(1000) as u32;
    let mut next_id = rows
        .values()
        .map(|r| r.id)
        .max()
        .unwrap_or(0)
        .max(meta_next.saturating_sub(1))
        + 1;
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
                let probe = Row {
                    size,
                    tags: t.clone(),
                    ..Default::default()
                };
                let src = if t.is_some() {
                    moved_from.remove(&probe.content_key())
                } else {
                    None
                };
                match src.and_then(|path| gone.remove(&path)) {
                    Some(old) => {
                        let _ = cache.delete(&old.path);
                        rows.remove(&old.path);
                        out.moved += 1;
                        old
                    }
                    None => {
                        out.added += 1;
                        let row = Row {
                            id: next_id,
                            dbid: rng.id63(),
                            added: clock::secs(),
                            ..Default::default()
                        };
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

    // 3b. plays counted elsewhere (ListenBrainz), matched now that tags are current
    let remote = if opts.remote_plays {
        remote_plays(&cache, &rows, opts, &mut out)
    } else {
        HashMap::new()
    };
    out.remote_tracks = remote.values().filter(|v| v.0 > 0).count();

    // 4. build the track list
    let mut tracks: Vec<Track> = Vec::new();
    let mut skipped_fmt: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut too_long: Vec<String> = Vec::new();
    let mut included: HashMap<String, u32> = HashMap::new();
    // the same song under two names (copied by two tools) is listed once: the
    // copy with the oldest track id; playlists naming the other still find it
    let mut keep_copy: HashMap<String, (u32, String)> = HashMap::new();
    for p in found.keys() {
        let r = &rows[p];
        if let Some(key) = r
            .tags
            .as_ref()
            .filter(|tg| tags::playable(&tags::ext_of(p), tg, opts.firmware))
            .and_then(same_song_key)
        {
            let e = keep_copy.entry(key).or_insert((r.id, p.clone()));
            if r.id < e.0 {
                *e = (r.id, p.clone());
            }
        }
    }
    let mut aliases: Vec<(String, String)> = Vec::new();
    for p in found.keys() {
        let r = &rows[p];
        if let Some((_, kept)) = r
            .tags
            .as_ref()
            .and_then(same_song_key)
            .and_then(|k| keep_copy.get(&k))
        {
            if kept != p && fits(kept) {
                aliases.push((p.clone(), kept.clone()));
                continue;
            }
        }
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
        let (remote_count, remote_last) = remote.get(&r.id).copied().unwrap_or_default();
        t.playcount = r.playcount.max(remote_count);
        t.skipcount = r.skipcount;
        t.rating = r.rating;
        t.last_played = r.last_played.max(remote_last);
        t.last_skipped = r.last_skipped;
        t.bookmark_ms = r.bookmark;
        if matches!(opts.firmware, Firmware::Stock | Firmware::Rockbox) {
            t.stream_rate = 0;
            t.stream_channels = 0;
        }
        included.insert(p.clone(), r.id);
        tracks.push(t);
    }
    for (p, kept) in &aliases {
        if let Some(id) = included.get(kept).copied() {
            included.insert(p.clone(), id);
        }
    }
    if !aliases.is_empty() {
        out.log(format!(
            "  {} duplicate track(s) hidden: same song stored twice",
            aliases.len()
        ));
    }
    let by_album_artist = if opts.album_artists {
        artists_by_album_artist(&mut tracks)
    } else {
        0
    };
    let respelled = unify_spellings(&mut tracks);
    let mut pl_folders = vec![PLAYLISTS.to_string()];
    pl_folders.extend(opts.folders.iter().cloned());
    let playlists = read_playlists(root, &pl_folders, &included, &mut out);

    let id_0x24 = template.root.header.get(0x24..0x2C).unwrap_or(&[0; 8]);
    let mut episodes_added = 0;
    for e in new_episodes {
        let file = root.join(&e.path);
        let read = tags::read(&file).and_then(|t| Ok((t, fs::metadata(&file)?)));
        match read {
            Ok((t, _)) if !tags::playable(&tags::ext_of(&e.path), &t, opts.firmware) => {
                out.log(format!(
                    "  podcast left out, {} can't play it: {}",
                    opts.firmware.label(),
                    e.title
                ));
            }
            Ok((t, md)) => {
                let mut track = e.track(&t, md.len(), clock::modified(&md).as_secs() as i64);
                track.dbid = rng.id63();
                track.added = clock::secs();
                podcasts.add(&track, id_0x24);
                episodes_added += 1;
            }
            Err(err) => out.log(format!(
                "  podcast left out, unreadable: {}: {err}",
                e.title
            )),
        }
    }

    let last_id = tracks.iter().map(|t| t.id).max().unwrap_or(0);
    if early {
        let mine = opts.episodes.iter().map(|e| e.path.to_lowercase());
        podcasts.by_show(&mine.collect(), opts.all_podcasts_by_show);
        podcasts.date_by_file(|path| tags::release_time(&root.join(path)));
    }
    podcasts.number_from(last_id.max(999) + 1);

    // album art: .ithmb data is appended (and synced) here; the ArtworkDB is
    // written just before the iTunesDB, so a link never points at a missing image
    let mut artwork_db: Option<Vec<u8>> = None;
    if opts.artwork && !early {
        let dbids: HashMap<u32, u64> = tracks.iter().map(|t| (t.id, t.dbid)).collect();
        let listed: HashMap<u32, &String> = included
            .iter()
            .filter(|(p, id)| rows.get(*p).is_some_and(|r| r.id == **id))
            .map(|(p, id)| (*id, p))
            .collect();
        let mut art_tracks: Vec<artwork_write::ArtTrack> = listed
            .iter()
            .filter_map(|(id, p)| {
                let mut a = artwork_write::ArtTrack::new(*id, *dbids.get(id)?, p);
                let inner = opts
                    .folders
                    .iter()
                    .find_map(|f| p.strip_prefix(&format!("{f}/")));
                if inner.is_some_and(is_short_layout) {
                    // many albums share an Fnn folder: group by album tags
                    if let Some(tg) = &rows[*p].tags {
                        let artist = if tg.album_artist.is_empty() {
                            &tg.artist
                        } else {
                            &tg.album_artist
                        };
                        a.group = format!(
                            "album:{}|{}",
                            artist.to_lowercase(),
                            tg.album.to_lowercase()
                        );
                    }
                    a.cover_dir = opts.cover_dirs.get(&p.to_lowercase()).cloned();
                }
                Some(a)
            })
            .collect();
        let covers: HashMap<String, &PathBuf> = opts
            .episodes
            .iter()
            .filter_map(|e| Some((e.show.to_lowercase(), e.cover_dir.as_ref()?)))
            .collect();
        art_tracks.extend(podcasts.mhits.iter().map(|m| {
            let dbid = u64::from(m.get_u32(0x74)) << 32 | u64::from(m.get_u32(0x70));
            let path = build::location_of(m);
            let mut a = artwork_write::ArtTrack::new(m.get_u32(0x10), dbid, &path);
            let show = build::Podcasts::show_of(m).to_lowercase();
            a.cover_dir = covers.get(&show).map(|dir| dir.to_path_buf());
            a.group = format!("podcast:{show}");
            a
        }));
        match artwork_write::build(root, &art_tracks, cache.conn(), !opts.dry_run, progress) {
            Ok(art) => {
                for t in tracks.iter_mut() {
                    if let Some((id, size)) = art.links.get(&t.id) {
                        t.art_id = *id;
                        t.art_size = *size;
                    }
                }
                for m in &mut podcasts.mhits {
                    let link = art.links.get(&m.get_u32(0x10)).copied();
                    build::Podcasts::set_art(m, link);
                }
                out.logs.extend(art.logs);
                for d in art.without_art.iter().take(20) {
                    out.log(format!("    no art: {d}"));
                }
                if art.without_art.len() > 20 {
                    out.log(format!(
                        "    ... and {} more albums without art",
                        art.without_art.len() - 20
                    ));
                }
                artwork_db = art.artwork_db;
            }
            Err(e) => out.log(format!("  artwork skipped: {e}")),
        }
        let _ = cache.commit();
    }

    progress("iPod: building iTunesDB", 0, 0);
    let tracks = match apply_tracks(
        &mut template,
        tracks,
        &mut rng,
        playlists.as_deref(),
        &podcasts,
        early,
    ) {
        Ok(t) => t,
        Err(e) => return out.fail(format!("iTunesDB build: {e}")),
    };
    if early && opts.all_podcasts_by_show {
        for name in podcasts.drop_repeats(&mut template) {
            out.log(format!(
                "  playlist \"{name}\" removed: the show's own playlist has the same episodes"
            ));
        }
    }
    let bytes = template.to_bytes();
    let signed = match &seal {
        Seal::Hash58(fwid) => match hash58::sign(&bytes, fwid) {
            Ok(s) => s,
            Err(e) => return out.fail(format!("iTunesDB sign: {e}")),
        },
        Seal::None => bytes,
    };
    let sealed = match &seal {
        Seal::Hash58(fwid) => hash58::verify(&signed, fwid),
        Seal::None => true,
    };
    let round_trip = ITunesDb::from_bytes(&signed).map(|mut db| db.to_bytes() == signed);
    if !matches!(round_trip, Ok(true)) || !sealed {
        return out.fail("internal error: the new iTunesDB does not round-trip; nothing written");
    }
    out.tracks = tracks.len();

    // 5. report and write
    out.log(format!(
        "iPod database: {} tracks (added {}, moved {}, re-read {}, removed {}; play stats merged for {})",
        out.tracks, out.added, out.moved, out.updated, out.removed, out.merged_plays
    ));
    if !podcasts.mhits.is_empty() {
        out.log(format!(
            "  {} podcast episode(s), {episodes_added} new",
            podcasts.mhits.len()
        ));
    }
    if by_album_artist > 0 {
        out.log(format!(
            "  {by_album_artist} tracks listed under their album artist (credit moved into the title)"
        ));
    }
    if respelled > 0 {
        out.log(format!(
            "  {respelled} tracks use another spelling of their artist, album or genre (names that differ only in case)"
        ));
    }
    if !skipped_fmt.is_empty() {
        let list: Vec<String> = skipped_fmt
            .iter()
            .map(|(e, n)| format!("{n} {e}"))
            .collect();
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
        out.log(format!(
            "  ... and {} more unreadable files",
            errors.len() - 20
        ));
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
        return out.fail(format!(
            "{} is no longer mounted; nothing written",
            root.display()
        ));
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
    if let Err(e) = atomic::write(&db_path, &signed) {
        return out.fail(format!("write {}: {e}", db_path.display()));
    }
    if pc_path.exists() {
        let _ = fs::remove_file(&pc_path); // merged above; the device starts a fresh one
    }
    if opts.otg_likes {
        for f in &otg_files {
            let _ = fs::remove_file(&f.path);
        }
    } else if !otg_files.is_empty() {
        let new_ids: Vec<u32> = ITunesDb::from_bytes(&signed)
            .map(|db| db.tracks().iter().map(|m| m.get_u32(0x10)).collect())
            .unwrap_or_default();
        for f in &otg_files {
            if let Err(e) = atomic::write(&f.path, &f.remapped(&new_ids, |id| podcasts.id_now(id)))
            {
                out.log(format!(
                    "On-The-Go: could not update {}: {e}",
                    f.path.display()
                ));
            }
        }
    }
    // the next Play Counts only holds plays after this write
    let _ = cache.set_meta(LAST_WRITE_META, serde_json::json!(clock::secs()));
    let _ = fs::remove_file(root.join(scrobble::SENT_LOG));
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
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_same_song_is_told_by_letters_alone() {
        let song = |artist: &str, title: &str| tags::TagInfo {
            artist: artist.into(),
            album: "Live!".into(),
            title: title.into(),
            ..Default::default()
        };
        let key = same_song_key(&song("AC/DC", "T.N.T."));
        assert!(key.is_some());
        assert_eq!(key, same_song_key(&song("ac dc", "TNT")));
        assert_ne!(key, same_song_key(&song("AC/DC", "TNT 2")));
        assert_eq!(same_song_key(&song("AC/DC", "...")), None);
    }

    #[test]
    fn fat_mtime_tolerance() {
        let row = Row {
            size: 10,
            mtime: 1_000_000,
            ..Default::default()
        };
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
        let mk = |artist: &str, album: &str| Track {
            artist: artist.into(),
            album: album.into(),
            ..Default::default()
        };
        let mut ts = vec![
            mk("System of a Down", "Toxicity"),
            mk("System of a Down", "Toxicity"),
            mk("System Of A Down", "toxicity"),
        ];
        assert_eq!(unify_spellings(&mut ts), 1);
        assert!(ts
            .iter()
            .all(|t| t.artist == "System of a Down" && t.album == "Toxicity"));
    }

    #[test]
    fn artists_follow_album_artist() {
        let t = |title: &str, artist: &str, album_artist: &str| Track {
            title: title.into(),
            artist: artist.into(),
            album_artist: album_artist.into(),
            ..Default::default()
        };
        let mut ts = vec![
            t("One", "Drake feat. Rihanna", "Drake"),
            t("Two", "drake ft Future", "Drake"),
            t("Three", "Drake & Future", "Drake"),
            t("Four", "Drake x Future", "Drake"),
            t("Five", "Drake vs. Future", "Drake"),
            t("Six", "Drake (featuring Rihanna)", "Drake"),
            t("Seven (feat. Rihanna)", "Drake feat. Rihanna", "Drake"),
            t("Eight", "Pharrell Williams", "Daft Punk"),
            t("Nine", "Drake Xzibit", "Drake"),
            t("Ten", "Drake", "Drake"),
            t("Eleven", "Solo", ""),
            t("Twelve", "Someone", "Various Artists"),
            t("Thirteen", "DRAKE", "Drake"),
            Track {
                compilation: true,
                ..t("Fourteen", "Someone", "Mixtape DJ")
            },
        ];
        assert_eq!(artists_by_album_artist(&mut ts), 9);
        let got: Vec<(&str, &str)> = ts
            .iter()
            .map(|t| (t.title.as_str(), t.artist.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("One (feat. Rihanna)", "Drake"),
                ("Two (feat. Future)", "Drake"),
                ("Three (with Future)", "Drake"),
                ("Four (with Future)", "Drake"),
                ("Five (vs. Future)", "Drake"),
                ("Six (feat. Rihanna)", "Drake"),
                ("Seven (feat. Rihanna)", "Drake"),
                ("Eight [Pharrell Williams]", "Daft Punk"),
                ("Nine (with Xzibit)", "Drake"),
                ("Ten", "Drake"),
                ("Eleven", "Solo"),
                ("Twelve", "Someone"),
                ("Thirteen", "DRAKE"),
                ("Fourteen", "Someone"),
            ]
        );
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
        let pls =
            read_playlists(root, &["Playlists".into(), "Music".into()], &ids, &mut out).unwrap();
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
        fs::write(
            root.join("iPod_Control/Device/SysInfo"),
            format!("FirewireGuid: 0x{guid}\n"),
        )
        .unwrap();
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
        let other = hash58::sign(
            &chunk::tests::template(),
            &hash58::parse_guid("000A27001234ABCE").unwrap(),
        )
        .unwrap();
        fs::write(root.join("iPod_Control/iTunes/iTunesDB"), other).unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(!out.ok);
    }

    #[test]
    fn listenbrainz_counts_show_as_the_larger_play_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/A")).unwrap();
        fs::write(root.join("Music/A/01.wav"), wav(44_100, 16, 200)).unwrap();
        fs::write(root.join("Music/A/02.wav"), wav(44_100, 16, 300)).unwrap();
        assert!(sync_db(root, &Options::default(), &mut |_, _, _| {}).ok);
        // the WAVs carry no tags: give the cached rows some, and a device tally
        {
            let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
            for (i, mut row) in cache.rows().unwrap().into_values().enumerate() {
                let t = row.tags.get_or_insert_with(Default::default);
                t.artist = "Queen".into();
                t.title = format!("Song {i}");
                t.album = "Opera".into();
                row.playcount = 9;
                cache.put(&row).unwrap();
            }
            cache.close().unwrap();
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let source = remote::PlaysSource::new(move |since| {
            seen.lock().unwrap().push(since);
            let play = |title: &str, plays, last| remote::RemotePlay {
                artist: "Queen".into(),
                title: title.into(),
                album: "Opera".into(),
                plays,
                last_played: last,
            };
            Ok(remote::RemotePlays {
                counts: vec![play("Song 0", 25, 0), play("Song 1", 4, 0)],
                recent: vec![play("Song 0", 0, 1_700_000_000)],
            })
        });
        let opts = Options {
            remote_plays: true,
            plays_source: Some(source.clone()),
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.remote_tracks, 2);
        assert!(
            out.logs
                .iter()
                .any(|l| l.contains("2 of 2 top recordings matched 2 iPod tracks")),
            "{:?}",
            out.logs
        );
        let counts = |root: &Path| -> Vec<u32> {
            let db =
                ITunesDb::from_bytes(&fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap())
                    .unwrap();
            let mut v: Vec<u32> = db.tracks().iter().map(|m| m.get_u32(0x50)).collect();
            v.sort();
            v
        };
        // Song 0: ListenBrainz 25 > device 9; Song 1: device 9 > ListenBrainz 4
        assert_eq!(counts(root), vec![9, 25]);

        // the next pull starts after the newest listen seen; switched off, the
        // device's own tally is shown again
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        assert_eq!(*calls.lock().unwrap(), vec![0, 1_700_000_000]);
        assert!(sync_db(root, &Options::default(), &mut |_, _, _| {}).ok);
        assert_eq!(counts(root), vec![9, 9]);

        // a failed fetch keeps the stored counts
        let failing = remote::PlaysSource::new(|_| Err("offline".into()));
        let opts = Options {
            remote_plays: true,
            plays_source: Some(failing),
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(
            out.logs.iter().any(|l| l.contains("not updated: offline")),
            "{:?}",
            out.logs
        );
        assert_eq!(counts(root), vec![9, 25]);
    }

    /// Puts a podcast in the iTunesDB as Finder does: an episode of media type
    /// 4 in F01, out of the master playlist, in a Podcasts playlist of its own
    /// with a heading. A second episode's file is gone.
    pub(crate) fn add_finder_podcast(root: &Path, fwid: &[u8; 8]) {
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        let mut db = ITunesDb::from_bytes(&fs::read(&path).unwrap()).unwrap();
        let taken = db.tracks().iter().map(|m| m.get_u32(0x10)).min();
        let first = taken.unwrap_or(1000);
        let mhits: Vec<chunk::Chunk> = ["AAAA", "GONE"]
            .iter()
            .zip(first..)
            .map(|(name, id)| {
                let t = Track {
                    location: format!("iPod_Control/Music/F01/{name}.mp3"),
                    title: format!("Episode {name}"),
                    album: "The Tide".into(),
                    artist: "Dara Finch".into(),
                    filetype: *b"MP3 ",
                    size: 5,
                    id,
                    dbid: 77,
                    ..Default::default()
                };
                let mut m = build::mhit(&t, &[0; 8]);
                m.set_u32(0xD0, 4);
                m.header[0xA6] = 1;
                m.header[0xB2] = 2;
                m
            })
            .collect();
        let list = db.section_list(1).unwrap();
        list.children.extend(mhits);
        for section in [2, 3] {
            let list = db.section_list(section).unwrap();
            let mut pl = list.children[0].clone();
            pl.children.retain(|c| c.is(b"mhod"));
            pl.header[0x14] = 0;
            pl.header[0x2A] = 1;
            let mut heading = build::mhip(0, 0);
            heading.set_u32(0x10, 256);
            heading.set_u32(0x14, 500);
            let mut empty = heading.clone();
            empty.set_u32(0x14, 501);
            let mut one = build::mhip(first, 1);
            one.set_u32(0x20, 500);
            let mut gone = build::mhip(first + 1, 2);
            gone.set_u32(0x20, 501);
            pl.children.extend([heading, one, empty, gone]);
            list.children.push(pl);
        }
        fs::write(&path, hash58::sign(&db.to_bytes(), fwid).unwrap()).unwrap();
        fs::create_dir_all(root.join("iPod_Control/Music/F01")).unwrap();
        fs::write(root.join("iPod_Control/Music/F01/AAAA.mp3"), b"audio").unwrap();
    }

    #[test]
    fn finders_podcasts_stay_podcasts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fwid = fixture_ipod(root, "000A27001234ABCD");
        let music = root.join("iPod_Control/Music/F00");
        fs::create_dir_all(&music).unwrap();
        for n in 1..=2 {
            fs::write(music.join(format!("0{n}.wav")), wav(44_100, 16, 100 * n)).unwrap();
        }
        let opts = Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        };
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        // its id is one of the songs' too
        add_finder_podcast(root, &fwid);

        // played part way since: Play Counts go by position
        let mut pc = vec![0u8; 96];
        pc[0..4].copy_from_slice(b"mhdp");
        for (at, v) in [(4, 96u32), (8, 28), (12, 4)] {
            chunk::put_u32(&mut pc, at, v);
        }
        for plays in [0u32, 0, 1, 0] {
            let mut e = vec![0u8; 28];
            chunk::put_u32(&mut e, 0, plays);
            chunk::put_u32(&mut e, 8, plays * 61_000);
            pc.extend(e);
        }
        fs::write(root.join("iPod_Control/iTunes/Play Counts"), &pc).unwrap();

        // with and without playlists of this app's, and again
        for round in 0..3 {
            if round == 1 {
                fs::create_dir_all(root.join(PLAYLISTS)).unwrap();
                fs::write(
                    root.join(PLAYLISTS).join("Mix.m3u8"),
                    "../iPod_Control/Music/F00/01.wav\n",
                )
                .unwrap();
            }
            let out = sync_db(root, &opts, &mut |_, _, _| {});
            assert!(out.ok, "{:?}", out.logs);
            assert_eq!(out.tracks, 2, "songs only");
            let bytes = fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap();
            assert!(hash58::verify(&bytes, &fwid));
            let mut db = ITunesDb::from_bytes(&bytes).unwrap();
            let tracks = db.tracks();
            let types: Vec<u32> = tracks.iter().map(|m| m.get_u32(0xD0)).collect();
            assert_eq!(types, [1, 1, 4], "round {round}");
            let m = tracks[2];
            let id = m.get_u32(0x10);
            assert_eq!((m.get_u32(0x50), m.get_u32(0x6C)), (1, 61_000));
            assert_eq!((m.header[0xA6], m.header[0xB2]), (1, 1));
            assert_eq!(build::location_of(m), "iPod_Control/Music/F01/AAAA.mp3");
            for section in [2, 3] {
                let list = db.section_list(section).unwrap();
                let items = |pl: &chunk::Chunk| -> Vec<(u32, u32)> {
                    pl.find(b"mhip")
                        .map(|c| (c.get_u32(0x10), c.get_u32(0x18)))
                        .collect()
                };
                assert_eq!(items(&list.children[0]).len(), 2);
                assert!(items(&list.children[0]).iter().all(|i| i.1 != id));
                assert_eq!(items(list.children.last().unwrap()), [(256, 0), (0, id)]);
                assert_eq!(list.children.len(), if round == 0 { 2 } else { 3 });
            }
        }
        assert!(root.join("iPod_Control/Music/F01/AAAA.mp3").is_file());
    }

    /// Makes `add_finder_podcast`'s look as iTunes 12 writes them: in the
    /// master playlist too, listed as podcasts in section 3 only, and in a
    /// playlist the user made.
    fn as_itunes_12(root: &Path, resign: Option<&[u8; 8]>) {
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        let mut db = ITunesDb::from_bytes(&fs::read(&path).unwrap()).unwrap();
        let first = db.tracks()[2].get_u32(0x10);
        for section in [2, 3] {
            let list = db.section_list(section).unwrap();
            let mut mine = list.children[0].clone();
            mine.header[0x14] = 0;
            mine.children = vec![build::string_mhod(build::TITLE, "My shows")];
            for (at, id) in [first, first + 1].into_iter().enumerate() {
                list.children[0]
                    .children
                    .push(build::mhip(id, 2 + at as u32));
                mine.children.push(build::mhip(id, at as u32));
            }
            if section == 2 {
                list.children.pop();
            }
            list.children.push(mine);
        }
        let bytes = db.to_bytes();
        let bytes = resign.map_or(bytes.clone(), |g| hash58::sign(&bytes, g).unwrap());
        fs::write(&path, bytes).unwrap();
    }

    /// Gives podcasts ids no song has, as in a database iTunes wrote.
    fn apart_from_songs(root: &Path, fwid: &[u8; 8]) {
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        let mut db = ITunesDb::from_bytes(&fs::read(&path).unwrap()).unwrap();
        let old = db.tracks()[2].get_u32(0x10);
        let list = db.section_list(1).unwrap();
        for m in list.children[2..].iter_mut() {
            let id = m.get_u32(0x10);
            m.set_u32(0x10, id + 1000);
        }
        for section in [2, 3] {
            let podcasts = db.section_list(section).unwrap().children.last_mut();
            for item in podcasts.unwrap().children.iter_mut() {
                if item.is(b"mhip") && item.get_u32(0x18) >= old {
                    let id = item.get_u32(0x18);
                    item.set_u32(0x18, id + 1000);
                }
            }
        }
        fs::write(&path, hash58::sign(&db.to_bytes(), fwid).unwrap()).unwrap();
    }

    fn location_at(root: &Path, n: usize) -> String {
        db_track_ids(root).swap_remove(n).1
    }

    fn two_songs(root: &Path) -> Options {
        let music = root.join("iPod_Control/Music/F00");
        fs::create_dir_all(&music).unwrap();
        for n in 1..=2 {
            fs::write(music.join(format!("0{n}.wav")), wav(44_100, 16, 100 * n)).unwrap();
        }
        Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        }
    }

    #[test]
    fn itunes_podcasts_stay_in_the_master_playlist_and_playlists() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fwid = fixture_ipod(root, "000A27001234ABCD");
        let opts = two_songs(root);
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        add_finder_podcast(root, &fwid);
        apart_from_songs(root, &fwid);
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        as_itunes_12(root, Some(&fwid));

        // with and without playlists of this app's, and again
        for round in 0..3 {
            if round == 1 {
                fs::create_dir_all(root.join(PLAYLISTS)).unwrap();
                fs::write(
                    root.join(PLAYLISTS).join("Mix.m3u8"),
                    "../iPod_Control/Music/F00/01.wav\n",
                )
                .unwrap();
            }
            // On-The-Go holds the episode that stays, and the one that is gone
            let otg = if round == 0 {
                vec![2, 3, 0]
            } else {
                vec![2, 0]
            };
            let otg_path = root.join("iPod_Control/iTunes/OTGPlaylistInfo");
            fs::write(&otg_path, otg::tests::otg_file(&otg)).unwrap();
            let old = location_at(root, 2);
            let out = sync_db(root, &opts, &mut |_, _, _| {});
            assert!(out.ok, "{:?}", out.logs);
            assert_eq!(location_at(root, 2), old);
            let order: Vec<u32> = db_track_ids(root).into_iter().map(|(id, _)| id).collect();
            assert_eq!(otg_ids(root), [order[2], order[0]], "round {round}");
            let mut db = ITunesDb::from_bytes(&fs::read(&path).unwrap()).unwrap();
            let ids: Vec<u32> = db.tracks().iter().map(|m| m.get_u32(0x10)).collect();
            assert_eq!(ids.len(), 3, "the one whose file is gone is not");
            for section in [2, 3] {
                let list = db.section_list(section).unwrap();
                let items = |pl: &chunk::Chunk| -> Vec<u32> {
                    pl.find(b"mhip").map(|c| c.get_u32(0x18)).collect()
                };
                assert_eq!(items(&list.children[0]), ids, "round {round}");
                // each sort index has every one of them once
                let indexes: Vec<_> = list.children[0]
                    .find(b"mhod")
                    .filter(|c| c.get_u32(12) == 52)
                    .collect();
                assert_eq!(indexes.len(), 10);
                for index in indexes {
                    let mut at: Vec<u32> = index.body[48..]
                        .chunks(4)
                        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                        .collect();
                    at.sort_unstable();
                    assert_eq!(at, [0, 1, 2]);
                }
                let mine: Vec<_> = list
                    .children
                    .iter()
                    .filter(|p| p.header[0x14] == 0 && items(p) == [ids[2]])
                    .collect();
                assert_eq!(mine.len(), 1, "round {round}, section {section}");
                let podcasts = |p: &&chunk::Chunk| p.header[0x2A] == 1;
                let listed = list.children.iter().filter(podcasts).count();
                assert_eq!(listed, if section == 3 { 1 } else { 0 });
            }
        }
    }

    #[test]
    fn early_ipods_need_no_signature() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        let mut unsigned = chunk::tests::template();
        unsigned[0x58..0x6C].fill(7);
        fs::write(&path, &unsigned).unwrap();
        let opts = two_songs(root);
        let sysinfo = root.join("iPod_Control/Device/SysInfo");

        // a newer iPod with a bad signature is left alone
        fs::write(
            &sysinfo,
            "ModelNumStr: xB029\nFirewireGuid: 0x000A27001234ABCD\n",
        )
        .unwrap();
        assert!(refusal(root, None).unwrap().contains("not signed"));
        assert!(!sync_db(root, &opts, &mut |_, _, _| {}).ok);
        assert_eq!(fs::read(&path).unwrap(), unsigned);

        fs::write(&sysinfo, "ModelNumStr: M9460\nFirewireGuid: 0x0012ABCD\n").unwrap();
        assert_eq!(refusal(root, None), None);
        for _ in 0..2 {
            let out = sync_db(root, &opts, &mut |_, _, _| {});
            assert!(out.ok, "{:?}", out.logs);
            assert_eq!(out.tracks, 2);
            let written = fs::read(&path).unwrap();
            assert_eq!(written[0x58..0x6C], [7; 20]);
        }
        assert!(!root.join("iPod_Control/Artwork").exists(), "no pictures");
    }

    #[test]
    fn itunes_podcasts_are_listed_by_show_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fwid = fixture_ipod(root, "000A27001234ABCD");
        let mut opts = two_songs(root);
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        add_finder_podcast(root, &fwid);
        apart_from_songs(root, &fwid);
        as_itunes_12(root, None);
        let sysinfo = root.join("iPod_Control/Device/SysInfo");
        fs::write(&sysinfo, "ModelNumStr: M9460\n").unwrap();
        let path = root.join("iPod_Control/iTunes/iTunesDB");
        // (playlists of the app's, composers, playlists in all), by section
        let look = || {
            let mut db = ITunesDb::from_bytes(&fs::read(&path).unwrap()).unwrap();
            let has = |m: &chunk::Chunk| {
                m.find(b"mhod")
                    .filter(|c| c.get_u32(12) == build::COMPOSER)
                    .count()
            };
            let composers: usize = db.tracks().iter().map(|m| has(m)).sum();
            [2, 3].map(|section| {
                let list = db.section_list(section).unwrap();
                let mine = list.children.iter().filter(|p| build::is_show_playlist(p));
                (mine.count(), composers, list.children.len())
            })
        };
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        let before = look();
        assert!(before.iter().all(|b| (b.0, b.1) == (0, 0)), "{before:?}");
        for _ in 0..2 {
            opts.all_podcasts_by_show = true;
            assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
            let on = look();
            for (on, before) in on.iter().zip(&before) {
                // "My shows" only repeats it
                assert_eq!(*on, (1, 1, before.2));
            }
        }
        opts.all_podcasts_by_show = false;
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        assert_eq!(look(), before.map(|b| (0, 0, b.2 - 1)));
    }

    #[test]
    fn play_counts_become_scrobbles_for_tracks_listenbrainz_knows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/A")).unwrap();
        for n in 1..=3 {
            fs::write(
                root.join(format!("Music/A/0{n}.wav")),
                wav(44_100, 16, 100 * n),
            )
            .unwrap();
        }
        assert!(sync_db(root, &Options::default(), &mut |_, _, _| {}).ok);
        let t = clock::secs() - 1_000;
        let mut titles: HashMap<u32, String> = HashMap::new();
        {
            let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
            for (i, mut row) in cache.rows().unwrap().into_values().enumerate() {
                let tg = row.tags.get_or_insert_with(Default::default);
                tg.artist = "Queen".into();
                tg.title = format!("Song {i}");
                tg.album = "Opera".into();
                tg.length_ms = 100_000;
                titles.insert(row.id, tg.title.clone());
                cache.put(&row).unwrap();
            }
            // ListenBrainz knows Song 0 and Song 1, not Song 2
            let ids: HashMap<&str, u32> = titles.iter().map(|(id, t)| (t.as_str(), *id)).collect();
            cache
                .set_remote_plays(&HashMap::from([
                    (ids["Song 0"], (5, 0)),
                    (ids["Song 1"], (0, t - 50_000)),
                ]))
                .unwrap();
            cache
                .set_meta(LAST_WRITE_META, serde_json::json!(t - 10_000))
                .unwrap();
            cache.close().unwrap();
        }
        // RepriseOS logged one Song 0 play; one Song 1 play was already uploaded
        fs::write(
            root.join(scrobble::LOG),
            format!(
                "#AUDIOSCROBBLER/1.1\n#CLIENT/RepriseOS\nQueen\tOpera\tSong 0\t\t100\tL\t{}\n",
                t - 500
            ),
        )
        .unwrap();
        fs::create_dir_all(root.join(".walkman-sync")).unwrap();
        fs::write(
            root.join(scrobble::SENT_LOG),
            format!("Queen\tOpera\tSong 1\t\t100\tL\t{}\n", t - 300),
        )
        .unwrap();
        // Play Counts in iTunesDB order: Song 0 ×3, Song 1 ×1, Song 2 ×2
        let order: Vec<u32> = db_track_ids(root).into_iter().map(|(id, _)| id).collect();
        let (hlen, elen) = (0x60usize, 0x1Cusize);
        let mut pc = vec![0u8; hlen + order.len() * elen];
        pc[..4].copy_from_slice(b"mhdp");
        pc[4..8].copy_from_slice(&(hlen as u32).to_le_bytes());
        pc[8..12].copy_from_slice(&(elen as u32).to_le_bytes());
        pc[12..16].copy_from_slice(&(order.len() as u32).to_le_bytes());
        for (i, id) in order.iter().enumerate() {
            let plays: u32 = match titles[id].as_str() {
                "Song 0" => 3,
                "Song 1" => 1,
                _ => 2,
            };
            let o = hlen + i * elen;
            pc[o..o + 4].copy_from_slice(&plays.to_le_bytes());
            pc[o + 4..o + 8].copy_from_slice(&((t + MAC_EPOCH_OFFSET) as u32).to_le_bytes());
            pc[o + 12..o + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        fs::write(root.join("iPod_Control/iTunes/Play Counts"), &pc).unwrap();

        let opts = Options {
            remote_plays: true,
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.queued_scrobbles, 2, "{:?}", out.logs);
        let (header, entries) = crate::likes::parse_scrobbler_log(
            &fs::read_to_string(root.join(scrobble::LOG)).unwrap(),
        );
        assert_eq!(header[1], "#CLIENT/RepriseOS");
        let queued: Vec<(&str, i64)> = entries
            .iter()
            .skip(1)
            .map(|e| (e.track.as_str(), e.timestamp))
            .collect();
        assert_eq!(queued, vec![("Song 0", t - 100), ("Song 0", t)]);
        assert!(!root.join("iPod_Control/iTunes/Play Counts").exists());
        assert!(!root.join(scrobble::SENT_LOG).exists());
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        assert!(
            cache
                .get_meta(LAST_WRITE_META)
                .and_then(|v| v.as_i64())
                .unwrap()
                >= t + 1_000
        );
    }

    fn otg_fixture() -> (tempfile::TempDir, Vec<u32>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/A")).unwrap();
        for n in 0..3u32 {
            fs::write(
                root.join(format!("Music/A/0{n}.wav")),
                wav(44_100, 16, 100 + n),
            )
            .unwrap();
        }
        assert!(sync_db(root, &Options::default(), &mut |_, _, _| {}).ok);
        let order: Vec<u32> = db_track_ids(root).into_iter().map(|(id, _)| id).collect();
        // On-The-Go holds the 2nd and 3rd tracks
        fs::write(
            root.join("iPod_Control/iTunes/OTGPlaylistInfo"),
            otg::tests::otg_file(&[1, 2]),
        )
        .unwrap();
        (dir, order)
    }

    fn otg_ids(root: &Path) -> Vec<u32> {
        let order: Vec<u32> = db_track_ids(root).into_iter().map(|(id, _)| id).collect();
        otg::read(&root.join("iPod_Control/iTunes"), &order)
            .iter()
            .flat_map(|f| f.ids().collect::<Vec<_>>())
            .collect()
    }

    #[test]
    fn on_the_go_follows_its_tracks_through_a_rewrite() {
        let (dir, order) = otg_fixture();
        let root = dir.path();
        let path_of = |id: u32| {
            db_track_ids(root)
                .into_iter()
                .find(|(i, _)| *i == id)
                .unwrap()
                .1
        };
        // remove the first track: every later track moves up one place
        let first = path_of(order[0]).trim_start_matches(':').replace(':', "/");
        fs::remove_file(root.join(first)).unwrap();
        assert!(sync_db(root, &Options::default(), &mut |_, _, _| {}).ok);
        assert_eq!(db_track_ids(root).len(), 2);
        assert_eq!(otg_ids(root), vec![order[1], order[2]]);
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        assert!(
            cache.rows().unwrap().values().all(|r| r.rating == 0),
            "not liked when the setting is off"
        );
    }

    #[test]
    fn on_the_go_as_likes_rates_five_stars_and_clears() {
        let (dir, order) = otg_fixture();
        let root = dir.path();
        let pending = ratings::read(root, true).unwrap();
        let liked: Vec<u32> = pending
            .iter()
            .filter(|t| t.rating == ratings::LIKED)
            .map(|t| t.row.id)
            .collect();
        assert_eq!(liked.len(), 2, "pending On-The-Go counts as 5 stars");
        assert!(ratings::read(root, false)
            .unwrap()
            .iter()
            .all(|t| t.rating == 0));

        let opts = Options {
            otg_likes: true,
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(
            out.logs
                .iter()
                .any(|l| l.contains("On-The-Go: 2 track(s) rated 5 stars")),
            "{:?}",
            out.logs
        );
        assert!(!root.join("iPod_Control/iTunes/OTGPlaylistInfo").exists());
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        let mut five: Vec<u32> = cache
            .rows()
            .unwrap()
            .values()
            .filter(|r| r.rating == ratings::LIKED)
            .map(|r| r.id)
            .collect();
        five.sort();
        let mut want = vec![order[1], order[2]];
        want.sort();
        assert_eq!(five, want);
    }

    /// `MEDIA_FERRY_IPOD_ROOT=/Volumes/IPOD cargo test dry_run_on_real_ipod -- --ignored --nocapture`
    /// builds and signs the database for a real iPod without writing it (the tag cache
    /// on the iPod is updated).
    #[test]
    #[ignore]
    fn dry_run_on_real_ipod() {
        let root = std::env::var("MEDIA_FERRY_IPOD_ROOT").expect("set MEDIA_FERRY_IPOD_ROOT");
        let firmware = Firmware::resolve("", Path::new(&root));
        let opts = Options {
            dry_run: true,
            firmware,
            ..Default::default()
        };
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
        fs::write(
            root.join("iPod_Control/Device/SysInfo"),
            format!("FirewireGuid: 0x{guid}\n"),
        )
        .unwrap();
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
                let loc = m
                    .find(b"mhod")
                    .find(|o| o.get_u32(12) == build::LOCATION)
                    .unwrap();
                let units: Vec<u16> = loc.body[16..]
                    .chunks(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .collect();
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
        let links: Vec<(u32, u32)> = db
            .tracks()
            .iter()
            .map(|m| (m.get_u32(0x160), m.get_u32(0x80)))
            .collect();
        assert_eq!(
            links,
            vec![(0x64, cover.len() as u32); 2],
            "both tracks share one image"
        );
        let art = fs::read(root.join("iPod_Control/Artwork/ArtworkDB")).unwrap();
        let (s, _) = artwork::dump_artwork_db(&art).unwrap();
        assert_eq!(s.images.len(), 1);
        assert_eq!(s.images[0].0, 0x64);
        let first_dbid: Vec<u64> = db
            .tracks()
            .iter()
            .map(|m| m.get_u32(0x70) as u64 | (m.get_u32(0x74) as u64) << 32)
            .collect();
        assert!(
            first_dbid.contains(&s.images[0].1),
            "image names one of the album's tracks"
        );

        // ipod_artwork: false leaves Artwork/ alone and links nothing
        let opts = Options {
            artwork: false,
            ..Default::default()
        };
        fs::remove_dir_all(root.join("iPod_Control/Artwork")).unwrap();
        assert!(sync_db(root, &opts, &mut noop).ok);
        assert!(!root.join("iPod_Control/Artwork").exists());
        let db =
            ITunesDb::from_bytes(&fs::read(root.join("iPod_Control/iTunes/iTunesDB")).unwrap())
                .unwrap();
        assert!(db.tracks().iter().all(|m| m.get_u32(0x160) == 0));
    }

    #[test]
    fn real_audio_sync_keeps_ids_across_moves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fwid = fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/Artist/Album")).unwrap();
        fs::write(
            root.join("Music/Artist/Album/01 One.wav"),
            wav(44_100, 16, 200),
        )
        .unwrap();
        fs::write(
            root.join("Music/Artist/Album/02 Two.wav"),
            wav(44_100, 16, 300),
        )
        .unwrap();
        fs::write(
            root.join("Music/Artist/Album/03 HiRes.wav"),
            wav(96_000, 24, 100),
        )
        .unwrap();
        fs::write(
            root.join("Music/Mix.m3u8"),
            "Artist/Album/02 Two.wav\nArtist/Album/01 One.wav\n",
        )
        .unwrap();

        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!((out.tracks, out.added), (2, 3), "{:?}", out.logs);
        assert!(
            out.logs.iter().any(|l| l.contains("1 .wav")),
            "hi-res WAV left out on stock: {:?}",
            out.logs
        );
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
        fs::rename(
            root.join("Music/Artist/Album/02 Two.wav"),
            root.join("Music/Artist/Other/02 Two.wav"),
        )
        .unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!((out.moved, out.removed), (1, 0), "{:?}", out.logs);
        assert!(db_track_ids(root).contains(&(1001, ":Music:Artist:Other:02 Two.wav".to_string())));

        // RepriseOS firmware includes the hi-res file.
        let opts = Options {
            firmware: Firmware::RepriseOs,
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert_eq!(out.tracks, 3, "{:?}", out.logs);
    }

    #[test]
    fn moved_music_folder_keeps_track_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        fs::create_dir_all(root.join("Music/A")).unwrap();
        for n in ["1", "2"] {
            fs::write(root.join(format!("Music/A/{n}.wav")), wav(44_100, 16, 200)).unwrap();
        }
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        let before: Vec<u32> = db_track_ids(root).into_iter().map(|(id, _)| id).collect();

        fs::create_dir_all(root.join("iPod_Control/Music")).unwrap();
        fs::rename(root.join("Music/A"), root.join("iPod_Control/Music/A")).unwrap();
        let opts = Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(
            (out.moved, out.added, out.removed),
            (2, 0, 0),
            "{:?}",
            out.logs
        );
        let after = db_track_ids(root);
        assert_eq!(after.iter().map(|(id, _)| *id).collect::<Vec<_>>(), before);
        assert_eq!(after[0].1, ":iPod_Control:Music:A:1.wav");
    }

    /// `wav()` with RIFF INFO tags (title, artist, album).
    fn tagged_wav(title: &str, artist: &str, album: &str) -> Vec<u8> {
        let mut v = wav(44_100, 16, 200);
        let mut info = b"INFO".to_vec();
        for (id, text) in [(b"INAM", title), (b"IART", artist), (b"IPRD", album)] {
            let mut t = text.as_bytes().to_vec();
            t.push(0);
            if t.len() % 2 == 1 {
                t.push(0);
            }
            info.extend_from_slice(id);
            info.extend_from_slice(&(t.len() as u32).to_le_bytes());
            info.extend_from_slice(&t);
        }
        v.extend_from_slice(b"LIST");
        v.extend_from_slice(&(info.len() as u32).to_le_bytes());
        v.extend_from_slice(&info);
        let riff = (v.len() - 8) as u32;
        v[4..8].copy_from_slice(&riff.to_le_bytes());
        v
    }

    #[test]
    fn short_paths_are_short_stable_and_apple_style() {
        let p = short_path("Anti-Flag/The Bright Lights of America/01 Good and Ready.MP3");
        assert!(is_short_layout(&p), "{p}");
        assert_eq!(p.len(), "F00/ABCDEF.mp3".len());
        assert!(p.ends_with(".mp3"));
        assert_eq!(
            p,
            short_path("anti-flag/the bright lights of america/01 good and ready.mp3")
        );
        assert_ne!(
            p,
            short_path("Anti-Flag/The Bright Lights of America/02 Vices.mp3")
        );
        // the longest location the iTunesDB gets stays far inside RepriseOS's budget
        assert!(format!(":iPod_Control:Music:{p}").len() <= 36);
        assert!(is_short_layout("F49/GOZS.m4a") && !is_short_layout("Fugazi/13 Songs/x.flac"));
        // composed and decomposed spellings of a name are one file
        assert_eq!(
            short_path("Spanish Love Songs/07 El Ni\u{f1}o.flac"),
            short_path("Spanish Love Songs/07 El Nin\u{303}o.flac")
        );
    }

    #[test]
    fn long_paths_move_to_short_names_and_keep_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let music = root.join("iPod_Control/Music");
        fs::create_dir_all(music.join("Artist/Album")).unwrap();
        fs::write(music.join("Artist/Album/01 One.wav"), wav(44_100, 16, 200)).unwrap();
        fs::write(music.join("Artist/Album/._01 One.wav"), b"appledouble").unwrap();
        let opts = Options {
            folders: vec!["iPod_Control/Music".into()],
            ..Default::default()
        };
        assert!(sync_db(root, &opts, &mut |_, _, _| {}).ok);
        let before = db_track_ids(root);

        let mut logs = Vec::new();
        let moved = migrate_to_short_paths(root, "iPod_Control/Music", &mut logs);
        let short = short_path("Artist/Album/01 One.wav");
        assert_eq!(
            moved,
            [(
                "iPod_Control/Music/Artist/Album/01 One.wav".to_string(),
                format!("iPod_Control/Music/{short}")
            )]
        );
        assert!(music.join(&short).is_file());
        assert!(!music.join("Artist/Album/._01 One.wav").exists());
        assert!(
            migrate_to_short_paths(root, "iPod_Control/Music", &mut logs).is_empty(),
            "already moved"
        );

        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(
            out.updated + out.added,
            0,
            "the cache followed the move: {:?}",
            out.logs
        );
        let after = db_track_ids(root);
        assert_eq!(after[0].0, before[0].0);
        assert_eq!(
            after[0].1,
            format!(":iPod_Control:Music:{}", short.replace('/', ":"))
        );
    }

    #[test]
    fn the_same_song_twice_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let music = root.join("Music");
        fs::create_dir_all(music.join("A")).unwrap();
        fs::write(
            music.join("A/08 Fall Victim.wav"),
            tagged_wav("Fall Victim", "Alkaline Trio", "Crimson"),
        )
        .unwrap();
        fs::write(
            music.join("A/1-08 Fall Victim.wav"),
            tagged_wav("Fall Victim", "Alkaline Trio", "Crimson"),
        )
        .unwrap();
        fs::write(
            music.join("A/09 Prayer.wav"),
            tagged_wav("I Was a Prayer", "Alkaline Trio", "Crimson"),
        )
        .unwrap();
        fs::write(
            music.join("Mix.m3u8"),
            "A/1-08 Fall Victim.wav\nA/09 Prayer.wav\n",
        )
        .unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.tracks, 2, "{:?}", out.logs);
        assert!(
            out.logs
                .iter()
                .any(|l| l.contains("1 duplicate track(s) hidden")),
            "{:?}",
            out.logs
        );
        // the playlist naming the hidden copy still gets the song
        assert!(
            out.logs
                .iter()
                .any(|l| l.contains("playlist \"Mix\": 2 tracks")),
            "{:?}",
            out.logs
        );
    }

    #[test]
    fn mass_removal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        for i in 0..250u32 {
            cache
                .put(&Row {
                    path: format!("Music/{i}.wav"),
                    id: 1000 + i,
                    dbid: 1 + i as u64,
                    ..Default::default()
                })
                .unwrap();
        }
        cache.close().unwrap();
        let out = sync_db(root, &Options::default(), &mut |_, _, _| {});
        assert!(!out.ok && out.mass_removal_blocked);
        let opts = Options {
            allow_mass_removal: true,
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok, "{:?}", out.logs);
        assert_eq!(out.removed, 250);
    }

    #[test]
    fn removals_the_sync_made_are_not_a_mass_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        let cache = Cache::open(&root.join(CACHE_PATH)).unwrap();
        for i in 0..250u32 {
            cache
                .put(&Row {
                    path: format!("Music/F01/T{i}.wav"),
                    id: 1000 + i,
                    dbid: 1 + i as u64,
                    ..Default::default()
                })
                .unwrap();
        }
        cache.close().unwrap();
        // the sync removed 240 of them on purpose; 10 vanished unexplained
        let expected = (0..240u32).map(|i| format!("music/f01/t{i}.wav")).collect();
        let opts = Options {
            expected_removed: expected,
            ..Default::default()
        };
        let out = sync_db(root, &opts, &mut |_, _, _| {});
        assert!(out.ok && !out.mass_removal_blocked, "{:?}", out.logs);
        assert_eq!(out.removed, 250);
    }
}
