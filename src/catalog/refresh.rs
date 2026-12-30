//! Brings the catalog up to date with the files in a library or on a player.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{params, Connection};

use super::{
    bump_library_generation, Catalog, ProgressFn, RefreshOpts, RefreshStats, KIND_SOURCE,
    MTIME_TOLERANCE, TAGS_VERSION,
};
use crate::util::clock;
use crate::{keys, manifest, storage};

impl Catalog {
    pub fn refresh_source(
        &mut self,
        source_dir: &str,
        opts: RefreshOpts,
        progress: Option<ProgressFn<'_>>,
    ) -> RefreshStats {
        let _span = crate::trace::span("catalog.refresh_source");
        let (mut changed, _) = self.library_version(source_dir);
        let stats = self.refresh(KIND_SOURCE, source_dir, false, opts, progress);
        if stats.changed() {
            bump_library_generation();
            changed = clock::now().as_secs_f64();
        }
        self.note_library_change(source_dir, changed);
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
        let stamp = clock::now().as_secs_f64();
        let mut on_player = None;
        if dest && opts.walk {
            match storage::walk_player(root) {
                Ok(files) => on_player = Some(files),
                // never taken for a player with fewer songs
                Err(why) => {
                    stats.failed = Some(why.to_string());
                    return stats;
                }
            }
            // before anything is saved as the usual card's
            self.tell_cards_apart(kind, root);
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

        // Folder times only for a local library: device folders are skipped by
        // the catalog already, and adb/mtp have no folder times to trust.
        let found = match on_player {
            None if !storage::is_remote(root) => self.walk_library(volume_id, root, opts.fast),
            files => Found {
                files: files.unwrap_or_else(|| storage::walk_files(root, false)),
                ..Found::default()
            },
        };
        let live = one_per_path(found.files);
        // A library with nothing in it is far more often a drive that is not
        // mounted than one that was emptied: keep what was read from it.
        if !dest && live.is_empty() {
            stats.nothing_found = true;
            let _ = save_case_twins(&self.db, volume_id, &found.twins);
            return stats;
        }

        let mut known = self.known_rows(volume_id);
        let total = live.len();
        let (renamed, changed) = compare(root, live, &mut known, progress.as_mut());
        stats.unchanged = (total - changed.len()) as u32;
        stats.renamed = renamed.len() as u32;
        self.save_renames(&renamed);
        let read = if opts.enrich {
            read_files(root, dest, changed, |_, _| {})
        } else {
            changed.into_iter().map(keep_as_read).collect()
        };
        let scan = Scan {
            volume_id,
            stamp,
            read,
            tags_v: if opts.enrich { TAGS_VERSION } else { 0 },
            // no file was found for these
            gone: known.into_values().map(|row| row.id).collect(),
            dirs: found.dirs,
            companions: one_per_path(found.companions),
            twins: found.twins,
        };
        if let Ok(tx) = self.db.transaction() {
            // all of it or nothing, so that the next scan finds what this one missed
            if scan.save(&tx, &mut stats).is_ok() {
                let _ = tx.commit();
            }
        }
        // a full library re-index also reads tags the older reader missed
        if !dest && opts.enrich && !opts.fast {
            self.enrich_rows(volume_id, root, dest, true, &mut stats, progress);
        }
        self.checkpoint();
        stats
    }

    /// A Walkman on Wi-Fi does not say which SD card is in it. The files the
    /// catalog has of the usual one tell.
    pub(crate) fn tell_cards_apart(&self, kind: &str, root: &str) {
        let Some(serial) = storage::usual_card(root) else {
            return;
        };
        let mut usual = HashSet::new();
        let sql = "SELECT f.rel_fold FROM files f JOIN volumes v ON v.id = f.volume_id \
                   WHERE v.kind = ? AND v.serial = ?";
        if let Ok(mut stmt) = self.db.prepare(sql) {
            if let Ok(rows) = stmt.query_map(params![kind, serial], |row| row.get(0)) {
                usual.extend(rows.flatten());
            }
        }
        storage::compare_card(root, &usual);
    }

    /// The files in a library. With `fast`, a folder whose time has not changed
    /// since the last walk is not listed: its files are those the catalog has.
    fn walk_library(&self, volume_id: i64, root: &str, fast: bool) -> Found {
        // a catalog from before companions were kept: every folder is listed
        // once, or those in unchanged folders would never be found
        let fast = fast && self.is_flagged(volume_id, "companions_complete");
        let prev_dirs = if fast {
            self.dir_times(volume_id)
        } else {
            HashMap::new()
        };
        let trust = fast && self.is_flagged(volume_id, "dirs_complete");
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
        let (mut files, mut companions) = (walk.files, walk.companions);
        let mut twins = walk.twins;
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
            for (table, found) in [("files", &mut files), ("companions", &mut companions)] {
                found.extend(self.files_in_dirs(table, volume_id, &unchanged, &kept, &unreadable));
            }
        }
        Found {
            files,
            companions,
            dirs: Some(walk.dirs),
            twins,
        }
    }

