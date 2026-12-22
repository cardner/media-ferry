//! Writing album artwork: render covers to RGB565 thumbnails, append them to
//! `F<fmt>_<n>.ithmb`, and write `iPod_Control/Artwork/ArtworkDB`.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/artwork.py` @ 477c54f
//! (GPL-3.0): `render`, `ArtCache`, `Ithmb`, `artwork_db`, `_collect_garbage` and
//! `build`. Not ported: video posters and Genius Mix covers.
//!
//! Rules it follows, from iTunes' own files and known failures
//! (TheRealSavi/iOpenPod issue 178):
//!
//! * F1061 is 55×55 in a 56-pixel stride (6,160 bytes), never 56×56;
//! * 1068 is for video only: it is not written for songs;
//! * mhii 0x30 and mhit 0x80 hold the original image's real byte count;
//! * every slot of a format is the same size, and a file rolls over at 500 MiB:
//!   many small ones broke a 7G;
//! * one image per album, ids from 0x64, with its first track's dbid;
//! * `.ithmb` sizes are checked against the cache before each sync, as a
//!   truncated file shows garbage.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use image::imageops::FilterType;
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use super::artwork::{embedded_image, folder_image, ARTWORK_DIR};

/// format id -> (width, height, row pixels). What iTunes writes for music on a
/// Classic: 1061 (lists; 55×55 in 56-pixel rows), 1055 (Now Playing) and 1060
/// (Cover Flow). 1068 (video poster) and 1069 (Genius Mix) are only listed.
pub const FORMATS: [(u32, u32, u32, u32); 5] = [
    (1061, 55, 55, 56),
    (1055, 128, 128, 128),
    (1060, 320, 320, 320),
    (1068, 128, 128, 128),
    (1069, 142, 142, 142),
];
pub const ALBUM_FORMATS: [u32; 3] = [1061, 1055, 1060];
pub const ITHMB_MAX: u64 = 500 * 1024 * 1024;
pub const FIRST_IMAGE_ID: u32 = 0x64;
/// Bump when `render` changes: every image is redone once.
pub const RENDER_VERSION: u32 = 3;
const COMPACT_MIN_BYTES: u64 = 64 * 1024 * 1024;
const COMPACT_SHARE: f64 = 0.10;

fn format(fid: u32) -> (u32, u32, u32) {
    let f = FORMATS.iter().find(|f| f.0 == fid).expect("known format");
    (f.1, f.2, f.3)
}

pub fn slot_bytes(fid: u32) -> u32 {
    let (_, h, row) = format(fid);
    h * row * 2
}

// ---------------------------------------------------------------- rendering

/// One thumbnail: RGB565 LE pixels, rows padded to the format's stride.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub format: u32,
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Image bytes -> one thumbnail per format, or None if it won't decode.
/// Each is scaled to fill the square and centre-cropped (no letterbox bars).
pub fn render(data: &[u8], fids: &[u32]) -> Option<Vec<Rendered>> {
    let mut img = image::load_from_memory(data).ok()?;
    // Like PIL's draft(): a fast first shrink of very large sources.
    if img.width().min(img.height()) > 1280 {
        img = img.thumbnail(1280, 1280);
    }
    let img = img.to_rgb8();
    let (iw, ih) = (img.width() as f64, img.height() as f64);
    let mut out = Vec::new();
    for &fid in fids {
        let (w, h, row) = format(fid);
        let scale = (w as f64 / iw).max(h as f64 / ih);
        let sw = ((iw * scale).round() as u32).max(w);
        let sh = ((ih * scale).round() as u32).max(h);
        let scaled = image::imageops::resize(&img, sw, sh, FilterType::Lanczos3);
        let (left, top) = ((sw - w) / 2, (sh - h) / 2);
        let mut px = vec![0u8; (row * h * 2) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = scaled.get_pixel(left + x, top + y).0;
                let v = ((p[0] as u16 >> 3) << 11) | ((p[1] as u16 >> 2) << 5) | (p[2] as u16 >> 3);
                let i = ((y * row + x) * 2) as usize;
                px[i..i + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        out.push(Rendered {
            format: fid,
            pixels: px,
            width: w,
            height: h,
        });
    }
    Some(out)
}

// ---------------------------------------------------------------- cache

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS art_sources (
    dir TEXT PRIMARY KEY, source TEXT, size INTEGER, mtime INTEGER, hash TEXT, bytes INTEGER);
CREATE TABLE IF NOT EXISTS art_images (
    hash TEXT PRIMARY KEY, bytes INTEGER, thumbs TEXT);
";

/// Where one thumbnail lives. Stored as a JSON array, as upstream does:
/// [format, file index, offset, width, height, hpad, vpad].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placed(
    pub u32,
    pub u32,
    pub u64,
    pub u32,
    pub u32,
    pub u32,
    pub u32,
);

impl Placed {
    fn format(&self) -> u32 {
        self.0
    }
    fn file(&self) -> String {
        ithmb_name(self.0, self.1)
    }
}

struct Source {
    source: String,
    size: u64,
    mtime: i64,
    hash: Option<String>,
    bytes: u64,
}

struct ArtCache<'a> {
    db: &'a Connection,
}

