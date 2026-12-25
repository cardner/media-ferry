//! Persistent source + dest file catalog.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::keys;
use crate::manifest;
use crate::paths;
use crate::podcast::{Episode, OnPlayer};
use crate::storage::{self, volume};
use crate::util::clock;

/// A progress callback: message, done, total.
pub type ProgressFn<'a> = &'a mut dyn FnMut(&str, usize, usize);

pub const KIND_SOURCE: &str = "source";
pub const KIND_INTERNAL: &str = "internal";
pub const KIND_SD: &str = "sd";
pub const MTIME_TOLERANCE: f64 = 2.0;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS volumes (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    serial TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    last_root TEXT NOT NULL DEFAULT '',
    scanned_at REAL NOT NULL DEFAULT 0,
    UNIQUE (kind, serial)
);
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY,
    volume_id INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    rel TEXT NOT NULL,
    rel_fold TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime REAL NOT NULL,
    content_key TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    album TEXT NOT NULL DEFAULT '',
    track_no INTEGER NOT NULL DEFAULT 0,
    suffix TEXT NOT NULL DEFAULT '',
    seen_at REAL NOT NULL DEFAULT 0,
    UNIQUE (volume_id, rel_fold)
);
CREATE TABLE IF NOT EXISTS dirs (
    volume_id INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    rel_fold TEXT NOT NULL,
    mtime REAL NOT NULL,
    rel TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (volume_id, rel_fold)
);
-- Which library file each track on a Zune is (a Zune has no paths): its
-- device handle, the library rel, and the content key and size it was synced
-- from. `adopted` marks tracks that were on the Zune already and matched a
-- library file by their tags.
CREATE TABLE IF NOT EXISTS zune_objects (
    serial TEXT NOT NULL,
    handle INTEGER NOT NULL,
    rel TEXT NOT NULL,
    content_key TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    adopted INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL DEFAULT '',
    track_no INTEGER NOT NULL DEFAULT 0,
    format INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (serial, handle)
);
CREATE TABLE IF NOT EXISTS zune_playlists (
    serial TEXT NOT NULL,
    name TEXT NOT NULL,
    handle INTEGER NOT NULL,
    PRIMARY KEY (serial, name)
);
CREATE TABLE IF NOT EXISTS zune_plays (
    serial TEXT NOT NULL,
    handle INTEGER NOT NULL,
    plays INTEGER NOT NULL,
    PRIMARY KEY (serial, handle)
);
-- Podcast episodes, by podcast id (`podcast::store`). `id` is the guid an
-- episode was first seen with and never changes; `guid` is its feed's latest.
-- `played` and `position_ms` are shared by every player.
CREATE TABLE IF NOT EXISTS podcast_episodes (
    show TEXT NOT NULL,
    id TEXT NOT NULL,
    guid TEXT NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    published INTEGER NOT NULL DEFAULT 0,
    feed_order INTEGER NOT NULL DEFAULT 0,
    length_s INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL DEFAULT 0,
    in_feed INTEGER NOT NULL DEFAULT 1,
    first_seen INTEGER NOT NULL DEFAULT 0,
    file TEXT NOT NULL DEFAULT '',
    file_size INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    played INTEGER NOT NULL DEFAULT 0,
    position_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (show, id)
);
-- Which episodes are on each player, and its play count and position for each
-- when last read, to tell what has been played since.
CREATE TABLE IF NOT EXISTS podcast_on_player (
    serial TEXT NOT NULL,
    show TEXT NOT NULL,
    episode TEXT NOT NULL,
    object TEXT NOT NULL DEFAULT '',
    plays INTEGER NOT NULL DEFAULT 0,
    position_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (serial, show, episode)
);
CREATE TABLE IF NOT EXISTS codecs (
    content_key TEXT PRIMARY KEY,
    codec TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS files_key ON files(content_key) WHERE content_key != '';
CREATE INDEX IF NOT EXISTS files_tags ON files(artist, title) WHERE artist != '' AND title != '';
"#;

/// Columns added after the first catalogs were made: table, column, and how it
/// is declared. `SCHEMA` leaves a table that already exists as it is, so
/// `upgrade` adds these.
const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    // An older catalog's folder list may be missing folders, so it is not
    // trusted (no `dirs_complete:` flag) until a walk rewrites it.
    ("dirs", "rel", "TEXT NOT NULL DEFAULT ''"),
    ("files", "album_artist", "TEXT NOT NULL DEFAULT ''"),
    ("files", "genre", "TEXT NOT NULL DEFAULT ''"),
    ("files", "year", "INTEGER NOT NULL DEFAULT 0"),
    ("files", "tags_v", "INTEGER NOT NULL DEFAULT 0"),
    ("files", "length_ms", "INTEGER NOT NULL DEFAULT 0"),
    // The format of each track on a Zune: 0 until the Zune is listed again.
    ("zune_objects", "format", "INTEGER NOT NULL DEFAULT 0"),
];

/// How long a query waits for another connection's lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `Catalog::open` waits for another opener that is creating or
/// upgrading the catalog, which takes a while for a large one.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(30);