    /// The rows of a volume, by folded rel.
    fn known_rows(&self, volume_id: i64) -> HashMap<String, Existing> {
        let mut known = HashMap::new();
        let sql = format!("SELECT {EXISTING} FROM files WHERE volume_id = ?");
        if let Ok(mut stmt) = self.db.prepare(&sql) {
            if let Ok(rows) = stmt.query_map(params![volume_id], Existing::from_row) {
                known.extend(rows.flatten().map(|row| (row.rel_fold.clone(), row)));
            }
        }
        known
    }

    /// The paths of files whose name is now spelled another way, by row id.
    /// The other rows of a scan are not written: most scans change none.
    fn save_renames(&mut self, renamed: &[(i64, String)]) {
        if renamed.is_empty() {
            return;
        }
        if let Ok(tx) = self.db.transaction() {
            if let Ok(mut rename) = tx.prepare("UPDATE files SET rel = ? WHERE id = ?") {
                for (id, rel) in renamed {
                    let _ = rename.execute(params![rel, id]);
                }
            }
            let _ = tx.commit();
        }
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

    /// Whether what a walk saves of this volume is all there. `dirs_complete`:
    /// every folder, with its path, so an unchanged folder's subfolders can be
    /// taken from the list without listing the folder. `companions_complete`:
    /// the pictures and `.nfo` files of every folder.
    pub(super) fn is_flagged(&self, volume_id: i64, flag: &str) -> bool {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key = ?",
                params![format!("{flag}:{volume_id}")],
                |r| r.get::<_, String>(0),
            )
            .is_ok_and(|v| v == "1")
    }

