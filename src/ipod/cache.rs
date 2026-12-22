//! The indexer's cache: one row per audio file on the iPod, stored on the iPod.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/library.py` @ 477c54f (GPL-3.0).
//!
//! Rows keep tag data (so unchanged files are never re-read), the stable track ID
//! and database ID, and play statistics merged back from the device.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use super::tags::TagInfo;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tracks (
    path TEXT PRIMARY KEY,      -- relative to the iPod root, '/'-separated
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    id INTEGER NOT NULL UNIQUE, -- mhit track id (stable)
    dbid INTEGER NOT NULL,      -- mhit 64-bit dbid (stable)
    added INTEGER NOT NULL,     -- unix seconds first seen
    tags TEXT,                  -- json TagInfo, NULL when unreadable
    error TEXT,
    playcount INTEGER NOT NULL DEFAULT 0,
    skipcount INTEGER NOT NULL DEFAULT 0,
    rating INTEGER NOT NULL DEFAULT 0,
    last_played INTEGER NOT NULL DEFAULT 0,
    last_skipped INTEGER NOT NULL DEFAULT 0,
    bookmark INTEGER NOT NULL DEFAULT 0   -- resume position, ms
);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
-- plays counted elsewhere (ListenBrainz), by track id; kept apart from the
-- device's own tally so the two are never added together
CREATE TABLE IF NOT EXISTS remote_plays (
    id INTEGER PRIMARY KEY,
    plays INTEGER NOT NULL DEFAULT 0,
    last_played INTEGER NOT NULL DEFAULT 0
);
";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub id: u32,
    pub dbid: u64,
    pub added: i64,
    pub tags: Option<TagInfo>,
    pub error: Option<String>,
    pub playcount: u32,
    pub skipcount: u32,
    pub rating: u32,
    pub last_played: i64,
    pub last_skipped: i64,
    pub bookmark: u32,
}

/// Identity used to recognise a moved/renamed file.
pub type ContentKey = (u64, String, String, String, u32);

impl Row {
    pub fn content_key(&self) -> ContentKey {
        let t = self.tags.clone().unwrap_or_default();
        (self.size, t.title, t.artist, t.album, t.length_ms / 1000)
    }
}

/// SQLite runs on a copy in the computer's temp folder, and each commit writes the
/// whole file back to the iPod (temp file + rename). macOS's FSKit FAT driver
/// refuses SQLite's rollback journal ("attempt to write a readonly database"),
/// and one sequential write is also faster over USB than many small ones.
pub struct Cache {
    db: Connection,
    device: PathBuf,
    local: PathBuf,
}

impl Cache {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let local = local_copy_path();
        if path.is_file() {
            std::fs::copy(path, &local)
                .with_context(|| format!("copying {} to {}", path.display(), local.display()))?;
        }
        let opened = (|| -> Result<Connection> {
            let db = Connection::open(&local)?;
            db.execute_batch(SCHEMA)?;
            db.execute_batch("BEGIN")?;
            Ok(db)
        })();
        match opened {
            Ok(db) => Ok(Self {
                db,
                device: path.to_path_buf(),
                local,
            }),
            Err(e) => {
                remove_local(&local);
                Err(e)
            }
        }
    }

    /// Commit, and save the cache to the iPod.
    pub fn commit(&self) -> Result<()> {
        self.db.execute_batch("COMMIT")?;
        let saved = self.save();
        self.db.execute_batch("BEGIN")?;
        saved
    }

    pub fn close(self) -> Result<()> {
        self.db.execute_batch("COMMIT")?;
        self.save()
    }

    fn save(&self) -> Result<()> {
        let bytes = std::fs::read(&self.local)?;
        let tmp = self.device.with_extension("sqlite-new");
        // synced through the handle that wrote it: Windows refuses a read-only one
        std::fs::File::create(&tmp)
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, &bytes)?;
                f.sync_all()
            })
            .and_then(|_| std::fs::rename(&tmp, &self.device))
            .with_context(|| format!("saving the iPod cache to {}", self.device.display()))?;
        Ok(())
    }

    /// The open connection, for other tables kept in the same file (artwork).
    pub fn conn(&self) -> &Connection {
        &self.db
    }

    pub fn get_meta(&self, key: &str) -> Option<serde_json::Value> {
        self.db
            .query_row("SELECT value FROM meta WHERE key=?", [key], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
    }

    pub fn set_meta(&self, key: &str, value: serde_json::Value) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta VALUES (?,?)",
            params![key, value.to_string()],
        )?;
        Ok(())
    }

    pub fn rows(&self) -> Result<BTreeMap<String, Row>> {
        let mut stmt = self.db.prepare(
            "SELECT path,size,mtime,id,dbid,added,tags,error,playcount,skipcount,\
             rating,last_played,last_skipped,bookmark FROM tracks",
        )?;
        let rows = stmt.query_map([], |r| {
            let tags: Option<String> = r.get(6)?;
            Ok(Row {
                path: r.get(0)?,
                size: r.get::<_, i64>(1)? as u64,
                mtime: r.get(2)?,
                id: r.get::<_, i64>(3)? as u32,
                dbid: r.get::<_, i64>(4)? as u64,
                added: r.get(5)?,
                tags: tags.and_then(|s| serde_json::from_str(&s).ok()),
                error: r.get(7)?,
                playcount: r.get::<_, i64>(8)? as u32,
                skipcount: r.get::<_, i64>(9)? as u32,
                rating: r.get::<_, i64>(10)? as u32,
                last_played: r.get(11)?,
                last_skipped: r.get(12)?,
                bookmark: r.get::<_, i64>(13)? as u32,
            })
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let row = row?;
            out.insert(row.path.clone(), row);
        }
        Ok(out)
    }

    pub fn put(&self, row: &Row) -> Result<()> {
        let tags = row
            .tags
            .as_ref()
            .map(|t| serde_json::to_string(t).unwrap_or_default());
        self.db.execute(
            "INSERT OR REPLACE INTO tracks VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                row.path,
                row.size as i64,
                row.mtime,
                row.id as i64,
                row.dbid as i64,
                row.added,
                tags,
                row.error,
                row.playcount as i64,
                row.skipcount as i64,
                row.rating as i64,
                row.last_played,
                row.last_skipped,
                row.bookmark as i64,
            ],
        )?;
        Ok(())
    }

    /// ListenBrainz plays and last-played time by track id.
    pub fn remote_plays(&self) -> Result<HashMap<u32, (u32, i64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT id,plays,last_played FROM remote_plays")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u32,
                (r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)?),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replace every stored ListenBrainz figure.
    pub fn set_remote_plays(&self, plays: &HashMap<u32, (u32, i64)>) -> Result<()> {
        self.db.execute("DELETE FROM remote_plays", [])?;
        let mut stmt = self.db.prepare("INSERT INTO remote_plays VALUES (?,?,?)")?;
        for (id, (n, last)) in plays {
            stmt.execute(params![*id as i64, *n as i64, last])?;
        }
        Ok(())
    }

    pub fn delete(&self, path: &str) -> Result<()> {
        self.db.execute("DELETE FROM tracks WHERE path=?", [path])?;
        Ok(())
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        // Windows does not delete a file that is still open
        if let Ok(nothing) = Connection::open_in_memory() {
            drop(std::mem::replace(&mut self.db, nothing));
        }
        remove_local(&self.local);
    }
}