impl<'a> ArtCache<'a> {
    fn new(db: &'a Connection) -> Result<Self> {
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    fn source(&self, dir: &str) -> Option<Source> {
        self.db
            .query_row(
                "SELECT source,size,mtime,hash,bytes FROM art_sources WHERE dir=?",
                [dir],
                |r| {
                    Ok(Source {
                        source: r.get(0)?,
                        size: r.get::<_, i64>(1)? as u64,
                        mtime: r.get(2)?,
                        hash: r.get(3)?,
                        bytes: r.get::<_, i64>(4)? as u64,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    fn put_source(&self, dir: &str, s: &Source) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO art_sources VALUES (?,?,?,?,?,?)",
            params![
                dir,
                s.source,
                s.size as i64,
                s.mtime,
                s.hash,
                s.bytes as i64
            ],
        )?;
        Ok(())
    }

    fn image(&self, hash: &str) -> Option<Vec<Placed>> {
        let t: String = self
            .db
            .query_row("SELECT thumbs FROM art_images WHERE hash=?", [hash], |r| {
                r.get(0)
            })
            .optional()
            .ok()
            .flatten()?;
        serde_json::from_str(&t).ok()
    }

    fn put_image(&self, hash: &str, bytes: u64, placed: &[Placed]) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO art_images VALUES (?,?,?)",
            params![hash, bytes as i64, serde_json::to_string(placed)?],
        )?;
        Ok(())
    }

    fn all_images(&self) -> Result<Vec<(String, u64, Vec<Placed>)>> {
        let mut stmt = self
            .db
            .prepare("SELECT hash,bytes,thumbs FROM art_images")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (h, n, t) = row?;
            out.push((h, n, serde_json::from_str(&t).unwrap_or_default()));
        }
        Ok(out)
    }

    fn forget_images(&self) -> Result<()> {
        self.db.execute("DELETE FROM art_images", [])?;
        Ok(())
    }

    fn meta(&self, key: &str) -> Option<serde_json::Value> {
        self.db
            .query_row("SELECT value FROM meta WHERE key=?", [key], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
    }

    fn set_meta(&self, key: &str, v: serde_json::Value) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta VALUES (?,?)",
            params![key, v.to_string()],
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------- .ithmb files

fn ithmb_name(fid: u32, index: u32) -> String {
    format!("F{fid}_{index}.ithmb")
}

/// Appends thumbnails to `F<format>_<n>.ithmb`, starting a new file at `ITHMB_MAX`.
struct Ithmb {
    dir: PathBuf,
    open: HashMap<u32, (u32, fs::File, u64)>,
}

impl Ithmb {
    fn new(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            open: HashMap::new(),
        })
    }

    fn last_index(&self, fid: u32) -> u32 {
        let mut i = 1;
        while self.dir.join(ithmb_name(fid, i + 1)).exists() {
            i += 1;
        }
        i
    }

    fn open_file(&self, fid: u32, i: u32) -> Result<(fs::File, u64)> {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(ithmb_name(fid, i)))?;
        let end = f.seek(SeekFrom::End(0))?;
        Ok((f, end))
    }

    /// Returns (file index, offset).
    fn append(&mut self, fid: u32, data: &[u8]) -> Result<(u32, u64)> {
        if !self.open.contains_key(&fid) {
            let i = self.last_index(fid);
            let (f, end) = self.open_file(fid, i)?;
            self.open.insert(fid, (i, f, end));
        }
        let (i, _, end) = self.open[&fid];
        if end + data.len() as u64 > ITHMB_MAX && end > 0 {
            let (f, end) = self.open_file(fid, i + 1)?;
            self.open.insert(fid, (i + 1, f, end));
        }
        let entry = self.open.get_mut(&fid).unwrap();
        let offset = entry.2;
        entry.1.write_all(data)?;
        entry.2 += data.len() as u64;
        Ok((entry.0, offset))
    }

    fn close(&mut self) -> Result<()> {
        for (_, (_, f, _)) in self.open.drain() {
            f.sync_all()?;
        }
        Ok(())
    }
}

fn ithmb_sizes(dir: &Path) -> BTreeMap<String, u64> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    (n.ends_with(".ithmb") && !n.starts_with('.'))
                        .then(|| (n, e.metadata().map(|m| m.len()).unwrap_or(0)))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn wipe_ithmb(dir: &Path) {
    for n in ithmb_sizes(dir).keys() {
        let _ = fs::remove_file(dir.join(n));
    }
}

// ---------------------------------------------------------------- ArtworkDB