    /// Files in `table` (`files` or `companions`) directly inside `dirs`,
    /// anywhere under `subtrees`, or named in `files` (folded rels), as walk
    /// entries, so they count as seen.
    fn files_in_dirs(
        &self,
        table: &str,
        volume_id: i64,
        dirs: &HashSet<String>,
        subtrees: &[String],
        files: &HashSet<String>,
    ) -> Vec<(String, u64, f64)> {
        let mut out = Vec::new();
        let sql = format!("SELECT rel, rel_fold, size, mtime FROM {table} WHERE volume_id = ?");
        if let Ok(mut stmt) = self.db.prepare(&sql) {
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
        let mut jobs = Vec::new();
        let sql = format!(
            "SELECT {EXISTING}, suffix FROM files WHERE volume_id = ?1 \
             AND (content_key = '' OR (artist = '' AND title = '') OR (?2 AND (tags_v < 1 \
             OR (tags_v < ?3 AND suffix IN (SELECT value FROM json_each(?4))))))"
        );
        if let Ok(mut stmt) = self.db.prepare(&sql) {
            // versions 2 and 3 read tags and lengths of FLAC, M4A, WAV and the
            // like: only those are read again
            let lofty = serde_json::to_string(crate::keys::CONVERTED).unwrap_or_default();
            let wanted = params![volume_id, retag, TAGS_VERSION, lofty];
            if let Ok(rows) = stmt.query_map(wanted, |row| {
                let known = Existing::from_row(row)?;
                Ok(EnrichJob {
                    rel: known.rel.clone(),
                    folded: known.rel_fold.clone(),
                    size: known.size,
                    mtime: known.mtime,
                    suffix: row.get(13)?,
                    prev: Some(known),
                })
            }) {
                jobs.extend(rows.flatten());
            }
        }
        // a song in one of two twins may be read from the other, or not found
        let twins = self.case_twins_in(volume_id);
        jobs.retain(|job| !twins.iter().any(|t| t.holds(&job.folded)));
        let total = jobs.len().max(1);
        let enriched = read_files(root, dest, jobs, |index, rel| {
            if let Some(cb) = progress.as_mut() {
                if index == 0 || (index + 1) % 64 == 0 {
                    cb(rel, index + 1, total);
                }
            }
        });
        if let Ok(tx) = self.db.transaction() {
            for Read { job, key, tags } in enriched {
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

/// What a walk finds.
#[derive(Default)]
struct Found {
    /// Rel, size and time.
    files: Vec<(String, u64, f64)>,
    /// A library's pictures and `.nfo` files.
    companions: Vec<(String, u64, f64)>,
    /// A library's folders with their times, for the next fast walk.
    dirs: Option<Vec<(String, f64, String)>>,
    twins: Vec<storage::CaseTwins>,
}

/// The columns of an [`Existing`], in its order.
const EXISTING: &str = "id, rel_fold, size, mtime, content_key, artist, title, album, track_no, \
                        album_artist, genre, year, rel";

/// A file as the catalog has it.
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
    rel: String,
}

impl Existing {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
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
            rel: row.get(12)?,
        })
    }
}

/// Of files whose paths fold to the same, always the same one.
fn one_per_path(files: Vec<(String, u64, f64)>) -> Vec<(String, u64, f64)> {
    let mut by_fold: HashMap<String, (String, u64, f64)> = HashMap::new();
    for (rel, size, mtime) in files {
        let file = (storage::display_rel(&rel), size, mtime);
        by_fold
            .entry(storage::fold_rel(&rel))
            .and_modify(|held| {
                if file.0 < held.0 {
                    *held = file.clone();
                }
            })
            .or_insert(file);
    }
    by_fold.into_values().collect()
}

/// The files found that are to be read, and before them those that are as the
/// catalog has them but for the spelling of their path (row id and path). Takes
/// the rows of all files found out of `known`.
fn compare(
    root: &str,
    live: Vec<(String, u64, f64)>,
    known: &mut HashMap<String, Existing>,
    mut progress: Option<&mut ProgressFn<'_>>,
) -> (Vec<(i64, String)>, Vec<EnrichJob>) {
    // a share's file times differ from one computer to the next
    let any_time = storage::is_network_fs(root);
    let total = live.len();
    let (mut renamed, mut changed) = (Vec::new(), Vec::new());
    for (index, (rel, size, mtime)) in live.into_iter().enumerate() {
        if let Some(cb) = progress.as_mut() {
            if index == 0 || (index + 1) % 64 == 0 || index + 1 == total {
                let folder = Path::new(&rel).components().next();
                let folder = folder.map(|c| c.as_os_str().to_string_lossy());
                cb(&folder.unwrap_or_default(), index + 1, total);
            }
        }
        let folded = storage::fold_rel(&rel);
        let prev = known.remove(&folded);
        match prev {
            Some(p)
                if p.size == size && (any_time || (p.mtime - mtime).abs() <= MTIME_TOLERANCE) =>
            {
                if p.rel != rel {
                    renamed.push((p.id, rel));
                }
            }
            prev => changed.push(EnrichJob {
                prev,
                suffix: Path::new(&rel)
                    .extension()
                    .map(|s| format!(".{}", s.to_string_lossy().to_ascii_lowercase()))
                    .unwrap_or_default(),
                rel,
                folded,
                size,
                mtime,
            }),
        }
    }
    (renamed, changed)
}

/// Reads the key and tags of each file: of a library on this computer, many at
/// once. `reading` is called with each file's place and rel when it is one by one.
fn read_files(
    root: &str,
    dest: bool,
    jobs: Vec<EnrichJob>,
    mut reading: impl FnMut(usize, &str),
) -> Vec<Read> {
    let on_player = dest.then(|| manifest::Manifest::load(root));
    let read = |job: EnrichJob| {
        let (key, tags) = enrich_one(root, dest, &job, on_player.as_ref());
        Read { job, key, tags }
    };
    let far = || storage::is_remote(root) || storage::is_network_fs(root);
    if jobs.len() > 4 && !dest && !far() {
        use rayon::prelude::*;
        return jobs.into_par_iter().map(read).collect();
    }
    let mut out = Vec::with_capacity(jobs.len());
    for (index, job) in jobs.into_iter().enumerate() {
        reading(index, &job.rel);
        out.push(read(job));
    }
    out
}

/// A changed file that is not to be read now keeps what its row has.
fn keep_as_read(job: EnrichJob) -> Read {
    let prev = job.prev.as_ref();
    Read {
        key: prev.map(|p| p.content_key.clone()).unwrap_or_default(),
        tags: prev_tags(&job),
        job,
    }
}

/// A file with its key and tags.
struct Read {
    job: EnrichJob,
    key: String,
    tags: keys::Tags,
}

/// What a walk changes in the catalog.
struct Scan {
    volume_id: i64,
    stamp: f64,
    read: Vec<Read>,
    /// The tag reader's version: 0 when the files were not read.
    tags_v: i32,
    /// Rows with no file any more.
    gone: Vec<i64>,
    dirs: Option<Vec<(String, f64, String)>>,
    companions: Vec<(String, u64, f64)>,
    twins: Vec<storage::CaseTwins>,
}

impl Scan {
    /// One row that cannot be written does not stop the others.
    fn save(&self, tx: &Connection, stats: &mut RefreshStats) -> rusqlite::Result<()> {
        let mut insert = tx.prepare(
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
        )?;
        let mut update = tx.prepare(
            "UPDATE files SET rel = ?, size = ?, mtime = ?, content_key = ?, \
             artist = ?, title = ?, album = ?, track_no = ?, suffix = ?, seen_at = ?, \
             album_artist = ?, genre = ?, year = ?, tags_v = MAX(tags_v, ?), \
             length_ms = MAX(length_ms, ?) WHERE id = ?",
        )?;
        for Read { job, key, tags } in &self.read {
            if !key.is_empty() {
                stats.keyed += 1;
            }
            if let Some(prev) = &job.prev {
                let _ = update.execute(params![
                    job.rel,
                    job.size as i64,
                    job.mtime,
                    key,
                    tags.best_artist(),
                    tags.title,
                    tags.album,
                    tags.track_no,
                    job.suffix,
                    self.stamp,
                    tags.album_artist,
                    tags.genre,
                    tags.year,
                    self.tags_v,
                    tags.length_ms,
                    prev.id
                ]);
                stats.updated += 1;
            } else {
                let _ = insert.execute(params![
                    self.volume_id,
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
                    self.stamp,
                    tags.album_artist,
                    tags.genre,
                    tags.year,
                    self.tags_v,
                    tags.length_ms
                ]);
                stats.added += 1;
            }
        }
        for id in &self.gone {
            let _ = tx.execute("DELETE FROM files WHERE id = ?", params![id]);
            stats.removed += 1;
        }
        let _ = tx.execute(
            "UPDATE volumes SET scanned_at = ? WHERE id = ?",
            params![self.stamp, self.volume_id],
        );
        match &self.dirs {
            Some(dirs) => {
                self.save_companions(tx)?;
                self.save_dirs(tx, dirs)
            }
            None => Ok(()),
        }
    }