fn local_copy_path() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "media-ferry-ipod-{}-{}-{}.sqlite",
        std::process::id(),
        now(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn remove_local(local: &Path) {
    let _ = std::fs::remove_file(local);
    let _ = std::fs::remove_file(local.with_extension("sqlite-journal"));
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".walkman-sync/ipod.sqlite");
        let cache = Cache::open(&path).unwrap();
        let row = Row {
            path: "Music/A/B/01.mp3".into(),
            size: 123,
            mtime: 1_700_000_000,
            id: 1000,
            dbid: u64::MAX >> 1,
            added: 1_700_000_001,
            tags: Some(TagInfo {
                title: "Song".into(),
                ..Default::default()
            }),
            playcount: 4,
            rating: 80,
            ..Default::default()
        };
        cache.put(&row).unwrap();
        cache
            .set_meta("guid", serde_json::json!("000A27001234ABCD"))
            .unwrap();
        cache.close().unwrap();
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.rows().unwrap()["Music/A/B/01.mp3"], row);
        assert_eq!(cache.get_meta("guid").unwrap(), "000A27001234ABCD");
        cache.delete("Music/A/B/01.mp3").unwrap();
        assert!(cache.rows().unwrap().is_empty());
    }

    fn row(path: &str, id: u32) -> Row {
        Row {
            path: path.into(),
            size: 1,
            id,
            dbid: id as u64,
            ..Default::default()
        }
    }

    fn probe(dir: &Path) {
        let path = dir.join(".walkman-sync/ipod.sqlite");
        let cache = Cache::open(&path).unwrap();
        let local = cache.local.clone();
        cache.put(&row("Music/a.mp3", 1000)).unwrap();
        cache.commit().unwrap();
        cache.put(&row("Music/b.mp3", 1001)).unwrap();
        drop(cache); // not committed: the iPod keeps the last commit
        assert!(!local.exists(), "local copy removed");
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.rows().unwrap().len(), 1);
        cache.put(&row("Music/b.mp3", 1001)).unwrap();
        cache.close().unwrap();
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.rows().unwrap().len(), 2);
        drop(cache);
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with("._"))
            .collect();
        assert_eq!(
            names,
            ["ipod.sqlite"],
            "no journal or temp file on the iPod"
        );
    }

    #[test]
    fn commits_reach_the_device_file() {
        probe(tempfile::tempdir().unwrap().path());
    }

    /// `MEDIA_FERRY_PROBE_DIR=/Volumes/IPOD cargo test cache_on_real_volume -- --ignored`
    /// runs the same check on a real (e.g. FAT) volume, in a scratch folder it removes.
    #[test]
    #[ignore]
    fn cache_on_real_volume() {
        let base = std::env::var("MEDIA_FERRY_PROBE_DIR").expect("set MEDIA_FERRY_PROBE_DIR");
        let dir = Path::new(&base).join(format!(".walkman-sync-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let result = std::panic::catch_unwind(|| probe(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        result.unwrap();
    }
}