static LIBRARY_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts this process's writes to library (source) rows: a value derived
/// from them, such as `likes::LibraryIndex::from_catalog`, is stale once it
/// changes. Writes from another process show in the volume's `scanned_at` /
/// `file_count` instead.
pub fn library_generation() -> u64 {
    LIBRARY_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

fn bump_library_generation() {
    LIBRARY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// `content_key != ''` repeats the partial `files_key` index's condition so
/// SQLite can use it: with a bare `content_key = ?` every call scans the whole
/// table (the Zune plan runs this once per library file).
const LENGTH_MS_SQL: &str = "SELECT length_ms FROM files WHERE content_key = ? \
     AND content_key != '' AND length_ms > 0 LIMIT 1";

#[derive(Clone, Debug, Default)]
pub struct RefreshStats {
    pub added: u32,
    pub updated: u32,
    pub removed: u32,
    pub unchanged: u32,
    pub keyed: u32,
    /// The library folder had no music in it, so the catalog was left as it was.
    pub nothing_found: bool,
}

#[derive(Clone, Debug)]
pub struct VolumeInfo {
    pub id: i64,
    pub kind: String,
    pub serial: String,
    pub label: String,
    pub last_root: String,
    pub scanned_at: f64,
    pub file_count: i64,
    pub key_count: i64,
}

/// One track on a Zune and the library file it is (see `zune_objects`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZuneObject {
    pub handle: u32,
    pub rel: String,
    pub content_key: String,
    pub size: u64,
    pub adopted: bool,
    pub title: String,
    pub track_no: u16,
    /// Its format on the Zune (MTP code), 0 when not read yet.
    pub format: u16,
}

#[derive(Clone, Debug, Default)]
pub struct FileRow {
    pub rel: String,
    pub size: u64,
    pub mtime: f64,
    pub content_key: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub track_no: i32,
    pub suffix: String,
    pub album_artist: String,
    pub genre: String,
    pub year: i32,
}

/// Rows read with an older tag reader are read again on a full library
/// re-index. 1: album artist, genre and year. 2: tags of M4A, WAV, AIFF and
/// DSD files (`keys::LOFTY_TAGGED`), which were left untagged before.
/// 3: the length of formats a Zune gets converted (`keys::CONVERTED`), for
/// the converted size.
pub const TAGS_VERSION: i32 = 3;

#[derive(Clone, Copy, Debug)]
pub struct RefreshOpts {
    pub walk: bool,
    pub enrich: bool,
    /// Library only: skip reading files in folders whose modified time has not
    /// changed since the last walk. Misses files edited in place.
    pub fast: bool,
}

impl Default for RefreshOpts {
    fn default() -> Self {
        Self {
            walk: true,
            enrich: true,
            fast: false,
        }
    }
}

pub struct Catalog {
    pub path: PathBuf,
    db: Connection,
}

impl Catalog {
    pub fn open(path: Option<&Path>) -> rusqlite::Result<Self> {
        let _span = crate::trace::span("catalog.open");
        let path = path
            .map(|p| p.to_path_buf())
            .unwrap_or_else(paths::catalog_path);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(&path)?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.execute_batch("PRAGMA foreign_keys = ON;")?;
        set_wal(&db)?;
        db.execute_batch("PRAGMA synchronous=NORMAL;")?;
        let cat = Self { path, db };
        if !cat.is_current()? {
            cat.upgrade()?;
        }
        Ok(cat)
    }

    /// Whether the catalog has everything `upgrade` adds. Only reads, so an
    /// ordinary open does not wait for a writer.
    fn is_current(&self) -> rusqlite::Result<bool> {
        let mut stmt = self.db.prepare("SELECT name FROM sqlite_master")?;
        let have: HashSet<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if !schema_names().all(|name| have.contains(name)) {
            return Ok(false);
        }
        for (table, column, _) in ADDED_COLUMNS {
            if !self.has_column(table, column)? {
                return Ok(false);
            }
        }
        self.rels_canonical()
    }

    /// Create or upgrade the catalog in one transaction that takes the write
    /// lock first. Openers that arrive together go one at a time, and each
    /// looks at what is missing only once it has the lock.
    fn upgrade(&self) -> rusqlite::Result<()> {
        self.db.busy_timeout(UPGRADE_TIMEOUT)?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        for (table, column, decl) in ADDED_COLUMNS {
            if !self.has_column(table, column)? {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
            }
        }
        let rels_changed = !self.rels_canonical()?;
        if rels_changed {
            self.migrate_rels()?;
        }
        tx.commit()?;
        if rels_changed {
            bump_library_generation();
        }
        self.db.busy_timeout(BUSY_TIMEOUT)
    }

    fn has_column(&self, table: &str, column: &str) -> rusqlite::Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
            params![table, column],
            |row| row.get(0),
        )
    }

    /// Whether `migrate_rels` has run.
    fn rels_canonical(&self) -> rusqlite::Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'rel_canonical' AND value = '1')",
            [],
            |row| row.get(0),
        )
    }

    /// Rewrite `rel` / `rel_fold` to the canonical form. Keys, tags, size, and
    /// mtime stay so an already indexed library is not re-read. Runs inside
    /// `upgrade`'s transaction.
    fn migrate_rels(&self) -> rusqlite::Result<()> {
        let mut stmt = self
            .db
            .prepare("SELECT id, volume_id, rel, rel_fold, content_key FROM files")?;
        let existing: Vec<(i64, i64, String, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        let mut desired: HashMap<(i64, String), Vec<i64>> = HashMap::new();
        let mut plan: Vec<(i64, String, String, String)> = Vec::new();
        for (id, volume_id, rel, rel_fold, key) in &existing {
            let display = storage::display_rel(rel);
            let fold = storage::fold_rel(rel);
            desired
                .entry((*volume_id, fold.clone()))
                .or_default()
                .push(*id);
            if display != *rel || fold != *rel_fold {
                plan.push((*id, display, fold, key.clone()));
            }
        }
        let mut skip: HashSet<i64> = HashSet::new();
        for ids in desired.values() {
            if ids.len() < 2 {
                continue;
            }
            // Two stored rows already share a canonical path. Moving either one
            // would violate UNIQUE or drop a key, so leave the group as stored.
            skip.extend(ids.iter().copied());
        }
        for (id, _, _, _) in &plan {
            if skip.contains(id) {
                continue;
            }
            self.db.execute(
                "UPDATE files SET rel_fold = ? WHERE id = ?",
                params![format!("\u{1}{id}"), id],
            )?;
        }
        for (id, display, fold, _) in &plan {
            if skip.contains(id) {
                continue;
            }
            self.db.execute(
                "UPDATE files SET rel = ?, rel_fold = ? WHERE id = ?",
                params![display, fold, id],
            )?;
        }
        self.db.execute(
            "INSERT INTO meta(key, value) VALUES ('rel_canonical', '1') \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        Ok(())
    }

    fn checkpoint(&self) {
        let _ = self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    pub fn volume_for_kind(&self, kind: &str) -> Option<VolumeInfo> {
        self.db
            .query_row(
                "SELECT v.*, \
                 (SELECT COUNT(*) FROM files WHERE volume_id = v.id) AS file_count, \
                 (SELECT COUNT(*) FROM files WHERE volume_id = v.id AND content_key != '') AS key_count \
                 FROM volumes v WHERE kind = ? ORDER BY scanned_at DESC LIMIT 1",
                params![kind],
                row_volume,
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn volume_for_root(&self, kind: &str, root: &str) -> Option<VolumeInfo> {
        let serial = if kind == KIND_SOURCE {
            volume::source_serial(root)
        } else {
            storage::serial(root)
        };
        self.db
            .query_row(
                "SELECT v.*, \
                 (SELECT COUNT(*) FROM files WHERE volume_id = v.id) AS file_count, \
                 (SELECT COUNT(*) FROM files WHERE volume_id = v.id AND content_key != '') AS key_count \
                 FROM volumes v WHERE kind = ? AND serial = ?",
                params![kind, serial],
                row_volume,
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn coverage(
        &self,
        internal_root: &str,
        sd_root: &str,
    ) -> HashMap<String, Option<VolumeInfo>> {
        let mut map = HashMap::new();
        map.insert(KIND_SOURCE.to_string(), self.volume_for_kind(KIND_SOURCE));
        map.insert(
            KIND_INTERNAL.to_string(),
            if internal_root.is_empty() {
                None
            } else {
                self.volume_for_root(KIND_INTERNAL, internal_root)
            },
        );
        map.insert(
            KIND_SD.to_string(),
            if sd_root.is_empty() {
                None
            } else {
                self.volume_for_root(KIND_SD, sd_root)
            },
        );
        map
    }

    pub fn files_for(&self, kind: &str, root: Option<&str>) -> Vec<FileRow> {
        let mut span = crate::trace::span("catalog.files_for");
        let rows = self.files_for_inner(kind, root);
        span.rows(rows.len());
        rows
    }

    fn files_for_inner(&self, kind: &str, root: Option<&str>) -> Vec<FileRow> {
        let info = match root {
            Some(r) => self.volume_for_root(kind, r),
            None => self.volume_for_kind(kind),
        };
        let Some(info) = info else {
            return Vec::new();
        };
        let mut stmt = self
            .db
            .prepare(
                "SELECT rel, size, mtime, content_key, artist, title, album, track_no, suffix, \
                 album_artist, genre, year FROM files WHERE volume_id = ?",
            )
            .unwrap();
        stmt.query_map(params![info.id], |row| {
            Ok(FileRow {
                rel: row.get(0)?,
                size: row.get::<_, i64>(1)? as u64,
                mtime: row.get(2)?,
                content_key: row.get(3)?,
                artist: row.get(4)?,
                title: row.get(5)?,
                album: row.get(6)?,
                track_no: row.get(7)?,
                suffix: row.get(8)?,
                album_artist: row.get(9)?,
                genre: row.get(10)?,
                year: row.get(11)?,
            })
        })
        .unwrap()
        .filter_map(|r| r.ok())
        .collect()
    }

    pub fn confirm_live(&self, kind: &str, path: &str) -> (bool, String) {
        if path.is_empty() {
            return (false, "no destination set".into());
        }
        if !storage::isdir(path) {
            return (false, "destination is not connected".into());
        }
        let live = storage::serial(path);
        let info = self.volume_for_root(kind, path);
        match info {
            None => (true, String::new()),
            Some(info) if info.serial.is_empty() => (true, String::new()),
            Some(info) if info.serial != live => (
                false,
                format!(
                    "{kind} path {path} is a different volume (catalog {}, live {live}) — refusing to write",
                    info.serial
                ),
            ),
            Some(_) => (true, String::new()),
        }
    }

    pub fn should_skip_dest_walk(&self, kind: &str, path: &str) -> bool {
        let (ok, _) = self.confirm_live(kind, path);
        if !ok {
            return false;
        }
        self.volume_for_root(kind, path)
            .map(|v| v.file_count > 0)
            .unwrap_or(false)
    }

    fn ensure_volume(&self, kind: &str, root: &str) -> rusqlite::Result<i64> {
        let (serial, label) = if kind == KIND_SOURCE {
            (volume::source_serial(root), "library".to_string())
        } else {
            (storage::serial(root), storage::label(root))
        };
        if let Some(id) = self
            .db
            .query_row(
                "SELECT id FROM volumes WHERE kind = ? AND serial = ?",
                params![kind, serial],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            self.db.execute(
                "UPDATE volumes SET last_root = ?, label = ? WHERE id = ?",
                params![root, label, id],
            )?;
            return Ok(id);
        }
        self.db.execute(
            "INSERT INTO volumes(kind, serial, label, last_root) VALUES (?, ?, ?, ?)",
            params![kind, serial, label, root],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn refresh_source(
        &mut self,
        source_dir: &str,
        opts: RefreshOpts,
        progress: Option<ProgressFn<'_>>,
    ) -> RefreshStats {
        let _span = crate::trace::span("catalog.refresh_source");
        let stats = self.refresh(KIND_SOURCE, source_dir, false, opts, progress);
        bump_library_generation();
        stats
    }

    pub fn refresh_dest(
        &mut self,
        music_path: &str,
        kind: &str,
        opts: RefreshOpts,
        progress: Option<ProgressFn<'_>>,
    ) -> RefreshStats {
        let _span = crate::trace::span("catalog.refresh_dest");
        self.refresh(kind, music_path, true, opts, progress)
    }

    fn refresh(
        &mut self,
        kind: &str,
        root: &str,
        dest: bool,
        opts: RefreshOpts,
        mut progress: Option<ProgressFn<'_>>,
    ) -> RefreshStats {
        let mut stats = RefreshStats::default();
        if root.is_empty() {
            return stats;
        }
        if let Some(cb) = progress.as_mut() {
            cb("opening…", 0, 1);
        }
        if !storage::isdir(root) {
            return stats;
        }
        let Ok(volume_id) = self.ensure_volume(kind, root) else {
            return stats;
        };
        if !opts.walk {
            if opts.enrich {
                self.enrich_rows(volume_id, root, dest, false, &mut stats, progress);
            }
            return stats;
        }
        let stamp = clock::now().as_secs_f64();
        // A fast walk only for a local library: device folders are skipped by
        // the catalog already, and adb/mtp have no folder times to trust.
        let fast_walk = !dest && !storage::is_remote(root);
        let mut walked_dirs: Option<Vec<(String, f64, String)>> = None;
        let mut twins: Vec<storage::CaseTwins> = Vec::new();
        let live_list = if fast_walk {
            let prev_dirs = if opts.fast {
                self.dir_times(volume_id)
            } else {
                HashMap::new()
            };
            let trust = opts.fast && self.dirs_complete(volume_id);
            let walk = {
                let _span = crate::trace::span("catalog.walk_dirs");
                storage::walk_source_dirs(root, &prev_dirs, trust)
            };
            if crate::trace::enabled() {
                crate::trace::mark(&format!(
                    "catalog.walk listed={} not_listed={} trusted={trust}",
                    walk.listed, walk.not_listed
                ));
            }
            let mut list = walk.files;
            twins = walk.twins;
            // those in a folder that could not be listed now are still there
            twins.extend(self.case_twins_in(volume_id).into_iter().filter(|t| {
                let folded = storage::fold_rel(&t.names[0]);
                walk.failed.iter().any(|f| is_under(&folded, f))
            }));
            // Which of the twins a listing shows is chance. Their songs stay as
            // the catalog has them: none dropped for being in the other folder,
            // and none added that the next scan would not find.
            let mut kept = walk.failed;
            kept.extend(
                twins
                    .iter()
                    .flat_map(|t| &t.names)
                    .map(|name| storage::fold_rel(name)),
            );
            if !walk.unchanged.is_empty() || !kept.is_empty() || !walk.unreadable.is_empty() {
                let unchanged: HashSet<String> = walk.unchanged.into_iter().collect();
                let unreadable: HashSet<String> = walk.unreadable.into_iter().collect();
                let _span = crate::trace::span("catalog.files_in_dirs");
                list.extend(self.files_in_dirs(volume_id, &unchanged, &kept, &unreadable));
            }
            walked_dirs = Some(walk.dirs);
            list
        } else {
            storage::walk_files(root, dest)
        };
        let mut live_by_fold: HashMap<String, (String, u64, f64)> = HashMap::new();
        for (rel, size, mtime) in live_list {
            let file = (storage::display_rel(&rel), size, mtime);
            // of two files with one key, always the same one
            live_by_fold
                .entry(storage::fold_rel(&rel))
                .and_modify(|held| {
                    if file.0 < held.0 {
                        *held = file.clone();
                    }
                })
                .or_insert(file);
        }
        let live: Vec<(String, u64, f64)> = live_by_fold.into_values().collect();
        // A library with nothing in it is far more often a drive that is not
        // mounted than one that was emptied: keep what was read from it.
        if !dest && live.is_empty() {
            stats.nothing_found = true;
            let _ = save_case_twins(&self.db, volume_id, &twins);
            return stats;
        }
        let remote = storage::is_network_fs(root);
        let mut existing: HashMap<String, Existing> = HashMap::new();
        if let Ok(mut stmt) = self.db.prepare(
            "SELECT id, rel_fold, size, mtime, content_key, artist, title, album, track_no, \
             album_artist, genre, year FROM files WHERE volume_id = ?",
        ) {
            if let Ok(rows) = stmt.query_map(params![volume_id], |row| {
                Ok(Existing {
                    id: row.get(0)?,
                    rel_fold: row.get(1)?,
                    size: row.get::<_, i64>(2)? as u64,
                    mtime: row.get(3)?,
                    content_key: row.get(4)?,
                    artist: row.get(5)?,
                    title: row.get(6)?,
                    album: row.get(7)?,
                    track_no: row.get(8)?,
                    album_artist: row.get(9)?,
                    genre: row.get(10)?,
                    year: row.get(11)?,
                })
            }) {
                for row in rows.flatten() {
                    existing.insert(row.rel_fold.clone(), row);
                }
            }
        }
        let dest_manifest = if dest {
            Some(manifest::Manifest::load(root))
        } else {
            None
        };
        let total = live.len().max(1);
        let mut unchanged_ids: Vec<(f64, String, i64)> = Vec::new();
        let mut to_enrich: Vec<EnrichJob> = Vec::new();
        for (index, (rel, size, mtime)) in live.iter().enumerate() {
            if let Some(cb) = progress.as_mut() {
                if index == 0 || (index + 1) % 64 == 0 || index + 1 == live.len() {
                    let folder = Path::new(rel)
                        .components()
                        .next()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .unwrap_or_else(|| rel.clone());
                    cb(&folder, index + 1, total);
                }
            }
            let folded = storage::fold_rel(rel);
            let suffix = Path::new(rel)
                .extension()
                .map(|s| format!(".{}", s.to_string_lossy().to_ascii_lowercase()))
                .unwrap_or_default();
            let prev = existing.remove(&folded);
            let unchanged = prev.as_ref().is_some_and(|p| {
                p.size == *size && (remote || (p.mtime - mtime).abs() <= MTIME_TOLERANCE)
            });
            if unchanged {
                if let Some(p) = prev {
                    unchanged_ids.push((stamp, rel.clone(), p.id));
                    stats.unchanged += 1;
                }
                continue;
            }
            to_enrich.push(EnrichJob {
                prev,
                rel: rel.clone(),
                folded,
                size: *size,
                mtime: *mtime,
                suffix,
            });
        }
        if !unchanged_ids.is_empty() {
            let _span = crate::trace::span("catalog.mark_seen");
            let tx = self.db.transaction().ok();
            if let Some(tx) = tx {
                for (stamp, rel, id) in &unchanged_ids {
                    let _ = tx.execute(
                        "UPDATE files SET seen_at = ?, rel = ? WHERE id = ?",
                        params![stamp, rel, id],
                    );
                }
                let _ = tx.commit();
            }
        }

        let remote_src = storage::is_remote(root) || storage::is_network_fs(root);
        let use_rayon = opts.enrich && !dest && !remote_src && to_enrich.len() > 4;
        let enriched: Vec<(EnrichJob, String, keys::Tags)> = if use_rayon {
            use rayon::prelude::*;
            to_enrich
                .into_par_iter()
                .map(|job| {
                    let (key, tags) = enrich_one(root, dest, &job, dest_manifest.as_ref());
                    (job, key, tags)
                })
                .collect()
        } else {
            to_enrich
                .into_iter()
                .map(|job| {
                    let (key, tags) = if opts.enrich {
                        enrich_one(root, dest, &job, dest_manifest.as_ref())
                    } else {
                        let key = job
                            .prev
                            .as_ref()
                            .map(|p| p.content_key.clone())
                            .unwrap_or_default();
                        let tags = prev_tags(&job);
                        (key, tags)
                    };
                    (job, key, tags)
                })
                .collect()
        };

        if let Ok(tx) = self.db.transaction() {
            for (job, key, tags) in enriched {
                if !key.is_empty() {
                    stats.keyed += 1;
                }
                if job.prev.is_none() {
                    let _ = tx.execute(
                        "INSERT INTO files(volume_id, rel, rel_fold, size, mtime, content_key, \
                         artist, title, album, track_no, suffix, seen_at, album_artist, genre, year, tags_v, length_ms) \
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                         ON CONFLICT(volume_id, rel_fold) DO UPDATE SET \
                         rel = excluded.rel, size = excluded.size, mtime = excluded.mtime, \
                         content_key = excluded.content_key, artist = excluded.artist, \
                         title = excluded.title, album = excluded.album, \
                         track_no = excluded.track_no, suffix = excluded.suffix, \
                         seen_at = excluded.seen_at, album_artist = excluded.album_artist, \
                         genre = excluded.genre, year = excluded.year, tags_v = excluded.tags_v, \
                         length_ms = excluded.length_ms",
                        params![
                            volume_id,
                            job.rel,
                            job.folded,
                            job.size as i64,
                            job.mtime,
                            key,
                            tags.best_artist(),
                            tags.title,
                            tags.album,
                            tags.track_no,
                            job.suffix,
                            stamp,
                            tags.album_artist,
                            tags.genre,
                            tags.year,
                            tags_v(opts.enrich),
                            tags.length_ms
                        ],
                    );
                    stats.added += 1;
                } else {
                    let _ = tx.execute(
                        "UPDATE files SET rel = ?, size = ?, mtime = ?, content_key = ?, \
                         artist = ?, title = ?, album = ?, track_no = ?, suffix = ?, seen_at = ?, \
                         album_artist = ?, genre = ?, year = ?, tags_v = MAX(tags_v, ?), \
                         length_ms = MAX(length_ms, ?) WHERE id = ?",
                        params![
                            job.rel,
                            job.size as i64,
                            job.mtime,
                            key,
                            tags.best_artist(),
                            tags.title,
                            tags.album,
                            tags.track_no,
                            job.suffix,
                            stamp,
                            tags.album_artist,
                            tags.genre,
                            tags.year,
                            tags_v(opts.enrich),
                            tags.length_ms,
                            job.prev.as_ref().unwrap().id
                        ],
                    );
                    stats.updated += 1;
                }
            }
            let leftover: Vec<i64> = existing.values().map(|e| e.id).collect();
            for id in leftover {
                let _ = tx.execute("DELETE FROM files WHERE id = ?", params![id]);
                stats.removed += 1;
            }
            let _ = tx.execute(
                "UPDATE volumes SET scanned_at = ? WHERE id = ?",
                params![stamp, volume_id],
            );
            if let Some(dirs) = &walked_dirs {
                let _ = tx.execute("DELETE FROM dirs WHERE volume_id = ?", params![volume_id]);
                let mut saved = true;
                for (folded, mtime, rel) in dirs {
                    saved &= tx
                        .execute(
                            "INSERT OR REPLACE INTO dirs(volume_id, rel_fold, mtime, rel) \
                             VALUES (?, ?, ?, ?)",
                            params![volume_id, folded, mtime, rel],
                        )
                        .is_ok();
                }
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)",
                    params![
                        format!("dirs_complete:{volume_id}"),
                        if saved { "1" } else { "0" }
                    ],
                );
                let _ = save_case_twins(&tx, volume_id, &twins);
            }
            let _ = tx.commit();
        }
        // a full library re-index also reads tags the older reader missed
        if !dest && opts.enrich && !opts.fast {
            self.enrich_rows(volume_id, root, dest, true, &mut stats, progress);
        }
        self.checkpoint();
        stats
    }

    fn dir_times(&self, volume_id: i64) -> HashMap<String, storage::PrevDir> {
        let mut map = HashMap::new();
        if let Ok(mut stmt) = self
            .db
            .prepare("SELECT rel_fold, mtime, rel FROM dirs WHERE volume_id = ?")
        {
            if let Ok(rows) = stmt.query_map(params![volume_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    storage::PrevDir {
                        mtime: row.get(1)?,
                        rel: row.get(2)?,
                    },
                ))
            }) {
                map.extend(rows.flatten());
            }
        }
        map
    }

    /// Ids of the artists whose picture this Zune HD has taken (`zune::artists`).
    pub fn zune_pictures(&self, serial: &str) -> HashSet<String> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key = ?",
                params![format!("zune_pictures:{serial}")],
                |r| r.get::<_, String>(0),
            )
            .map(|v| v.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    }

    pub fn set_zune_pictures(
        &mut self,
        serial: &str,
        ids: &HashSet<String>,
    ) -> rusqlite::Result<()> {
        let mut ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        ids.sort_unstable();
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)",
            params![format!("zune_pictures:{serial}"), ids.join(" ")],
        )?;
        Ok(())
    }

    /// The saved folder list of this volume is complete (every folder, with
    /// its path), written by a walk that saves them all: an unchanged folder's
    /// subfolders can be taken from it without listing the folder.
    fn dirs_complete(&self, volume_id: i64) -> bool {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key = ?",
                params![format!("dirs_complete:{volume_id}")],
                |r| r.get::<_, String>(0),
            )
            .is_ok_and(|v| v == "1")
    }

    /// The folders in this library that the last walk could not tell apart.
    pub fn case_twins(&self, source_dir: &str) -> Vec<storage::CaseTwins> {
        self.volume_for_root(KIND_SOURCE, source_dir)
            .map(|v| self.case_twins_in(v.id))
            .unwrap_or_default()
    }

    fn case_twins_in(&self, volume_id: i64) -> Vec<storage::CaseTwins> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key = ?",
                params![format!("case_twins:{volume_id}")],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default()
    }

    /// Catalog files directly inside `dirs`, anywhere under `subtrees`, or
    /// named in `files` (folded rels), as walk entries, so they count as seen.
    fn files_in_dirs(
        &self,
        volume_id: i64,
        dirs: &HashSet<String>,
        subtrees: &[String],
        files: &HashSet<String>,
    ) -> Vec<(String, u64, f64)> {
        let mut out = Vec::new();
        if let Ok(mut stmt) = self
            .db
            .prepare("SELECT rel, rel_fold, size, mtime FROM files WHERE volume_id = ?")
        {
            if let Ok(rows) = stmt.query_map(params![volume_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? as u64,
                    row.get::<_, f64>(3)?,
                ))
            }) {
                for (rel, folded, size, mtime) in rows.flatten() {
                    let parent = folded.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if dirs.contains(parent)
                        || files.contains(&folded)
                        || subtrees.iter().any(|tree| is_under(&folded, tree))
                    {
                        out.push((rel, size, mtime));
                    }
                }
            }
        }
        out
    }

    /// Read files the catalog has no key or tags for; with `retag`, also
    /// those read by an older tag reader ([`TAGS_VERSION`]).
    fn enrich_rows(
        &mut self,
        volume_id: i64,
        root: &str,
        dest: bool,
        retag: bool,
        stats: &mut RefreshStats,
        mut progress: Option<ProgressFn<'_>>,
    ) {
        let dest_manifest = if dest {
            Some(manifest::Manifest::load(root))
        } else {
            None
        };
        let mut jobs = Vec::new();
        if let Ok(mut stmt) = self.db.prepare(
            "SELECT id, rel, rel_fold, size, mtime, content_key, artist, title, album, track_no, suffix, \
             album_artist, genre, year FROM files WHERE volume_id = ? \
             AND (content_key = '' OR (artist = '' AND title = '') OR (?2 AND (tags_v < 1 \
             OR (tags_v < ?3 AND suffix IN (SELECT value FROM json_each(?4))))))",
        ) {
            // versions 2 and 3 read tags and lengths of FLAC, M4A, WAV and the
            // like: only those are read again
            let lofty = serde_json::to_string(crate::keys::CONVERTED).unwrap_or_default();
            if let Ok(rows) = stmt.query_map(params![volume_id, retag, TAGS_VERSION, lofty], |row| {
                Ok(EnrichJob {
                    prev: Some(Existing {
                        id: row.get(0)?,
                        rel_fold: row.get(2)?,
                        size: row.get::<_, i64>(3)? as u64,
                        mtime: row.get(4)?,
                        content_key: row.get(5)?,
                        artist: row.get(6)?,
                        title: row.get(7)?,
                        album: row.get(8)?,
                        track_no: row.get(9)?,
                        album_artist: row.get(11)?,
                        genre: row.get(12)?,
                        year: row.get(13)?,
                    }),
                    rel: row.get(1)?,
                    folded: row.get(2)?,
                    size: row.get::<_, i64>(3)? as u64,
                    mtime: row.get(4)?,
                    suffix: row.get(10)?,
                })
            }) {
                jobs.extend(rows.flatten());
            }
        }
        // a song in one of two twins may be read from the other, or not found
        let twins = self.case_twins_in(volume_id);
        jobs.retain(|job| !twins.iter().any(|t| t.holds(&job.folded)));
        let total = jobs.len().max(1);
        let remote = storage::is_remote(root) || storage::is_network_fs(root);
        let use_rayon = !dest && !remote && jobs.len() > 4;
        let enriched: Vec<(EnrichJob, String, keys::Tags)> = if use_rayon {
            use rayon::prelude::*;
            jobs.into_par_iter()
                .map(|job| {
                    let (key, tags) = enrich_one(root, dest, &job, dest_manifest.as_ref());
                    (job, key, tags)
                })
                .collect()
        } else {
            jobs.into_iter()
                .enumerate()
                .map(|(index, job)| {
                    if let Some(cb) = progress.as_mut() {
                        if index == 0 || (index + 1) % 64 == 0 {
                            cb(&job.rel, index + 1, total);
                        }
                    }
                    let (key, tags) = enrich_one(root, dest, &job, dest_manifest.as_ref());
                    (job, key, tags)
                })
                .collect()
        };
        {
            if let Ok(tx) = self.db.transaction() {
                for (job, key, tags) in enriched {
                    let id = job.prev.as_ref().map(|p| p.id).unwrap_or(0);
                    if key.is_empty() {
                        // still mark it read, so a retag does not try it every time
                        if retag {
                            let _ = tx.execute(
                                "UPDATE files SET tags_v = ? WHERE id = ?",
                                params![TAGS_VERSION, id],
                            );
                        }
                        continue;
                    }
                    stats.keyed += 1;
                    let _ = tx.execute(
                        "UPDATE files SET content_key = ?, artist = ?, title = ?, album = ?, track_no = ?, \
                         album_artist = ?, genre = ?, year = ?, tags_v = ?, length_ms = ? WHERE id = ?",
                        params![
                            key,
                            tags.best_artist(),
                            tags.title,
                            tags.album,
                            tags.track_no,
                            tags.album_artist,
                            tags.genre,
                            tags.year,
                            TAGS_VERSION,
                            tags.length_ms,
                            id
                        ],
                    );
                }
                let _ = tx.commit();
            }
        }
        self.checkpoint();
    }

    pub fn upsert_dest_file(
        &self,
        kind: &str,
        root: &str,
        rel: &str,
        size: u64,
        mtime: f64,
        content_key: &str,
    ) {
        let Ok(volume_id) = self.ensure_volume(kind, root) else {
            return;
        };
        let rel = storage::display_rel(rel);
        let folded = storage::fold_rel(&rel);
        let suffix = Path::new(&rel)
            .extension()
            .map(|s| format!(".{}", s.to_string_lossy().to_ascii_lowercase()))
            .unwrap_or_default();
        let _ = self.db.execute(
            "INSERT INTO files(volume_id, rel, rel_fold, size, mtime, content_key, suffix, seen_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(volume_id, rel_fold) DO UPDATE SET \
             rel = excluded.rel, size = excluded.size, mtime = excluded.mtime, \
             content_key = CASE WHEN excluded.content_key != '' THEN excluded.content_key \
             ELSE files.content_key END, suffix = excluded.suffix, seen_at = excluded.seen_at",
            params![
                volume_id,
                &rel,
                folded,
                size as i64,
                mtime,
                content_key,
                suffix,
                clock::now().as_secs_f64()
            ],
        );
    }

    /// A player's rows replaced in one go, for a player with no files to walk
    /// (a Zune). Marks the volume as scanned now.
    pub fn replace_dest_rows(
        &mut self,
        kind: &str,
        root: &str,
        rows: &[FileRow],
    ) -> rusqlite::Result<()> {
        let volume_id = self.ensure_volume(kind, root)?;
        let stamp = clock::now().as_secs_f64();
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM files WHERE volume_id = ?", params![volume_id])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO files(volume_id, rel, rel_fold, size, mtime, content_key, artist, \
                 title, album, track_no, suffix, album_artist, genre, year, seen_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?;
            for r in rows {
                let rel = storage::display_rel(&r.rel);
                let suffix = Path::new(&rel)
                    .extension()
                    .map(|s| format!(".{}", s.to_string_lossy().to_ascii_lowercase()))
                    .unwrap_or_default();
                insert.execute(params![
                    volume_id,
                    &rel,
                    storage::fold_rel(&rel),
                    r.size as i64,
                    r.mtime,
                    &r.content_key,
                    &r.artist,
                    &r.title,
                    &r.album,
                    r.track_no,
                    suffix,
                    &r.album_artist,
                    &r.genre,
                    r.year,
                    stamp
                ])?;
            }
        }
        tx.execute(
            "UPDATE volumes SET scanned_at = ? WHERE id = ?",
            params![stamp, volume_id],
        )?;
        tx.commit()
    }

    /// Every track this computer knows on the Zune with USB serial `serial`.
    pub fn zune_objects(&self, serial: &str) -> HashMap<u32, ZuneObject> {
        let Ok(mut stmt) = self.db.prepare(
            "SELECT handle, rel, content_key, size, adopted, title, track_no, format FROM zune_objects WHERE serial = ?",
        ) else {
            return HashMap::new();
        };
        stmt.query_map(params![serial], |row| {
            Ok(ZuneObject {
                handle: row.get::<_, i64>(0)? as u32,
                rel: row.get(1)?,
                content_key: row.get(2)?,
                size: row.get::<_, i64>(3)? as u64,
                adopted: row.get::<_, i64>(4)? != 0,
                title: row.get(5)?,
                track_no: row.get::<_, i64>(6)? as u16,
                format: row.get::<_, i64>(7)? as u16,
            })
        })
        .map(|rows| rows.filter_map(|r| r.ok()).map(|o| (o.handle, o)).collect())
        .unwrap_or_default()
    }

    /// Replace what is known about one Zune's tracks.
    pub fn set_zune_objects(
        &mut self,
        serial: &str,
        objects: &[ZuneObject],
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM zune_objects WHERE serial = ?", params![serial])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO zune_objects(serial, handle, rel, content_key, size, adopted, title, track_no, format) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?;
            for o in objects {
                insert.execute(params![
                    serial,
                    o.handle as i64,
                    &o.rel,
                    &o.content_key,
                    o.size as i64,
                    o.adopted as i64,
                    &o.title,
                    o.track_no as i64,
                    o.format as i64
                ])?;
            }
        }
        tx.commit()
    }

    /// The audio codec found in a file with this content key ("aac",
    /// "alac", …), as remembered by [`Self::set_codec`].
    pub fn codec(&self, content_key: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT codec FROM codecs WHERE content_key = ?",
                params![content_key],
                |r| r.get(0),
            )
            .ok()
    }

    /// The playlists Media Ferry made on a Zune: library playlist name → handle.
    pub fn zune_playlists(&self, serial: &str) -> HashMap<String, u32> {
        let Ok(mut stmt) = self
            .db
            .prepare("SELECT name, handle FROM zune_playlists WHERE serial = ?")
        else {
            return HashMap::new();
        };
        stmt.query_map(params![serial], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn set_zune_playlists(
        &mut self,
        serial: &str,
        lists: &HashMap<String, u32>,
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM zune_playlists WHERE serial = ?",
            params![serial],
        )?;
        {
            let mut ins =
                tx.prepare("INSERT INTO zune_playlists(serial, name, handle) VALUES (?, ?, ?)")?;
            for (n, h) in lists {
                ins.execute(params![serial, n, h])?;
            }
        }
        tx.commit()
    }

    /// Each Zune track's play count when last read, by handle. None before the
    /// first read.
    pub fn zune_plays(&self, serial: &str) -> Option<HashMap<u32, u32>> {
        let mut stmt = self
            .db
            .prepare("SELECT handle, plays FROM zune_plays WHERE serial = ?")
            .ok()?;
        let rows: HashMap<u32, u32> = stmt
            .query_map(params![serial], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?))
            })
            .ok()?
            .flatten()
            .collect();
        (!rows.is_empty()).then_some(rows)
    }

    /// Replaces the Zune's play counts.
    pub fn set_zune_plays(
        &mut self,
        serial: &str,
        plays: &HashMap<u32, u32>,
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM zune_plays WHERE serial = ?", params![serial])?;
        {
            let mut ins =
                tx.prepare("INSERT INTO zune_plays(serial, handle, plays) VALUES (?, ?, ?)")?;
            for (h, n) in plays {
                ins.execute(params![serial, h, n])?;
            }
        }
        tx.commit()
    }

    pub fn has_podcast_episodes(&self, show: &str) -> bool {
        self.db
            .query_row(
                "SELECT 1 FROM podcast_episodes WHERE show = ? LIMIT 1",
                params![show],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// A podcast's episodes, newest first. Undated ones follow, in the
    /// feed's order.
    pub fn podcast_episodes(&self, show: &str) -> Vec<Episode> {
        let Ok(mut stmt) = self.db.prepare(
            "SELECT show, id, guid, url, title, description, published, feed_order, length_s, \
             size, in_feed, first_seen, file, file_size, error, played, position_ms \
             FROM podcast_episodes WHERE show = ? ORDER BY published DESC, feed_order, id",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![show], |r| {
            Ok(Episode {
                show: r.get(0)?,
                id: r.get(1)?,
                guid: r.get(2)?,
                url: r.get(3)?,
                title: r.get(4)?,
                description: r.get(5)?,
                published: r.get(6)?,
                feed_order: r.get(7)?,
                length_s: r.get(8)?,
                size: r.get::<_, i64>(9)? as u64,
                in_feed: r.get(10)?,
                first_seen: r.get(11)?,
                file: r.get(12)?,
                file_size: r.get::<_, i64>(13)? as u64,
                error: r.get(14)?,
                played: r.get(15)?,
                position_ms: r.get::<_, i64>(16)? as u64,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Brings a podcast's episodes up to date with its feed, and returns how
    /// many were not known. Episodes the feed has dropped are kept. One whose
    /// guid changed is recognised by its address, else its title and date, so
    /// a host rewriting every guid does not make every episode unplayed.
    pub fn merge_podcast_episodes(
        &mut self,
        show: &str,
        items: &[crate::podcast::feed::Item],
        now: i64,
    ) -> rusqlite::Result<usize> {
        let known = self.podcast_episodes(show);
        let mut ids: HashSet<String> = known.iter().map(|e| e.id.clone()).collect();
        let by_guid: HashMap<&str, usize> = known
            .iter()
            .enumerate()
            .map(|(i, e)| (e.guid.as_str(), i))
            .collect();
        // episodes this feed still names by guid are not up for matching
        let mut free: HashSet<usize> = (0..known.len()).collect();
        for item in items {
            if let Some(i) = by_guid.get(item.guid.as_str()) {
                free.remove(i);
            }
        }
        let (mut by_url, mut by_title) = (HashMap::new(), HashMap::new());
        for i in &free {
            let e = &known[*i];
            by_url
                .entry(e.url.as_str())
                .or_insert_with(Vec::new)
                .push(*i);
            if e.published != 0 {
                by_title
                    .entry((e.title.as_str(), e.published))
                    .or_insert_with(Vec::new)
                    .push(*i);
            }
        }
        // only a match with a single episode says which one it is
        let only = |found: Option<&Vec<usize>>, free: &HashSet<usize>| match found {
            Some(v) if v.len() == 1 && free.contains(&v[0]) => Some(v[0]),
            _ => None,
        };

        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE podcast_episodes SET in_feed = 0 WHERE show = ?",
            params![show],
        )?;
        let mut new = 0;
        {
            let mut update = tx.prepare(
                "UPDATE podcast_episodes SET guid = ?, url = ?, title = ?, description = ?, \
                 published = ?, feed_order = ?, length_s = IFNULL(NULLIF(?, 0), length_s), size = ?, in_feed = 1 \
                 WHERE show = ? AND id = ?",
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO podcast_episodes(guid, url, title, description, published, \
                 feed_order, length_s, size, show, id, first_seen) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?;
            for (order, item) in items.iter().enumerate() {
                let was = by_guid.get(item.guid.as_str()).copied().or_else(|| {
                    only(by_url.get(item.url.as_str()), &free).or_else(|| {
                        only(by_title.get(&(item.title.as_str(), item.published)), &free)
                    })
                });
                if let Some(i) = was {
                    free.remove(&i);
                    update.execute(params![
                        item.guid,
                        item.url,
                        item.title,
                        item.description,
                        item.published,
                        order as i64,
                        item.length_s,
                        item.size as i64,
                        show,
                        known[i].id,
                    ])?;
                    continue;
                }
                let mut id = item.guid.clone();
                while !ids.insert(id.clone()) {
                    id.push('+');
                }
                insert.execute(params![
                    item.guid,
                    item.url,
                    item.title,
                    item.description,
                    item.published,
                    order as i64,
                    item.length_s,
                    item.size as i64,
                    show,
                    id,
                    now,
                ])?;
                new += 1;
            }
        }
        tx.commit()?;
        Ok(new)
    }

    /// Records a download: where it is and its size.
    pub fn set_podcast_file(
        &self,
        show: &str,
        id: &str,
        file: &str,
        size: u64,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE podcast_episodes SET file = ?, file_size = ?, error = '' \
             WHERE show = ? AND id = ?",
            params![file, size as i64, show, id],
        )?;
        Ok(())
    }

    /// The length of an episode's file, for one whose feed gives none.
    pub fn set_podcast_length(&self, show: &str, id: &str, length_s: u32) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE podcast_episodes SET length_s = ? WHERE show = ? AND id = ? AND length_s = 0",
            params![length_s, show, id],
        )?;
        Ok(())
    }

    pub fn set_podcast_error(&self, show: &str, id: &str, error: &str) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE podcast_episodes SET error = ? WHERE show = ? AND id = ?",
            params![error, show, id],
        )?;
        Ok(())
    }

    /// Marked by hand. Either way it starts from the beginning next time.
    pub fn mark_podcast_played(&self, show: &str, id: &str, played: bool) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE podcast_episodes SET played = ?, position_ms = 0 WHERE show = ? AND id = ?",
            params![played, show, id],
        )?;
        Ok(())
    }

    /// Forgets an unfollowed podcast's episodes. What is on the players is
    /// still remembered.
    pub fn forget_podcast(&self, show: &str) -> rusqlite::Result<()> {
        self.db
            .execute("DELETE FROM podcast_episodes WHERE show = ?", params![show])?;
        Ok(())
    }

    /// Records one episode just put on a player.
    pub fn put_podcast_on_player(&self, serial: &str, o: &OnPlayer) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO podcast_on_player(serial, show, episode, object, plays, \
             position_ms) VALUES (?, ?, ?, ?, ?, ?)",
            params![
                serial,
                o.show,
                o.episode,
                o.object,
                o.plays,
                o.position_ms as i64
            ],
        )?;
        Ok(())
    }

    /// Records one episode just taken off a player.
    pub fn drop_podcast_on_player(
        &self,
        serial: &str,
        show: &str,
        episode: &str,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "DELETE FROM podcast_on_player WHERE serial = ? AND show = ? AND episode = ?",
            params![serial, show, episode],
        )?;
        Ok(())
    }

    pub fn podcast_on_player(&self, serial: &str) -> Vec<OnPlayer> {
        let Ok(mut stmt) = self.db.prepare(
            "SELECT show, episode, object, plays, position_ms FROM podcast_on_player \
             WHERE serial = ? ORDER BY show, episode",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![serial], |r| {
            Ok(OnPlayer {
                show: r.get(0)?,
                episode: r.get(1)?,
                object: r.get(2)?,
                plays: r.get(3)?,
                position_ms: r.get::<_, i64>(4)? as u64,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Takes in what a player says about the episodes on it, replacing what
    /// was known to be there. Only what changed since the last reading counts,
    /// so an episode marked unplayed by hand stays so. An episode is played
    /// when its play count went up or it was left near the end; otherwise the
    /// furthest position of any player is kept.
    pub fn read_podcast_player(
        &mut self,
        serial: &str,
        now_on: &[OnPlayer],
    ) -> rusqlite::Result<()> {
        let before: HashMap<(String, String), OnPlayer> = self
            .podcast_on_player(serial)
            .into_iter()
            .map(|o| ((o.show.clone(), o.episode.clone()), o))
            .collect();
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM podcast_on_player WHERE serial = ?",
            params![serial],
        )?;
        for o in now_on {
            tx.execute(
                "INSERT OR REPLACE INTO podcast_on_player(serial, show, episode, object, plays, \
                 position_ms) VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    serial,
                    o.show,
                    o.episode,
                    o.object,
                    o.plays,
                    o.position_ms as i64
                ],
            )?;
            let (plays, position) = before
                .get(&(o.show.clone(), o.episode.clone()))
                .map_or((0, 0), |b| (b.plays, b.position_ms));
            if o.plays > plays {
                tx.execute(
                    "UPDATE podcast_episodes SET played = 1, position_ms = 0 \
                     WHERE show = ? AND id = ?",
                    params![o.show, o.episode],
                )?;
            } else if o.position_ms != position {
                tx.execute(
                    "UPDATE podcast_episodes SET \
                     played = MAX(played, length_s > 0 AND ?1 >= length_s * 1000 * ?2), \
                     position_ms = MAX(position_ms, ?1) WHERE show = ?3 AND id = ?4",
                    params![
                        o.position_ms as i64,
                        crate::podcast::PLAYED_FRACTION,
                        o.show,
                        o.episode
                    ],
                )?;
            }
        }
        tx.commit()
    }

    /// How long a library file with this content key plays, when a full
    /// index has read it.
    pub fn length_ms(&self, content_key: &str) -> Option<u32> {
        if content_key.is_empty() {
            return None;
        }
        self.db
            .query_row(LENGTH_MS_SQL, params![content_key], |r| r.get(0))
            .ok()
    }

    pub fn set_codec(&self, content_key: &str, codec: &str) {
        if content_key.is_empty() {
            return;
        }
        let _ = self.db.execute(
            "INSERT OR REPLACE INTO codecs(content_key, codec) VALUES (?, ?)",
            params![content_key, codec],
        );
    }

    pub fn forget_dest_file(&self, kind: &str, root: &str, rel: &str) {
        let Some(info) = self.volume_for_root(kind, root) else {
            return;
        };
        let _ = self.db.execute(
            "DELETE FROM files WHERE volume_id = ? AND rel_fold = ?",
            params![info.id, storage::fold_rel(rel)],
        );
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        self.checkpoint();
    }
}

fn save_case_twins(
    db: &Connection,
    volume_id: i64,
    twins: &[storage::CaseTwins],
) -> rusqlite::Result<usize> {
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)",
        params![
            format!("case_twins:{volume_id}"),
            serde_json::to_string(twins).unwrap_or_default()
        ],
    )
}

