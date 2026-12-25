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