fn hdr(tag: &[u8; 4], len: usize) -> Vec<u8> {
    let mut h = vec![0u8; len];
    h[0..4].copy_from_slice(tag);
    h[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    h
}

fn put32(h: &mut [u8], o: usize, v: u32) {
    h[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn put16(h: &mut [u8], o: usize, v: u16) {
    h[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn mhod_string(text: &str) -> Vec<u8> {
    let data: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let pad = (4 - (0x24 + data.len()) % 4) % 4;
    let mut h = vec![0u8; 0x24];
    h[0..4].copy_from_slice(b"mhod");
    put32(&mut h, 4, 0x18);
    put32(&mut h, 8, (0x24 + data.len() + pad) as u32);
    put16(&mut h, 0xC, 3);
    h[0xF] = pad as u8;
    put32(&mut h, 0x18, data.len() as u32);
    h[0x1C] = 2; // UTF-16LE
    h.extend(data);
    h.extend(vec![0u8; pad]);
    h
}

fn mhni(p: &Placed) -> Vec<u8> {
    let Placed(fid, index, offset, w, hh, hpad, vpad) = *p;
    let child = mhod_string(&format!(":{}", ithmb_name(fid, index)));
    let mut h = hdr(b"mhni", 0x4C);
    put32(&mut h, 8, (0x4C + child.len()) as u32);
    put32(&mut h, 0xC, 1);
    put32(&mut h, 0x10, fid);
    put32(&mut h, 0x14, offset as u32);
    put32(&mut h, 0x18, slot_bytes(fid));
    put16(&mut h, 0x1C, vpad as u16);
    put16(&mut h, 0x1E, hpad as u16);
    put16(&mut h, 0x20, (vpad + hh) as u16);
    put16(&mut h, 0x22, (hpad + w) as u16);
    // 0x24: display time (0). 0x28: the slot size again, as iTunes always writes.
    put32(&mut h, 0x28, slot_bytes(fid));
    h.extend(child);
    h
}

fn mhod_container(child: &[u8], typ: u16) -> Vec<u8> {
    let mut h = hdr(b"mhod", 0x18);
    put32(&mut h, 8, (0x18 + child.len()) as u32);
    put16(&mut h, 0xC, typ);
    h.extend_from_slice(child);
    h
}

/// iTunes ends every image record with a type-6 mhod holding an empty mhaf.
fn empty_mhaf() -> Vec<u8> {
    let mut h = vec![0u8; 0x60];
    h[0..4].copy_from_slice(b"mhaf");
    put32(&mut h, 4, 0x60);
    put32(&mut h, 8, 0x3C);
    h
}

/// One image record in the ArtworkDB.
#[derive(Clone, Debug)]
pub struct Image {
    pub id: u32,
    pub song_dbid: u64,
    pub source_bytes: u32,
    pub thumbs: Vec<Placed>,
}

fn mhii(img: &Image) -> Vec<u8> {
    let mut kids: Vec<u8> = img
        .thumbs
        .iter()
        .flat_map(|p| mhod_container(&mhni(p), 2))
        .collect();
    kids.extend(mhod_container(&empty_mhaf(), 6));
    let mut h = hdr(b"mhii", 0x98);
    put32(&mut h, 8, (0x98 + kids.len()) as u32);
    put32(&mut h, 0xC, img.thumbs.len() as u32 + 1);
    put32(&mut h, 0x10, img.id);
    h[0x14..0x1C].copy_from_slice(&img.song_dbid.to_le_bytes());
    put32(&mut h, 0x30, img.source_bytes);
    h.extend(kids);
    h
}

fn mhsd(index: u16, child: &[u8]) -> Vec<u8> {
    let mut h = hdr(b"mhsd", 0x60);
    put32(&mut h, 8, (0x60 + child.len()) as u32);
    put16(&mut h, 0xC, index);
    h.extend_from_slice(child);
    h
}

fn mhl(tag: &[u8; 4], children: Vec<Vec<u8>>) -> Vec<u8> {
    let mut h = hdr(tag, 0x5C);
    put32(&mut h, 8, children.len() as u32);
    h.extend(children.into_iter().flatten());
    h
}

/// The whole ArtworkDB: images, an empty album list, and the format table.
pub fn artwork_db(images: &[Image]) -> Vec<u8> {
    let mhli = mhl(b"mhli", images.iter().map(mhii).collect());
    let mhla = mhl(b"mhla", Vec::new());
    let mhifs = FORMATS
        .iter()
        .map(|&(fid, ..)| {
            let mut h = hdr(b"mhif", 0x7C);
            put32(&mut h, 8, 0x7C);
            put32(&mut h, 0x10, fid);
            put32(&mut h, 0x14, slot_bytes(fid));
            h
        })
        .collect();
    let mhlf = mhl(b"mhlf", mhifs);
    let mut body = mhsd(1, &mhli);
    body.extend(mhsd(2, &mhla));
    body.extend(mhsd(3, &mhlf));
    let mut h = hdr(b"mhfd", 0x84);
    let next_id = images
        .iter()
        .map(|i| i.id)
        .max()
        .unwrap_or(FIRST_IMAGE_ID - 1);
    put32(&mut h, 8, (0x84 + body.len()) as u32);
    put32(&mut h, 0x10, 6); // as iTunes
    put32(&mut h, 0x14, 3); // three mhsd
    put32(&mut h, 0x1C, next_id);
    h[0x30] = 2; // as libgpod
    h.extend(body);
    h
}

// ---------------------------------------------------------------- build

/// A track that may get art: its mhit id and dbid, and its root-relative path.
#[derive(Clone, Debug)]
pub struct ArtTrack {
    pub id: u32,
    pub dbid: u64,
    pub path: String,
    /// Tracks sharing a group share one cover: the album folder, or an
    /// album key when tracks of many albums share a folder (`F00`..`F49`).
    pub group: String,
    /// Folder to look in for `cover.jpg` etc. (the library's album folder);
    /// the track's own folder when None.
    pub cover_dir: Option<PathBuf>,
}

impl ArtTrack {
    /// A track whose album is its folder.
    pub fn new(id: u32, dbid: u64, path: &str) -> Self {
        Self {
            id,
            dbid,
            path: path.into(),
            group: dir_of(path).into(),
            cover_dir: None,
        }
    }
}

/// The result of `build`.
#[derive(Debug, Default)]
pub struct ArtResult {
    /// track id -> (image id, source image bytes).
    pub links: HashMap<u32, (u32, u32)>,
    /// The new ArtworkDB, to be written just before the iTunesDB (None on a dry run).
    pub artwork_db: Option<Vec<u8>>,
    pub logs: Vec<String>,
    /// Album folders with no usable art (no image, or one that won't decode).
    pub without_art: Vec<String>,
}

fn dir_of(p: &str) -> &str {
    p.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn mtime_secs(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn source_bytes(root: &Path, src: &str) -> Option<Vec<u8>> {
    let (kind, rel) = src.split_once(':')?;
    let full = root.join(rel);
    match kind {
        "file" => fs::read(full).ok(),
        _ => embedded_image(&full).map(|e| e.data),
    }
}

fn sha1_hex(data: &[u8]) -> String {
    hex::encode(Sha1::digest(data))
}

fn missing(placed: Option<&Vec<Placed>>) -> Vec<u32> {
    let have: HashSet<u32> = placed
        .map(|p| p.iter().map(Placed::format).collect())
        .unwrap_or_default();
    ALBUM_FORMATS
        .iter()
        .copied()
        .filter(|f| !have.contains(f))
        .collect()
}

/// Make sure every album's cover is in the `.ithmb` files and build the ArtworkDB.
/// `db` is the iPod cache's connection (it gets the `art_*` tables). With
/// `write == false` nothing under `Artwork/` changes and no ArtworkDB is returned.
pub fn build(
    root: &Path,
    tracks: &[ArtTrack],
    db: &Connection,
    write: bool,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<ArtResult> {
    let mut res = ArtResult::default();
    let cache = ArtCache::new(db)?;
    let art_dir = root.join(ARTWORK_DIR);

    if write {
        fs::create_dir_all(&art_dir)?;
        // images rendered by an older render() are redone
        let version = cache
            .meta("art_render_version")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        if version != RENDER_VERSION as u64 {
            if !cache.all_images()?.is_empty() {
                res.logs
                    .push("  artwork: image style changed, re-rendering everything".into());
            } else if !ithmb_sizes(&art_dir).is_empty() {
                res.logs.push(
                    "  artwork: starting fresh (removing .ithmb files this app did not write)"
                        .into(),
                );
            }
            cache.forget_images()?;
            wipe_ithmb(&art_dir);
            cache.set_meta("art_render_version", serde_json::json!(RENDER_VERSION))?;
        }
        // the .ithmb files must still hold everything the cache says they do
        let known = cache.all_images()?;
        let mut need: HashMap<String, u64> = HashMap::new();
        for (_, _, placed) in &known {
            for p in placed {
                let e = need.entry(p.file()).or_default();
                *e = (*e).max(p.2 + slot_bytes(p.0) as u64);
            }
        }
        let have = ithmb_sizes(&art_dir);
        if known.is_empty() && !have.is_empty() {
            res.logs.push(
                "  artwork: starting fresh (removing .ithmb files this app did not write)".into(),
            );
            wipe_ithmb(&art_dir);
        } else if need
            .iter()
            .any(|(n, s)| have.get(n).copied().unwrap_or(0) < *s)
        {
            res.logs
                .push("  artwork files are missing or truncated: rebuilding all artwork".into());
            cache.forget_images()?;
            wipe_ithmb(&art_dir);
        }
    }

    // 1. one source per album (folder or album key)
    let mut by_dir: BTreeMap<&str, Vec<&ArtTrack>> = BTreeMap::new();
    for t in tracks {
        by_dir.entry(t.group.as_str()).or_default().push(t);
    }
    for members in by_dir.values_mut() {
        members.sort_by(|a, b| a.path.cmp(&b.path)); // [0] is the album's first track
    }
    let mut dir_hash: HashMap<&str, (String, u64)> = HashMap::new();
    let mut todo: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut read = 0usize;
    let total_dirs = by_dir.len() as u64;
    for (n, (dir, members)) in by_dir.iter().enumerate() {
        progress("iPod: finding album art", n as u64, total_dirs);
        let cover_dir = members[0]
            .cover_dir
            .clone()
            .unwrap_or_else(|| root.join(dir_of(&members[0].path)));
        let src = match folder_image(&cover_dir) {
            Some(img) => {
                let rel = img
                    .strip_prefix(root)
                    .unwrap_or(&img)
                    .to_string_lossy()
                    .replace('\\', "/");
                format!("file:{rel}")
            }
            None => {
                format!("embedded:{}", members[0].path)
            }
        };
        let Ok(md) = fs::metadata(root.join(src.split_once(':').unwrap().1)) else {
            res.without_art.push(dir.to_string());
            continue;
        };
        let (size, mtime) = (md.len(), mtime_secs(&md));
        let cached = cache
            .source(dir)
            .filter(|c| c.source == src && super::unchanged_stat(c.size, c.mtime, size, mtime));
        let (hash, bytes) = match cached {
            Some(c) => (c.hash, c.bytes),
            None => {
                read += 1;
                let data = source_bytes(root, &src);
                let hash = data.as_deref().map(sha1_hex);
                let bytes = data.as_ref().map(|d| d.len() as u64).unwrap_or(0);
                cache.put_source(
                    dir,
                    &Source {
                        source: src.clone(),
                        size,
                        mtime,
                        hash: hash.clone(),
                        bytes,
                    },
                )?;
                if let (Some(h), Some(d)) = (&hash, data) {
                    if !missing(cache.image(h).as_ref()).is_empty() {
                        todo.insert(h.clone(), d);
                    }
                }
                (hash, bytes)
            }
        };
        let Some(hash) = hash else {
            res.without_art.push(dir.to_string());
            continue;
        };
        if !todo.contains_key(&hash) && !missing(cache.image(&hash).as_ref()).is_empty() {
            if let Some(d) = source_bytes(root, &src) {
                todo.insert(hash.clone(), d);
            }
        }
        dir_hash.insert(dir, (hash, bytes));
    }
    res.logs.push(format!(
        "  artwork: {} of {} album folders have art ({read} sources read, {} images to render)",
        dir_hash.len(),
        by_dir.len(),
        todo.len()
    ));

    // 2. render new images in parallel, then append them in order
    let mut unreadable: HashSet<String> = HashSet::new();
    if write && !todo.is_empty() {
        let mut ithmb = Ithmb::new(&art_dir)?;
        let jobs: Vec<(String, Vec<u32>)> = todo
            .keys()
            .map(|h| (h.clone(), missing(cache.image(h).as_ref())))
            .collect();
        let total = jobs.len() as u64;
        // in chunks, so progress moves and memory stays bounded
        let mut done = 0u64;
        for chunk in jobs.chunks(64) {
            progress("iPod: rendering album art", done, total);
            let rendered: Vec<(String, Option<Vec<Rendered>>)> = chunk
                .par_iter()
                .map(|(h, fids)| (h.clone(), render(&todo[h], fids)))
                .collect();
            for (h, r) in rendered {
                done += 1;
                let Some(r) = r else {
                    unreadable.insert(h);
                    continue;
                };
                let mut placed = cache.image(&h).unwrap_or_default();
                for t in r {
                    let (idx, off) = ithmb.append(t.format, &t.pixels)?;
                    placed.push(Placed(t.format, idx, off, t.width, t.height, 0, 0));
                }
                cache.put_image(&h, todo[&h].len() as u64, &placed)?;
            }
        }
        ithmb.close()?;
    }
    if !unreadable.is_empty() {
        let mut dirs: Vec<&str> = dir_hash
            .iter()
            .filter(|(_, (h, _))| unreadable.contains(h))
            .map(|(d, _)| *d)
            .collect();
        dirs.sort();
        for d in dirs {
            res.logs
                .push(format!("  artwork: cover won't decode, skipped: {d}"));
            res.without_art.push(d.to_string());
        }
    }

    // 3. forget images nothing uses any more, and compact when worth it
    if write {
        let live: HashSet<String> = dir_hash.values().map(|(h, _)| h.clone()).collect();
        collect_garbage(&art_dir, &cache, &live, &mut res.logs)?;
    }

    // 4. image ids, the ArtworkDB, and the track links
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut images = Vec::new();
    for (dir, members) in &by_dir {
        let Some((h, bytes)) = dir_hash.get(dir) else {
            continue;
        };
        let Some(placed) = cache.image(h).filter(|p| missing(Some(p)).is_empty()) else {
            continue;
        };
        let bytes = (*bytes).min(u32::MAX as u64) as u32;
        let id = *ids.entry(h.clone()).or_insert_with(|| {
            let id = FIRST_IMAGE_ID + images.len() as u32;
            let mut placed = placed.clone();
            placed.sort_by_key(|p| ALBUM_FORMATS.iter().position(|f| *f == p.0));
            images.push(Image {
                id,
                song_dbid: members[0].dbid,
                source_bytes: bytes,
                thumbs: placed,
            });
            id
        });
        for m in members {
            res.links.insert(m.id, (id, bytes));
        }
    }
    res.without_art.sort();
    res.without_art.dedup();
    if write {
        res.artwork_db = Some(artwork_db(&images));
        res.logs.push(format!(
            "  artwork: {} images linked to {} tracks",
            images.len(),
            res.links.len()
        ));
    } else {
        res.logs.push(format!(
            "  artwork (dry run): {} albums already rendered, {} would be rendered",
            images.len(),
            todo.len()
        ));
    }
    Ok(res)
}

/// Drop cache rows for images outside `live`; when the `.ithmb` files hold
/// enough dead space, copy the live thumbnails into fresh files (no
/// re-rendering) and point the cache at their new places.
fn collect_garbage(
    art_dir: &Path,
    cache: &ArtCache,
    live: &HashSet<String>,
    logs: &mut Vec<String>,
) -> Result<()> {
    let rows = cache.all_images()?;
    for (h, _, _) in rows.iter().filter(|(h, _, _)| !live.contains(h)) {
        cache
            .db
            .execute("DELETE FROM art_images WHERE hash=?", [h])?;
    }
    let keep: Vec<&(String, u64, Vec<Placed>)> =
        rows.iter().filter(|(h, _, _)| live.contains(h)).collect();
    let used: u64 = keep
        .iter()
        .flat_map(|(_, _, p)| p)
        .map(|p| slot_bytes(p.0) as u64)
        .sum();
    let total: u64 = ithmb_sizes(art_dir).values().sum();
    let waste = total.saturating_sub(used);
    if waste < COMPACT_MIN_BYTES || (waste as f64) < COMPACT_SHARE * total as f64 {
        return Ok(());
    }
    logs.push(format!(
        "  artwork: compacting ({:.0} MB of {:.0} MB unused)",
        waste as f64 / 1048576.0,
        total as f64 / 1048576.0
    ));
    let tmp = art_dir.join(".compact");
    let _ = fs::remove_dir_all(&tmp);
    let mut out = Ithmb::new(&tmp)?;
    let mut moved = Vec::new();
    for (h, n, placed) in keep {
        let mut new = Vec::new();
        for p in placed {
            let mut f = fs::File::open(art_dir.join(p.file()))?;
            f.seek(SeekFrom::Start(p.2))?;
            let mut data = vec![0u8; slot_bytes(p.0) as usize];
            std::io::Read::read_exact(&mut f, &mut data)?;
            let (idx, off) = out.append(p.0, &data)?;
            new.push(Placed(p.0, idx, off, p.3, p.4, p.5, p.6));
        }
        moved.push((h, *n, new));
    }
    out.close()?;
    // Files first, then the cache. An interruption leaves files the cache does
    // not match, which the next sync detects and rebuilds.
    wipe_ithmb(art_dir);
    for n in ithmb_sizes(&tmp).keys() {
        fs::rename(tmp.join(n), art_dir.join(n))?;
    }
    let _ = fs::remove_dir_all(&tmp);
    for (h, n, new) in moved {
        cache.put_image(h, n, &new)?;
    }
    Ok(())
}

/// Write the ArtworkDB atomically, keeping the previous one as `ArtworkDB.prev`.
pub fn write_artwork_db(root: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = root.join(ARTWORK_DIR);
    fs::create_dir_all(&dir)?;
    let path = dir.join("ArtworkDB");
    if path.is_file() {
        fs::copy(&path, dir.join("ArtworkDB.prev"))?;
    }
    let tmp = dir.join("ArtworkDB.walkman-sync-new");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipod::artwork::dump_artwork_db;

    fn png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    #[test]
    fn slot_sizes_follow_itunes() {
        assert_eq!(slot_bytes(1061), 6_160); // 55×55 in 56-pixel rows, never 56×56
        assert_eq!(slot_bytes(1055), 32_768);
        assert_eq!(slot_bytes(1060), 204_800);
    }

    #[test]
    fn render_pads_rows_and_packs_rgb565() {
        let r = render(&png(300, 200, [255, 0, 0]), &ALBUM_FORMATS).unwrap();
        assert_eq!(r.len(), 3);
        for t in &r {
            assert_eq!(t.pixels.len() as u32, slot_bytes(t.format));
        }
        let f1061 = &r[0];
        assert_eq!((f1061.width, f1061.height), (55, 55));
        assert_eq!(
            u16::from_le_bytes([f1061.pixels[0], f1061.pixels[1]]),
            0xF800,
            "pure red"
        );
        // column 55 of each row is padding
        assert_eq!(&f1061.pixels[110..112], &[0, 0]);
        assert!(render(b"not an image", &ALBUM_FORMATS).is_none());
    }

    #[test]
    fn artwork_db_round_trips_through_the_dump() {
        let images = vec![
            Image {
                id: FIRST_IMAGE_ID,
                song_dbid: 0x1122334455667788,
                source_bytes: 12345,
                thumbs: vec![
                    Placed(1061, 1, 0, 55, 55, 0, 0),
                    Placed(1055, 1, 0, 128, 128, 0, 0),
                    Placed(1060, 1, 204_800, 320, 320, 0, 0),
                ],
            },
            Image {
                id: FIRST_IMAGE_ID + 1,
                song_dbid: 7,
                source_bytes: 1,
                thumbs: vec![Placed(1061, 2, 6160, 55, 55, 0, 0)],
            },
        ];
        let db = artwork_db(&images);
        let (s, _) = dump_artwork_db(&db).unwrap();
        assert_eq!(
            u32::from_le_bytes(db[8..12].try_into().unwrap()) as usize,
            db.len()
        );
        assert_eq!(s.mhfd_header.len(), 0x84);
        assert_eq!(
            s.formats.iter().map(|f| f.0).collect::<Vec<_>>(),
            [1061, 1055, 1060, 1068, 1069]
        );
        assert_eq!(s.images.len(), 2);
        let (id, dbid, src, thumbs) = &s.images[0];
        assert_eq!((*id, *dbid, *src), (0x64, 0x1122334455667788, 12345));
        assert_eq!(thumbs.len(), 3);
        assert_eq!(thumbs[2].file, ":F1060_1.ithmb");
        assert_eq!(
            (thumbs[2].offset, thumbs[2].size, thumbs[2].width),
            (204_800, 204_800, 320)
        );
        assert_eq!(s.images[1].3[0].file, ":F1061_2.ithmb");
        assert_eq!(
            u32::from_le_bytes(db[0x1C..0x20].try_into().unwrap()),
            0x65,
            "next id"
        );
    }

    fn setup() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        (dir, db)
    }

    fn track(id: u32, path: &str) -> ArtTrack {
        ArtTrack::new(id, id as u64 * 10, path)
    }

    #[test]
    fn build_renders_once_and_shares_identical_covers() {
        let (dir, db) = setup();
        let root = dir.path();
        for (album, colour) in [
            ("A/One", [255, 0, 0]),
            ("A/Two", [255, 0, 0]),
            ("B/Three", [0, 0, 255]),
        ] {
            fs::create_dir_all(root.join("Music").join(album)).unwrap();
            fs::write(
                root.join("Music").join(album).join("cover.jpg"),
                png(400, 400, colour),
            )
            .unwrap();
        }
        fs::create_dir_all(root.join("Music/C/None")).unwrap();
        let tracks = vec![
            track(1, "Music/A/One/01.mp3"),
            track(2, "Music/A/One/02.mp3"),
            track(3, "Music/A/Two/01.mp3"),
            track(4, "Music/B/Three/01.mp3"),
            track(5, "Music/C/None/01.mp3"),
        ];
        let mut noop = |_: &str, _: u64, _: u64| {};
        let r = build(root, &tracks, &db, true, &mut noop).unwrap();
        // red covers are one image; blue another; the folder with no art has none
        assert_eq!(r.links[&1], r.links[&3]);
        assert_ne!(r.links[&1].0, r.links[&4].0);
        assert!(!r.links.contains_key(&5));
        assert_eq!(r.without_art, ["Music/C/None"]);
        let (s, _) = dump_artwork_db(r.artwork_db.as_ref().unwrap()).unwrap();
        assert_eq!(s.images.len(), 2);
        assert_eq!(s.images[0].1, 10, "song dbid is the album's first track");
        let art = root.join(ARTWORK_DIR);
        assert_eq!(
            fs::metadata(art.join("F1060_1.ithmb")).unwrap().len(),
            2 * 204_800
        );
        assert_eq!(
            fs::metadata(art.join("F1061_1.ithmb")).unwrap().len(),
            2 * 6_160
        );

        // a second run reads nothing and renders nothing
        let r2 = build(root, &tracks, &db, true, &mut noop).unwrap();
        assert!(
            r2.logs[0].contains("0 sources read, 0 images to render"),
            "{:?}",
            r2.logs
        );
        assert_eq!(
            fs::metadata(art.join("F1060_1.ithmb")).unwrap().len(),
            2 * 204_800
        );

        // a truncated .ithmb is noticed and everything is redone
        fs::write(art.join("F1060_1.ithmb"), b"").unwrap();
        let r3 = build(root, &tracks, &db, true, &mut noop).unwrap();
        assert!(
            r3.logs.iter().any(|l| l.contains("truncated")),
            "{:?}",
            r3.logs
        );
        assert_eq!(
            fs::metadata(art.join("F1060_1.ithmb")).unwrap().len(),
            2 * 204_800
        );
    }

    #[test]
    fn dry_run_writes_nothing() {
        let (dir, db) = setup();
        let root = dir.path();
        fs::create_dir_all(root.join("Music/A")).unwrap();
        fs::write(root.join("Music/A/cover.png"), png(100, 100, [0, 255, 0])).unwrap();
        let mut noop = |_: &str, _: u64, _: u64| {};
        let r = build(root, &[track(1, "Music/A/01.mp3")], &db, false, &mut noop).unwrap();
        assert!(r.artwork_db.is_none() && r.links.is_empty());
        assert!(!root.join(ARTWORK_DIR).exists());
    }

    #[test]
    fn foreign_ithmb_files_are_replaced() {
        let (dir, db) = setup();
        let root = dir.path();
        let art = root.join(ARTWORK_DIR);
        fs::create_dir_all(&art).unwrap();
        fs::write(art.join("F1060_1.ithmb"), vec![1u8; 1000]).unwrap();
        fs::create_dir_all(root.join("Music/A")).unwrap();
        fs::write(root.join("Music/A/folder.jpg"), png(100, 100, [0, 255, 0])).unwrap();
        let mut noop = |_: &str, _: u64, _: u64| {};
        let r = build(root, &[track(1, "Music/A/01.mp3")], &db, true, &mut noop).unwrap();
        assert!(r.logs.iter().any(|l| l.contains("starting fresh")));
        assert_eq!(
            fs::metadata(art.join("F1060_1.ithmb")).unwrap().len(),
            204_800
        );
        assert_eq!(r.links[&1].0, FIRST_IMAGE_ID);
    }
}

/// `MEDIA_FERRY_ART_DIR=/Volumes/Music/Artist cargo test --release --lib render_library_sample -- --ignored --nocapture`
/// builds artwork for a library folder in a scratch "iPod" (the folder is linked,
/// not copied or written to) and saves the first Cover Flow thumbnails as PNGs
/// in `MEDIA_FERRY_ART_OUT` (default: the system temp folder).
#[cfg(test)]
mod library_sample {
    use super::*;

    #[test]
    #[ignore]
    fn render_library_sample() {
        let src = std::env::var("MEDIA_FERRY_ART_DIR").expect("set MEDIA_FERRY_ART_DIR");
        let out_dir = std::env::var("MEDIA_FERRY_ART_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("media-ferry-art-preview"));
        fs::create_dir_all(&out_dir).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&src, root.join("Music")).unwrap();
        let found = crate::ipod::scan(root, &["Music".to_string()]);
        let tracks: Vec<ArtTrack> = found
            .keys()
            .enumerate()
            .map(|(i, p)| ArtTrack::new(1000 + i as u32, 1 + i as u64, p))
            .collect();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        let t0 = std::time::Instant::now();
        let mut noop = |_: &str, _: u64, _: u64| {};
        let r = build(root, &tracks, &db, true, &mut noop).unwrap();
        println!(
            "{} tracks, {:.1} s",
            tracks.len(),
            t0.elapsed().as_secs_f64()
        );
        for l in &r.logs {
            println!("{l}");
        }
        for d in &r.without_art {
            println!("  no art: {d}");
        }
        let (s, _) = crate::ipod::artwork::dump_artwork_db(r.artwork_db.as_ref().unwrap()).unwrap();
        let art = root.join(ARTWORK_DIR);
        for (id, _, _, thumbs) in s.images.iter().take(6) {
            for t in thumbs {
                let (w, h, row) = format(t.format);
                let data = fs::read(art.join(t.file.trim_start_matches(':'))).unwrap();
                let slot = &data[t.offset as usize..(t.offset + t.size) as usize];
                let img = image::RgbImage::from_fn(w, h, |x, y| {
                    let i = ((y * row + x) * 2) as usize;
                    let v = u16::from_le_bytes([slot[i], slot[i + 1]]);
                    image::Rgb([
                        ((v >> 11) << 3) as u8,
                        (((v >> 5) & 63) << 2) as u8,
                        ((v & 31) << 3) as u8,
                    ])
                });
                img.save(out_dir.join(format!("{id:x}-F{}.png", t.format)))
                    .unwrap();
            }
        }
        println!("previews in {}", out_dir.display());
    }
}