    /// All of them or an error, which undoes the scan: a fast walk takes those
    /// of unchanged folders from here.
    fn save_companions(&self, tx: &Connection) -> rusqlite::Result<()> {
        tx.execute(
            "DELETE FROM companions WHERE volume_id = ?",
            params![self.volume_id],
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO companions(volume_id, rel_fold, rel, size, mtime) VALUES (?, ?, ?, ?, ?)",
        )?;
        for (rel, size, mtime) in &self.companions {
            let folded = storage::fold_rel(rel);
            insert.execute(params![self.volume_id, folded, rel, *size as i64, mtime])?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?, '1')",
            params![format!("companions_complete:{}", self.volume_id)],
        )?;
        Ok(())
    }

    /// The folders with their times, and whether all of them were saved: a fast
    /// walk trusts them only then.
    fn save_dirs(&self, tx: &Connection, dirs: &[(String, f64, String)]) -> rusqlite::Result<()> {
        let _ = tx.execute(
            "DELETE FROM dirs WHERE volume_id = ?",
            params![self.volume_id],
        );
        let mut insert = tx.prepare(
            "INSERT OR REPLACE INTO dirs(volume_id, rel_fold, mtime, rel) VALUES (?, ?, ?, ?)",
        )?;
        let mut saved = true;
        for (folded, mtime, rel) in dirs {
            saved &= insert
                .execute(params![self.volume_id, folded, mtime, rel])
                .is_ok();
        }
        let _ = tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)",
            params![
                format!("dirs_complete:{}", self.volume_id),
                if saved { "1" } else { "0" }
            ],
        );
        let _ = save_case_twins(tx, self.volume_id, &self.twins);
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::library_generation;

    /// A share can list two files that are one to this computer, in any order.
    #[test]
    fn of_two_files_with_one_path_it_is_always_the_same_one() {
        let file = |rel: &str, size| (rel.to_string(), size, 0.0);
        let (upper, lower) = (file("Art/Song.mp3", 1), file("art/song.mp3", 2));
        let other = file("Art/Other.mp3", 3);
        for listed in [
            vec![upper.clone(), other.clone(), lower.clone()],
            vec![lower, other.clone(), upper.clone()],
        ] {
            let mut kept = one_per_path(listed);
            kept.sort_by_key(|f| f.1);
            assert_eq!(kept, [upper.clone(), other.clone()]);
        }
    }

    /// What is made from the library's rows is made again only when one of
    /// them changed, whichever scan changed it.
    #[test]
    fn only_a_scan_that_changes_a_row_makes_a_new_version_of_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib");
        let root = lib.to_string_lossy().into_owned();
        std::fs::create_dir_all(lib.join("Art/Alb")).unwrap();
        std::fs::write(lib.join("Art/Alb/1.mp3"), b"one").unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("cat.sqlite"))).unwrap();
        let scan = |cat: &mut Catalog, fast: bool| {
            let generation = library_generation();
            let opts = RefreshOpts {
                walk: true,
                enrich: false,
                fast,
            };
            let stats = cat.refresh_source(&root, opts, None);
            let counted = library_generation() > generation;
            (stats, counted, cat.library_version(&root))
        };
        let (stats, counted, first) = scan(&mut cat, false);
        assert!(stats.added == 1 && counted && first.0 > 0.0 && first.1 == 1);

        for fast in [false, true] {
            let (stats, _, version) = scan(&mut cat, fast);
            assert_eq!((stats.unchanged, stats.changed()), (1, false));
            assert_eq!(version, first, "fast {fast}");
        }

        // the path of a file, spelled another way
        let respelled = "UPDATE files SET rel = 'art/alb/1.MP3'";
        cat.db.execute(respelled, []).unwrap();
        let (stats, counted, second) = scan(&mut cat, false);
        assert_eq!((stats.unchanged, stats.renamed), (1, 1));
        assert!(counted && second.0 > first.0);
        assert_eq!(
            cat.files_for(KIND_SOURCE, Some(&root))[0].rel,
            "Art/Alb/1.mp3"
        );

        std::fs::write(lib.join("Art/Alb/1.mp3"), b"longer").unwrap();
        let (stats, counted, third) = scan(&mut cat, false);
        assert!(stats.updated == 1 && counted && third.0 > second.0);

        // an older version of the app scans it, and says nothing of changes
        let later = "UPDATE volumes SET scanned_at = scanned_at + 5";
        cat.db.execute(later, []).unwrap();
        assert!(cat.library_version(&root).0 > third.0);
    }
}
