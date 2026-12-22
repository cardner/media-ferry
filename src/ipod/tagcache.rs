//! RockWheel's library database (`/.rockbox/database_*.tcd`), read and
//! rated from the computer.
//!
//! RockWheel keeps the ratings and play counts of sideloaded songs (all of
//! this app's music on a RockWheel iPod) only here: it sends nothing back to
//! the computer for them. Layout (RockWheel `apps/tagcache.c`, format 3):
//!
//! - `database_idx.tcd`: a master header, then one fixed-size entry per song.
//!   The header records its own size and the entry size ("so other formats
//!   can read the statistics"). An entry is `int32 tag_seek[TAG_COUNT]` then
//!   `int32 flag`. A numeric tag (rating, play count) is the value itself; a
//!   string tag is an offset into `database_<tag>.tcd`.
//! - `database_<tag>.tcd`: a 12-byte header, then entries of
//!   `int32 length, int32 idx_id, char data[length]`.
//!
//! The statistics keep their places across formats (`tagcache.h`), so
//! `TAG_RATING` is index 16 for any entry size this module accepts.
//!
//! A rating changed here is written as the firmware's own `write_index()`
//! does: the value, plus `FLAG_DIRTYNUM`. Only do it while the iPod is in USB
//! mode (its disk is then the computer's); RockWheel loads the file again
//! when it leaves USB mode.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

const TAG_ARTIST: usize = 0;
const TAG_ALBUM: usize = 1;
const TAG_TITLE: usize = 3;
const TAG_FILENAME: usize = 4;
const TAG_ALBUMARTIST: usize = 7;
const TAG_PLAYCOUNT: usize = 15;
const TAG_RATING: usize = 16;
const TAG_LASTPLAYED: usize = 18;
const TAG_LASTELAPSED: usize = 21;

const FLAG_DELETED: i32 = 0x0001;
const FLAG_DIRTYNUM: i32 = 0x0004;

/// `0x52574400 | format` ("RWD" + format): RockWheel's own databases.
const MAGIC_RW: u32 = 0x5257_4400;
const MASTER_HEADER_MIN: usize = 32;

/// Ratings run 0..10 (half stars); 10 is 5 stars.
pub const MAX_RATING: u32 = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// Position in `database_idx.tcd`.
    pub index: usize,
    /// Root-relative, '/'-separated: `Music/Artist/Album/01 x.flac`.
    pub path: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub title: String,
    /// 0..=10.
    pub rating: u32,
    pub playcount: u32,
    /// Local seconds, as RockWheel keeps it; 0 when never played.
    pub last_played: i64,
    /// Where a podcast or a book was left, in ms; 0 at its start or end.
    pub position_ms: u32,
}

pub struct Db {
    idx_path: PathBuf,
    bytes: Vec<u8>,
    header_size: usize,
    entry_size: usize,
    /// Size and mtime of the file as read, so a write never lands on a newer one.
    stamp: (u64, Option<std::time::SystemTime>),
    pub entries: Vec<Entry>,
}

fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    b.get(at..at + 4)
        .map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rockbox_dir(root: &Path) -> Option<PathBuf> {
    crate::walkman::child_named(root, ".rockbox")
}

/// Whether the iPod has a RockWheel library database to read.
pub fn exists(root: &Path) -> bool {
    rockbox_dir(root).is_some_and(|d| d.join("database_idx.tcd").is_file())
}

/// `/<HDD0>/Music/x.flac` -> `Music/x.flac` (the volume name RockWheel puts first).
fn root_relative(name: &str) -> String {
    let trimmed = name.trim_start_matches('/');
    let rest = match trimmed.strip_prefix('<') {
        Some(after) => after.split_once(">/").map(|(_, r)| r).unwrap_or(after),
        None => trimmed,
    };
    rest.to_string()
}

struct TagFile(Vec<u8>);

impl TagFile {
    fn open(dir: &Path, tag: usize) -> Option<Self> {
        fs::read(dir.join(format!("database_{tag}.tcd")))
            .ok()
            .map(TagFile)
    }
    fn get(&self, offset: i32) -> String {
        let at = offset as usize;
        let (Some(len), Some(_)) = (i32_at(&self.0, at), i32_at(&self.0, at + 4)) else {
            return String::new();
        };
        let start = at + 8;
        let end = start.saturating_add(len.max(0) as usize).min(self.0.len());
        let raw = self.0.get(start..end).unwrap_or_default();
        let raw = raw.split(|b| *b == 0).next().unwrap_or_default();
        String::from_utf8_lossy(raw).into_owned()
    }
}