/// Whether a folded path is in the folder `tree` (empty: the library itself).
fn is_under(folded: &str, tree: &str) -> bool {
    tree.is_empty()
        || folded
            .strip_prefix(tree)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The tables and indexes `SCHEMA` makes.
fn schema_names() -> impl Iterator<Item = &'static str> {
    SCHEMA
        .split("IF NOT EXISTS ")
        .skip(1)
        .filter_map(|rest| rest.split_whitespace().next())
}

/// Turn on WAL mode, which the file then keeps. Switching needs the file to
/// itself, and SQLite can report it busy at once instead of waiting out the
/// busy timeout, so other openers are waited for here.
fn set_wal(db: &Connection) -> rusqlite::Result<()> {
    let deadline = Instant::now() + UPGRADE_TIMEOUT;
    loop {
        match db.execute_batch("PRAGMA journal_mode=WAL;") {
            Err(e)
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

struct Existing {
    id: i64,
    rel_fold: String,
    size: u64,
    mtime: f64,
    content_key: String,
    artist: String,
    title: String,
    album: String,
    track_no: i32,
    album_artist: String,
    genre: String,
    year: i32,
}

/// The tags a row has now: kept when its file cannot be read.
fn prev_tags(job: &EnrichJob) -> keys::Tags {
    match &job.prev {
        Some(p) => keys::Tags {
            artist: p.artist.clone(),
            title: p.title.clone(),
            album: p.album.clone(),
            track_no: p.track_no,
            album_artist: p.album_artist.clone(),
            genre: p.genre.clone(),
            year: p.year,
            // the scan keeps the row's length (`MAX(length_ms, ?)`)
            length_ms: 0,
        },
        None => keys::Tags::default(),
    }
}

/// The tag reader version a written row carries: current when its file was read.
fn tags_v(enriched: bool) -> i32 {
    if enriched {
        TAGS_VERSION
    } else {
        0
    }
}

struct EnrichJob {
    prev: Option<Existing>,
    rel: String,
    folded: String,
    size: u64,
    mtime: f64,
    suffix: String,
}

fn enrich_one(
    root: &str,
    dest: bool,
    job: &EnrichJob,
    dest_manifest: Option<&manifest::Manifest>,
) -> (String, keys::Tags) {
    let mut key = job
        .prev
        .as_ref()
        .map(|p| p.content_key.clone())
        .unwrap_or_default();
    let mut tags = prev_tags(job);
    let abs = storage::join(root, &[&job.rel]);
    if dest {
        let name = Path::new(&job.rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if name.starts_with('.') && name.ends_with(manifest::PARTIAL_SUFFIX) {
            key.clear();
        } else if let Some(record) = dest_manifest.and_then(|m| m.lookup(&job.rel)) {
            if !record.content_key.is_empty() {
                key = record.content_key.clone();
            }
        }
        if key.is_empty() && !storage::is_remote(&abs) {
            if let Some(local) = storage::local_file(&abs) {
                if let Some(k) = keys::content_key(&local) {
                    key = k;
                }
            }
        }
    } else if legacy_mp3_key(&key) && job.prev.as_ref().is_some_and(|prev| prev.size == job.size) {
        // `mp3-` rows stay until the file size changes.
    } else {
        let audio = storage::AUDIO_EXT.iter().any(|e| job.suffix == *e);
        if audio {
            if let Some(local) = storage::local_file(&abs) {
                if let Some(e) = keys::enrich(&local) {
                    if !e.key.is_empty() {
                        key = e.key;
                    }
                    let length_ms = e.tags.length_ms;
                    if !e.tags.best_artist().is_empty() || !e.tags.title.is_empty() {
                        tags = e.tags;
                    }
                    tags.length_ms = length_ms;
                }
            }
        }
        if audio && tags.best_artist().is_empty() && tags.title.is_empty() {
            let named = keys::tags_from_filename(&job.rel);
            if tags.artist.is_empty() {
                tags.artist = named.artist;
            }
            if tags.title.is_empty() {
                tags.title = named.title;
            }
        }
    }
    (key, tags)
}

fn legacy_mp3_key(key: &str) -> bool {
    key.starts_with("mp3-") && !key.starts_with("mp3h-")
}

fn row_volume(row: &rusqlite::Row<'_>) -> rusqlite::Result<VolumeInfo> {
    Ok(VolumeInfo {
        id: row.get("id")?,
        kind: row.get("kind")?,
        serial: row.get("serial")?,
        label: row.get("label")?,
        last_root: row.get("last_root")?,
        scanned_at: row.get("scanned_at")?,
        file_count: row.get("file_count")?,
        key_count: row.get("key_count")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::stand_in::TwinShare;
    use std::fs::File;

    /// The library's rows after a scan.
    fn scan(cat: &mut Catalog, root: &str, fast: bool) -> Vec<String> {
        let opts = RefreshOpts {
            walk: true,
            enrich: false,
            fast,
        };
        cat.refresh_source(root, opts, None);
        let rows = cat.files_for(KIND_SOURCE, Some(root));
        let mut rows: Vec<String> = rows.into_iter().map(|r| r.rel).collect();
        rows.sort();
        rows
    }

    fn twin_names(cat: &Catalog, root: &str) -> Vec<String> {
        cat.case_twins(root).iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn scans_agree_whichever_of_two_case_twins_the_share_shows() {
        let share = TwinShare::new();
        let root = share.root();
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        // indexed before the second folder was made on the server
        share.one_name();
        let before = scan(&mut cat, &root, false);
        assert_eq!(
            before,
            [
                "Mae/Morning/1.flac",
                "Mae/Morning/2.flac",
                "Other/Album/1.flac"
            ]
        );
        assert!(cat.case_twins(&root).is_empty());
        share.two_names();
        for (shown, fast) in [
            ("two", true),
            ("one", true),
            ("two", false),
            ("one", false),
            ("two", true),
        ] {
            share.show(shown);
            let rows = scan(&mut cat, &root, fast);
            assert_eq!(rows, before, "shown {shown}, fast {fast}");
            assert_eq!(twin_names(&cat, &root), ["Mae / mae"]);
        }
        // the full index does not try to read their tags either
        cat.refresh_source(&root, RefreshOpts::default(), None);
        let read: i64 = cat
            .db
            .query_row(
                "SELECT COUNT(*) FROM files WHERE rel LIKE 'Mae/%' AND tags_v > 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(read, 0);

        // merged on the server: read like any other folder again
        share.one_name();
        share.show("two");
        let merged = ["Mae/Evening/1.flac", "Other/Album/1.flac"];
        assert_eq!(scan(&mut cat, &root, true), merged);
        assert!(cat.case_twins(&root).is_empty());
    }

    #[test]
    fn a_first_scan_takes_nothing_from_case_twins_and_names_them() {
        let share = TwinShare::new();
        let root = share.root();
        for shown in ["one", "two"] {
            share.show(shown);
            let mut cat = Catalog::open(Some(&share.path(shown).with_extension("db"))).unwrap();
            for fast in [false, true] {
                assert_eq!(scan(&mut cat, &root, fast), ["Other/Album/1.flac"]);
                assert_eq!(twin_names(&cat, &root), ["Mae / mae"]);
            }
        }
    }

    // Windows is never asked whether two names are one folder
    #[cfg(unix)]
    #[test]
    fn case_twins_that_can_be_told_apart_are_both_read() {
        let share = TwinShare::new();
        let root = share.root();
        share.one_name();
        storage::stand_in::second_name(Path::new(&root), "mae", &share.path("two"));
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        for fast in [false, true, true] {
            assert_eq!(
                scan(&mut cat, &root, fast),
                [
                    "Mae/Morning/1.flac",
                    "Mae/Morning/2.flac",
                    "Other/Album/1.flac",
                    "mae/Evening/1.flac"
                ]
            );
            assert!(cat.case_twins(&root).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn case_twins_are_remembered_when_the_library_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        let share = TwinShare::new();
        let root = share.root();
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        let before = scan(&mut cat, &root, false);
        let allow = |mode| {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o000);
        let rows = scan(&mut cat, &root, true);
        allow(0o755);
        assert_eq!(rows, before);
        assert_eq!(twin_names(&cat, &root), ["Mae / mae"]);
    }

    #[test]
    fn a_library_refresh_bumps_the_library_generation() {
        let dir = std::env::temp_dir().join(format!("mf-libgen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let mut cat = Catalog::open(Some(&dir.join("c.sqlite"))).unwrap();
        let before = library_generation();
        cat.refresh_source(
            &dir.join("lib").to_string_lossy(),
            RefreshOpts::default(),
            None,
        );
        assert!(library_generation() > before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a walk, only the rows that were never read are.
    #[test]
    fn a_refresh_can_only_read_the_files_it_knows() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib");
        let root = lib.to_string_lossy().into_owned();
        std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
        for name in ["01 One.mp3", "02 Two.mp3"] {
            let frame = [&[0xff, 0xfb, 0x90, 0x00][..], &[name.as_bytes()[1]; 413]].concat();
            std::fs::write(lib.join("Art/Alb").join(name), frame.repeat(4)).unwrap();
        }
        let mut cat = Catalog::open(Some(&dir.path().join("cat.sqlite"))).unwrap();
        assert_eq!(scan(&mut cat, &root, false).len(), 2);
        std::fs::write(lib.join("Art/Alb/03 New.mp3"), b"new").unwrap();
        let read = RefreshOpts {
            walk: false,
            ..RefreshOpts::default()
        };
        let stats = cat.refresh_source(&root, read, None);
        assert_eq!((stats.keyed, stats.added, stats.removed), (2, 0, 0));
        let mut rows = cat.files_for(KIND_SOURCE, Some(&root));
        rows.sort_by(|a, b| a.rel.cmp(&b.rel));
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["01 One", "02 Two"]);
        assert!(rows.iter().all(|r| !r.content_key.is_empty()));

        // nothing asked, or nothing there
        let none = RefreshOpts {
            enrich: false,
            ..read
        };
        for (root, opts) in [(root.as_str(), none), ("", read), ("/not/here", read)] {
            let stats = cat.refresh_source(root, opts, None);
            assert_eq!((stats.keyed, stats.unchanged), (0, 0), "{root}");
        }
        assert_eq!(cat.files_for(KIND_SOURCE, Some(&root)).len(), 2);
    }

    #[test]
    fn length_ms_lookup_uses_the_content_key_index() {
        let dir = std::env::temp_dir().join(format!("mf-lenidx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cat = Catalog::open(Some(&dir.join("c.sqlite"))).unwrap();
        // the plan runs this once per library file on a Zune: a table scan
        // there made a 25k-track plan take minutes
        let plan: Vec<String> = cat
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {LENGTH_MS_SQL}"))
            .unwrap()
            .query_map(params!["k"], |r| r.get::<_, String>(3))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        assert!(plan.iter().any(|d| d.contains("files_key")), "{plan:?}");
        assert_eq!(cat.length_ms("k"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Open `path` from many threads at the same moment.
    fn open_at_once(path: &Path) {
        const OPENERS: usize = 16;
        let start = std::sync::Barrier::new(OPENERS);
        std::thread::scope(|s| {
            let openers: Vec<_> = (0..OPENERS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        Catalog::open(Some(path)).map(|cat| cat.is_current())
                    })
                })
                .collect();
            for opener in openers {
                assert_eq!(opener.join().unwrap(), Ok(Ok(true)));
            }
        });
    }

    #[test]
    fn a_new_catalog_can_be_opened_by_many_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            open_at_once(&tmp.path().join(format!("{i}.sqlite")));
        }
    }

    #[test]
    fn an_old_catalog_can_be_opened_by_many_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            let path = tmp.path().join(format!("{i}.sqlite"));
            {
                // as the first version left it: no later columns, `\` in
                // paths, and not yet in WAL mode
                let db = Connection::open(&path).unwrap();
                db.execute_batch(SCHEMA).unwrap();
                for (table, column, _) in ADDED_COLUMNS {
                    // `SCHEMA` has some of them, for new catalogs
                    let _ = db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"));
                }
                db.execute_batch(
                    r"INSERT INTO volumes(id, kind, serial) VALUES (1, 'source', 's');
                      INSERT INTO files(volume_id, rel, rel_fold, size, mtime, content_key)
                      VALUES (1, 'Artist\01.flac', 'artist\01.flac', 1, 1, 'k');",
                )
                .unwrap();
            }
            open_at_once(&path);
            let cat = Catalog::open(Some(&path)).unwrap();
            let row: (String, String, String) = cat
                .db
                .query_row(
                    "SELECT rel, content_key, album_artist FROM files",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(row, ("Artist/01.flac".into(), "k".into(), String::new()));
        }
    }

    #[test]
    fn a_current_catalog_opens_while_another_is_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("c.sqlite");
        let writer = Catalog::open(Some(&path)).unwrap();
        writer.db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let start = Instant::now();
        let cat = Catalog::open(Some(&path)).unwrap();
        assert!(start.elapsed() < BUSY_TIMEOUT, "waited for the writer");
        assert_eq!(cat.is_current(), Ok(true));
        // closing a catalog waits for writers, to checkpoint it
        writer.db.execute_batch("ROLLBACK").unwrap();
    }

    fn podcast_item(guid: &str, url: &str, title: &str, day: i64) -> crate::podcast::feed::Item {
        crate::podcast::feed::Item {
            guid: guid.into(),
            url: url.into(),
            title: title.into(),
            published: day,
            length_s: 1000,
            ..Default::default()
        }
    }

    fn episode(cat: &Catalog, id: &str) -> Episode {
        cat.podcast_episodes("s")
            .into_iter()
            .find(|e| e.id == id)
            .unwrap()
    }

    #[test]
    fn a_podcast_keeps_its_history_when_its_host_rewrites_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        let first = [
            podcast_item("2", "u2", "Two", 20),
            podcast_item("1", "u1", "One", 10),
            podcast_item("0", "u0", "Zero", 5),
        ];
        assert_eq!(cat.merge_podcast_episodes("s", &first, 100).unwrap(), 3);
        cat.mark_podcast_played("s", "1", true).unwrap();
        cat.set_podcast_file("s", "2", "a/2.mp3", 9).unwrap();
        // One keeps its address, Two its title and date, Zero is dropped
        let moved = [
            podcast_item("new3", "n3", "Three", 30),
            podcast_item("new2", "n2", "Two", 20),
            podcast_item("new1", "u1", "One, fixed", 10),
        ];
        assert_eq!(cat.merge_podcast_episodes("s", &moved, 200).unwrap(), 1);
        let ids: Vec<String> = cat
            .podcast_episodes("s")
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, ["new3", "2", "1", "0"]);
        let one = episode(&cat, "1");
        assert!(one.played && one.in_feed);
        assert_eq!(
            (one.guid.as_str(), one.title.as_str()),
            ("new1", "One, fixed")
        );
        let two = episode(&cat, "2");
        assert_eq!(
            (two.file.as_str(), two.url.as_str(), two.first_seen),
            ("a/2.mp3", "n2", 100)
        );
        assert!(!episode(&cat, "0").in_feed);
        // the same reading again changes nothing, and Zero can come back
        assert_eq!(cat.merge_podcast_episodes("s", &moved, 300).unwrap(), 0);
        assert_eq!(cat.merge_podcast_episodes("s", &first, 400).unwrap(), 0);
        assert!(episode(&cat, "0").in_feed);
    }

    #[test]
    fn a_reused_guid_does_not_overwrite_another_episode() {
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        cat.merge_podcast_episodes("s", &[podcast_item("1", "u1", "One", 10)], 1)
            .unwrap();
        cat.merge_podcast_episodes("s", &[podcast_item("x", "u1", "One", 10)], 2)
            .unwrap();
        let both = [
            podcast_item("1", "u9", "Nine", 90),
            podcast_item("x", "u1", "One", 10),
        ];
        assert_eq!(cat.merge_podcast_episodes("s", &both, 3).unwrap(), 1);
        assert_eq!(cat.podcast_episodes("s").len(), 2);
        assert_eq!(episode(&cat, "1").title, "One");
    }

    #[test]
    fn a_player_reports_what_was_played_since_last_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        let items = [
            podcast_item("a", "ua", "A", 1),
            podcast_item("b", "ub", "B", 2),
        ];
        cat.merge_podcast_episodes("s", &items, 1).unwrap();
        let on = |id: &str, plays, position_ms| OnPlayer {
            show: "s".into(),
            episode: id.into(),
            object: "x".into(),
            plays,
            position_ms,
        };
        let state = |cat: &Catalog, id: &str| {
            let e = episode(cat, id);
            (e.played, e.position_ms)
        };
        cat.read_podcast_player("ipod", &[on("a", 0, 400_000), on("b", 1, 0)])
            .unwrap();
        assert_eq!(state(&cat, "a"), (false, 400_000));
        assert_eq!(state(&cat, "b"), (true, 0));
        // another player is behind: the furthest wins
        cat.read_podcast_player("zune", &[on("a", 0, 100_000)])
            .unwrap();
        assert_eq!(state(&cat, "a"), (false, 400_000));
        // marked unplayed: the same reading again does not undo that
        cat.mark_podcast_played("s", "b", false).unwrap();
        cat.read_podcast_player("ipod", &[on("a", 0, 400_000), on("b", 1, 0)])
            .unwrap();
        assert_eq!(state(&cat, "b"), (false, 0));
        // left in the credits
        cat.read_podcast_player("ipod", &[on("a", 0, 960_000)])
            .unwrap();
        assert!(state(&cat, "a").0);
        assert_eq!(cat.podcast_on_player("ipod").len(), 1);
        assert_eq!(cat.podcast_on_player("zune").len(), 1);
    }

    struct NetworkPrefix;
    impl NetworkPrefix {
        fn new(prefix: &str) -> Self {
            storage::set_network_prefix_for_test(Some(prefix.to_string()));
            Self
        }
    }
    impl Drop for NetworkPrefix {
        fn drop(&mut self) {
            storage::set_network_prefix_for_test(None);
        }
    }

    #[test]
    fn old_catalogs_gain_tag_columns_and_a_full_reindex_reads_them() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(lib.join("Jamal/Live")).unwrap();
        let file = lib.join("Jamal/Live/01.flac");
        std::fs::write(
            &file,
            crate::keys::test_flac(
                [3; 16],
                &[
                    "ARTIST=Ahmad Jamal",
                    "TITLE=Poinciana",
                    "GENRE=Jazz",
                    "DATE=1958",
                ],
            ),
        )
        .unwrap();
        let db = tmp.path().join("cat.sqlite");
        let src = lib.to_string_lossy().into_owned();
        {
            let mut cat = Catalog::open(Some(&db)).unwrap();
            cat.refresh_source(&src, RefreshOpts::default(), None);
            // as an older version left it: tags read, but no genre or year
            cat.db
                .execute_batch("UPDATE files SET genre = '', year = 0, tags_v = 0")
                .unwrap();
            // and an old schema is upgraded in place
            cat.db
                .execute_batch("ALTER TABLE files DROP COLUMN album_artist")
                .unwrap();
        }
        let mut cat = Catalog::open(Some(&db)).unwrap();
        let row = |cat: &Catalog| {
            cat.files_for(KIND_SOURCE, Some(&src))
                .into_iter()
                .next()
                .unwrap()
        };
        assert_eq!((row(&cat).genre.as_str(), row(&cat).year), ("", 0));
        // the everyday (fast) index leaves unchanged files alone
        cat.refresh_source(
            &src,
            RefreshOpts {
                fast: true,
                ..RefreshOpts::default()
            },
            None,
        );
        assert_eq!(row(&cat).genre, "");
        // a full re-index reads them once
        cat.refresh_source(&src, RefreshOpts::default(), None);
        let r = row(&cat);
        assert_eq!(
            (r.genre.as_str(), r.year, r.artist.as_str()),
            ("Jazz", 1958, "Ahmad Jamal")
        );
    }

    #[test]
    fn a_full_reindex_reads_wav_and_m4a_tags_the_old_reader_left_out() {
        use lofty::config::WriteOptions;
        use lofty::tag::{Accessor, Tag, TagExt, TagType};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(lib.join("Stooges/Raw Power")).unwrap();
        let wav = lib.join("Stooges/Raw Power/01 Search and Destroy.wav");
        std::fs::write(&wav, tiny_wav()).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_artist("Iggy and The Stooges".into());
        tag.set_title("Search and Destroy".into());
        tag.set_album("Raw Power".into());
        tag.save_to_path(&wav, WriteOptions::default()).unwrap();
        let flac = lib.join("Stooges/Raw Power/02.flac");
        std::fs::write(
            &flac,
            crate::keys::test_flac([4; 16], &["ARTIST=The Stooges", "TITLE=Gimme Danger"]),
        )
        .unwrap();
        let db = tmp.path().join("cat.sqlite");
        let src = lib.to_string_lossy().into_owned();
        let mut cat = Catalog::open(Some(&db)).unwrap();
        cat.refresh_source(&src, RefreshOpts::default(), None);
        // as reader version 1 left them: the WAV named from its file only, and
        // a FLAC row marked so it shows whether it is read again
        cat.db
            .execute_batch(
                "UPDATE files SET artist = '', album = '', title = '01 Search and Destroy', tags_v = 1 \
                 WHERE suffix = '.wav'; \
                 UPDATE files SET artist = 'not read again', tags_v = 1 WHERE suffix = '.flac';",
            )
            .unwrap();
        let rows = |cat: &Catalog| {
            let mut r = cat.files_for(KIND_SOURCE, Some(&src));
            r.sort_by(|a, b| a.rel.cmp(&b.rel));
            r
        };
        cat.refresh_source(
            &src,
            RefreshOpts {
                fast: true,
                ..RefreshOpts::default()
            },
            None,
        );
        assert_eq!(rows(&cat)[0].artist, "", "the everyday index leaves it");
        cat.refresh_source(&src, RefreshOpts::default(), None);
        let r = rows(&cat);
        assert_eq!(
            (
                r[0].artist.as_str(),
                r[0].album.as_str(),
                r[0].title.as_str()
            ),
            ("Iggy and The Stooges", "Raw Power", "Search and Destroy")
        );
        assert_eq!(
            r[1].artist, "The Stooges",
            "FLAC is read again for its length"
        );
    }

    #[test]
    fn a_flac_length_is_kept_for_the_zune_estimate() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib/A/B");
        std::fs::create_dir_all(&lib).unwrap();
        let mut bytes = crate::keys::test_flac([5; 16], &["ARTIST=A", "TITLE=T"]);
        // three minutes at 44.1 kHz
        let packed: u64 = (44100u64 << 44) | (15u64 << 36) | (44100 * 180);
        bytes[18..26].copy_from_slice(&packed.to_be_bytes());
        std::fs::write(lib.join("01 T.flac"), bytes).unwrap();
        let src = tmp.path().join("lib").to_string_lossy().into_owned();
        let mut cat = Catalog::open(Some(&tmp.path().join("c.sqlite"))).unwrap();
        cat.refresh_source(&src, RefreshOpts::default(), None);
        let key = cat.files_for(KIND_SOURCE, Some(&src))[0]
            .content_key
            .clone();
        assert_eq!(cat.length_ms(&key), Some(180_000));
        // 180 s of 256k AAC: about 5.8 MB
        let est = crate::zune::convert::estimated_size(180_000);
        assert!((5_700_000..5_900_000).contains(&est), "{est}");
    }

    fn tiny_wav() -> Vec<u8> {
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes());
        fmt.extend_from_slice(&1u16.to_le_bytes());
        fmt.extend_from_slice(&44100u32.to_le_bytes());
        fmt.extend_from_slice(&88200u32.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&16u16.to_le_bytes());
        let mut chunks = Vec::new();
        chunks.extend_from_slice(b"fmt ");
        chunks.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        chunks.extend_from_slice(&fmt);
        chunks.extend_from_slice(b"data");
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(b"abcd");
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((chunks.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend(chunks);
        out
    }

    #[test]
    fn migrated_row_keeps_key_when_network_mtime_moves() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("catalog.sqlite");
        let src = tmp.path().join("lib");
        let album = src.join("Artist").join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let audio = album.join("01.flac");
        std::fs::write(&audio, b"not-audio").unwrap();
        let src_s = src.to_string_lossy().into_owned();
        let size = std::fs::metadata(&audio).unwrap().len() as i64;
        {
            let _ = Catalog::open(Some(&db_path)).unwrap();
        }
        let serial = volume::source_serial(&src_s);
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO volumes(kind, serial, label, last_root, scanned_at) VALUES ('source', ?, 'library', ?, 1)",
                params![serial, src_s],
            )
            .unwrap();
            let vid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO files(volume_id, rel, rel_fold, size, mtime, content_key, suffix, seen_at) \
                 VALUES (?, 'Artist\\Album\\01.flac', 'artist\\album\\01.flac', ?, 1, 'mp3-legacy', '.flac', 1)",
                params![vid, size],
            )
            .unwrap();
            conn.execute("DELETE FROM meta WHERE key = 'rel_canonical'", [])
                .unwrap();
        }
        let mut cat = Catalog::open(Some(&db_path)).unwrap();
        let rows = cat.files_for(KIND_SOURCE, Some(&src_s));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rel, "Artist/Album/01.flac");
        assert_eq!(rows[0].content_key, "mp3-legacy");
        let _net = NetworkPrefix::new(&src_s);
        File::options()
            .write(true)
            .open(&audio)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000))
            .unwrap();
        let stats = cat.refresh_source(&src_s, RefreshOpts::default(), None);
        assert_eq!(stats.unchanged, 1, "{stats:?}");
        assert_eq!(stats.added, 0);
        assert_eq!(stats.removed, 0);
        assert_eq!(stats.updated, 0);
        let rows = cat.files_for(KIND_SOURCE, Some(&src_s));
        assert_eq!(rows[0].content_key, "mp3-legacy");
    }

    #[test]
    fn dest_keeps_manifest_key_and_reads_empty_header() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("catalog.sqlite");
        let music = tmp.path().join("MUSIC");
        let artist = music.join("Artist");
        std::fs::create_dir_all(&artist).unwrap();
        std::fs::write(artist.join("a.flac"), b"not-flac").unwrap();
        std::fs::write(artist.join("b.wav"), tiny_wav()).unwrap();
        let flac_size = std::fs::metadata(artist.join("a.flac")).unwrap().len();
        let manifest = format!(
            "# sony-sync manifest\tsource_size\tsource_mtime\tcopy_size\tcontent_key\nArtist\\a.flac\t{flac_size}\t1.000000\t{flac_size}\tmp3-legacy\n"
        );
        std::fs::write(music.join(".sony-sync-manifest.tsv"), manifest).unwrap();
        let music_s = music.to_string_lossy().into_owned();
        let mut cat = Catalog::open(Some(&db_path)).unwrap();
        cat.refresh_dest(&music_s, KIND_INTERNAL, RefreshOpts::default(), None);
        let rows = cat.files_for(KIND_INTERNAL, Some(&music_s));
        let flac = rows
            .iter()
            .find(|r| r.rel.ends_with("a.flac"))
            .expect("flac");
        let wav = rows.iter().find(|r| r.rel.ends_with("b.wav")).expect("wav");
        assert_eq!(flac.content_key, "mp3-legacy");
        assert!(wav.content_key.starts_with("wav-"), "{}", wav.content_key);
    }
}