impl Db {
    pub fn open(root: &Path) -> Result<Self> {
        let dir = rockbox_dir(root).context("no .rockbox folder on the iPod")?;
        let idx_path = dir.join("database_idx.tcd");
        let meta = fs::metadata(&idx_path).with_context(|| format!("{}", idx_path.display()))?;
        let bytes = fs::read(&idx_path).with_context(|| format!("{}", idx_path.display()))?;
        let field = |n: usize| i32_at(&bytes, n * 4).unwrap_or(0);
        let magic = field(0) as u32;
        ensure!(
            magic & 0xffff_ff00 == MAGIC_RW,
            "{}: not a RockWheel library database (magic {magic:#x})",
            idx_path.display()
        );
        let count = field(2).max(0) as usize;
        let header_size = field(6).max(0) as usize;
        let entry_size = field(7).max(0) as usize;
        if header_size < MASTER_HEADER_MIN
            || entry_size < (TAG_LASTPLAYED + 2) * 4
            || entry_size % 4 != 0
            || header_size + count * entry_size > bytes.len()
        {
            bail!(
                "{}: unexpected layout (header {header_size}, entry {entry_size}, {count} entries, {} bytes)",
                idx_path.display(),
                bytes.len()
            );
        }
        let strings: Vec<Option<TagFile>> = [
            TAG_ARTIST,
            TAG_ALBUM,
            2,
            TAG_TITLE,
            TAG_FILENAME,
            5,
            6,
            TAG_ALBUMARTIST,
        ]
        .iter()
        .map(|&t| {
            if matches!(t, 2 | 5 | 6) {
                None
            } else {
                TagFile::open(&dir, t)
            }
        })
        .collect();
        let text = |tag: usize, seek: i32| {
            strings
                .get(tag)
                .and_then(|f| f.as_ref())
                .map(|f| f.get(seek))
                .unwrap_or_default()
        };
        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            let base = header_size + index * entry_size;
            let seek = |tag: usize| i32_at(&bytes, base + tag * 4).unwrap_or(0);
            let flag = i32_at(&bytes, base + entry_size - 4).unwrap_or(0);
            if flag & FLAG_DELETED != 0 {
                continue;
            }
            let path = root_relative(&text(TAG_FILENAME, seek(TAG_FILENAME)));
            if path.is_empty() {
                continue;
            }
            entries.push(Entry {
                index,
                path,
                artist: text(TAG_ARTIST, seek(TAG_ARTIST)),
                album: text(TAG_ALBUM, seek(TAG_ALBUM)),
                album_artist: text(TAG_ALBUMARTIST, seek(TAG_ALBUMARTIST)),
                title: text(TAG_TITLE, seek(TAG_TITLE)),
                rating: (seek(TAG_RATING).max(0) as u32).min(MAX_RATING),
                playcount: seek(TAG_PLAYCOUNT).max(0) as u32,
                last_played: seek(TAG_LASTPLAYED).max(0) as i64,
                // the flag is the last field: a short entry has no place
                position_ms: if entry_size >= (TAG_LASTELAPSED + 2) * 4 {
                    seek(TAG_LASTELAPSED).max(0) as u32
                } else {
                    0
                },
            });
        }
        Ok(Db {
            idx_path,
            stamp: (meta.len(), meta.modified().ok()),
            bytes,
            header_size,
            entry_size,
            entries,
        })
    }

    /// Set an entry's rating (0..=10) in memory; `save` writes it.
    pub fn set_rating(&mut self, index: usize, rating: u32) {
        let base = self.header_size + index * self.entry_size;
        let rating = rating.min(MAX_RATING) as i32;
        let flag_at = base + self.entry_size - 4;
        let flag = i32_at(&self.bytes, flag_at).unwrap_or(0) | FLAG_DIRTYNUM;
        self.bytes[base + TAG_RATING * 4..base + TAG_RATING * 4 + 4]
            .copy_from_slice(&rating.to_le_bytes());
        self.bytes[flag_at..flag_at + 4].copy_from_slice(&flag.to_le_bytes());
        if let Some(e) = self.entries.iter_mut().find(|e| e.index == index) {
            e.rating = rating as u32;
        }
    }

    /// Write the database back: a copy of the old file goes to `backup`
    /// first, then a temporary file replaces it. Refuses when the file
    /// changed since `open`.
    pub fn save(&self, backup: &Path) -> Result<()> {
        let meta = fs::metadata(&self.idx_path)?;
        ensure!(
            (meta.len(), meta.modified().ok()) == self.stamp,
            "{} changed since it was read; not written",
            self.idx_path.display()
        );
        if let Some(dir) = backup.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::copy(&self.idx_path, backup)
            .with_context(|| format!("backup to {}", backup.display()))?;
        let tmp = self.idx_path.with_extension("media-ferry-new");
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&self.bytes)?;
            f.sync_all()?;
            fs::rename(&tmp, &self.idx_path)
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("writing {}", self.idx_path.display()));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tiny RockWheel database: songs as (path, artist, title, rating).
    pub fn fixture(root: &Path, songs: &[(&str, &str, &str, u32)]) {
        let dir = root.join(".rockbox");
        fs::create_dir_all(&dir).unwrap();
        let entry_size = 26 * 4;
        let mut tagfiles: std::collections::HashMap<usize, Vec<u8>> = Default::default();
        let mut idx = Vec::new();
        let magic = (MAGIC_RW | 3) as i32;
        for v in [magic, 0, songs.len() as i32, 1, 2, 0, 32, entry_size] {
            idx.extend_from_slice(&v.to_le_bytes());
        }
        let mut put = |tag: usize, text: &str, id: usize| -> i32 {
            let f = tagfiles.entry(tag).or_insert_with(|| {
                let mut h = Vec::new();
                for v in [magic, 0, 0] {
                    h.extend_from_slice(&v.to_le_bytes());
                }
                h
            });
            let off = f.len() as i32;
            let mut data = text.as_bytes().to_vec();
            data.push(0);
            f.extend_from_slice(&(data.len() as i32).to_le_bytes());
            f.extend_from_slice(&(id as i32).to_le_bytes());
            f.extend_from_slice(&data);
            off
        };
        for (i, (path, artist, title, rating)) in songs.iter().enumerate() {
            let mut seek = [0i32; 25];
            seek[TAG_ARTIST] = put(TAG_ARTIST, artist, i);
            seek[TAG_ALBUM] = put(TAG_ALBUM, "Album", i);
            seek[TAG_TITLE] = put(TAG_TITLE, title, i);
            seek[TAG_FILENAME] = put(TAG_FILENAME, &format!("/<HDD0>/{path}"), i);
            seek[TAG_ALBUMARTIST] = put(TAG_ALBUMARTIST, artist, i);
            seek[TAG_RATING] = *rating as i32;
            seek[TAG_PLAYCOUNT] = 3;
            for v in seek {
                idx.extend_from_slice(&v.to_le_bytes());
            }
            idx.extend_from_slice(&0x100i32.to_le_bytes());
        }
        fs::write(dir.join("database_idx.tcd"), idx).unwrap();
        for (tag, bytes) in tagfiles {
            fs::write(dir.join(format!("database_{tag}.tcd")), bytes).unwrap();
        }
    }

    #[test]
    fn reads_and_rates_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture(
            root,
            &[
                ("Music/A/1.flac", "Ann", "One", 0),
                ("Music/A/2.flac", "Ann", "Two", 10),
            ],
        );
        let mut db = Db::open(root).unwrap();
        assert_eq!(db.entries.len(), 2);
        assert_eq!(db.entries[0].path, "Music/A/1.flac");
        assert_eq!(
            (
                db.entries[1].artist.as_str(),
                db.entries[1].title.as_str(),
                db.entries[1].rating
            ),
            ("Ann", "Two", 10)
        );
        assert_eq!(db.entries[0].playcount, 3);
        db.set_rating(0, 10);
        db.save(&root.join("bak/idx.prev")).unwrap();
        let again = Db::open(root).unwrap();
        assert_eq!(again.entries[0].rating, 10);
        assert!(root.join("bak/idx.prev").is_file());
        // the flag says the numbers were changed, as the firmware marks them
        let bytes = fs::read(root.join(".rockbox/database_idx.tcd")).unwrap();
        let flag = i32_at(&bytes, 32 + 104 - 4).unwrap();
        assert_eq!(flag, 0x100 | FLAG_DIRTYNUM);
    }

    #[test]
    fn refuses_a_file_changed_since_it_was_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture(root, &[("Music/A/1.flac", "Ann", "One", 0)]);
        let mut db = Db::open(root).unwrap();
        fixture(
            root,
            &[
                ("Music/A/1.flac", "Ann", "One", 4),
                ("Music/A/2.flac", "Ann", "Two", 0),
            ],
        );
        db.set_rating(0, 10);
        assert!(db.save(&root.join("bak")).is_err());
    }

    #[test]
    fn rejects_other_databases() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".rockbox")).unwrap();
        fs::write(
            tmp.path().join(".rockbox/database_idx.tcd"),
            [0x10, 0x48, 0x43, 0x54, 0, 0, 0, 0],
        )
        .unwrap();
        assert!(Db::open(tmp.path()).is_err());
        assert_eq!(root_relative("/<HDD0>/Music/x.flac"), "Music/x.flac");
        assert_eq!(root_relative("/Music/x.flac"), "Music/x.flac");
    }
}
