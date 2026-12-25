//! Likes as star ratings: a track rated 5 stars on the iPod is liked.
//!
//! RepriseOS and the Apple firmware have no like button, only star ratings,
//! which come back in `Play Counts`. The likes sync reads the ratings the iPod will
//! have after its next merge (cache, then pending `Play Counts`, then ratings queued
//! here). It queues new ratings in the cache (`rating_intents`); `sync_db` applies
//! them after merging `Play Counts`. Queuing matters because `Play Counts` carries
//! the device's rating, which would otherwise overwrite a like written straight
//! into the cache.
//!
//! A like from elsewhere sets 5 stars and remembers the old rating
//! (`liked_by_sync`); an unlike puts it back. A 5-star rating given on the iPod is
//! never cleared by an unlike made elsewhere.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::params;

use super::cache::{Cache, Row};
use super::chunk::ITunesDb;
use super::{device, playcounts, CACHE_PATH};
use crate::storage::target::Target;

/// 5 stars, the only rating that counts as a like.
pub const LIKED: u32 = 100;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS liked_by_sync (id INTEGER PRIMARY KEY, before INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS rating_intents (id INTEGER PRIMARY KEY, rating INTEGER NOT NULL);
";

/// A cached track and the rating it will have after the next iTunesDB write.
#[derive(Clone, Debug)]
pub struct Rated {
    pub row: Row,
    pub rating: u32,
    /// Which file this is: another number when a sync puts another file on the
    /// iPod for the same song, as that one starts with no stars.
    pub file: u32,
}

fn table(cache: &Cache, sql: &str) -> Result<HashMap<u32, u32>> {
    cache.conn().execute_batch(SCHEMA)?;
    let mut stmt = cache.conn().prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)? as u32))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn intents(cache: &Cache) -> Result<HashMap<u32, u32>> {
    table(cache, "SELECT id,rating FROM rating_intents")
}

/// Ratings in a `Play Counts` file the iPod has not merged yet, by track id.
fn pending_play_counts(root: &Path) -> HashMap<u32, u32> {
    let itunes = root.join(device::ITUNES_DIR);
    let (Ok(pc), Ok(db)) = (
        fs::read(itunes.join("Play Counts")),
        fs::read(itunes.join("iTunesDB")),
    ) else {
        return HashMap::new();
    };
    let (Ok(entries), Ok(db)) = (playcounts::parse(&pc), ITunesDb::from_bytes(&db)) else {
        return HashMap::new();
    };
    let tracks = db.tracks();
    if entries.len() != tracks.len() {
        return HashMap::new();
    }
    tracks
        .iter()
        .zip(entries)
        .filter_map(|(m, e)| e.rating.map(|r| (m.get_u32(0x10), r)))
        .collect()
}

/// Track ids on On-The-Go lists not yet turned into ratings.
fn pending_on_the_go(root: &Path) -> std::collections::HashSet<u32> {
    let itunes = root.join(device::ITUNES_DIR);
    let Ok(db) = fs::read(itunes.join("iTunesDB"))
        .map_err(anyhow::Error::from)
        .and_then(|b| ITunesDb::from_bytes(&b))
    else {
        return Default::default();
    };
    let ids: Vec<u32> = db.tracks().iter().map(|m| m.get_u32(0x10)).collect();
    super::otg::read(&itunes, &ids)
        .iter()
        .flat_map(|f| f.ids().collect::<Vec<_>>())
        .collect()
}

fn rated(root: &Path, cache: &Cache, otg_likes: bool) -> Result<Vec<Rated>> {
    let pending = pending_play_counts(root);
    let otg = if otg_likes {
        pending_on_the_go(root)
    } else {
        Default::default()
    };
    let queued = intents(cache)?;
    Ok(cache
        .rows()?
        .into_values()
        .map(|row| {
            let rating = queued
                .get(&row.id)
                .or_else(|| pending.get(&row.id))
                .copied()
                .unwrap_or(row.rating);
            // the next sync rates On-The-Go tracks 5 stars after the queued ratings
            let rating = if otg.contains(&row.id) {
                rating.max(LIKED)
            } else {
                rating
            };
            Rated {
                file: row.id,
                row,
                rating,
            }
        })
        .collect())
}

fn open(root: &Path) -> Result<Cache> {
    let path = root.join(CACHE_PATH);
    anyhow::ensure!(
        path.is_file(),
        "no iPod cache yet: sync the iPod once first"
    );
    Cache::open(&path).with_context(|| format!("iPod cache {}", path.display()))
}

/// Every cached track with the rating it will have after the next sync.
/// `otg_likes`: tracks on On-The-Go count as 5 stars.
pub fn read(root: &Path, otg_likes: bool) -> Result<Vec<Rated>> {
    if is_rockwheel(root) {
        return rockwheel_read(root);
    }
    let cache = open(root)?;
    rated(root, &cache, otg_likes)
}

#[derive(Debug, Default, PartialEq)]
pub struct LikeWrite {
    /// Raised to 5 stars.
    pub liked: usize,
    /// Put back to the rating they had before the sync liked them.
    pub restored: usize,
    /// Not liked anywhere else but kept at 5 stars: rated on the iPod.
    pub kept: Vec<u32>,
    /// Tracks at 5 stars once the queued ratings are applied.
    pub five_star: HashSet<u32>,
    /// Written to the iPod now (RockWheel's own database), not queued for
    /// the next iTunesDB write.
    pub written_now: bool,
}

/// Queue ratings so exactly the tracks in `liked` (plus 5-star ratings given on
/// the iPod) are at 5 stars. Applied by the next iTunesDB write.
pub fn queue_likes(on: &Target, liked: &HashSet<u32>, otg_likes: bool) -> Result<LikeWrite> {
    let root = &on.root();
    if is_rockwheel(root) {
        return rockwheel_write(root, liked);
    }
    let cache = open(root)?;
    let tracks = rated(root, &cache, otg_likes)?;
    let mut ours = table(&cache, "SELECT id,before FROM liked_by_sync")?;
    let mut out = LikeWrite::default();
    let db = cache.conn();
    for t in &tracks {
        let id = t.row.id;
        let want = liked.contains(&id);
        if want && t.rating < LIKED {
            ours.entry(id).or_insert(t.rating);
            db.execute(
                "INSERT OR REPLACE INTO liked_by_sync VALUES (?,?)",
                params![id, ours[&id]],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO rating_intents VALUES (?,?)",
                params![id, LIKED],
            )?;
            out.liked += 1;
            out.five_star.insert(id);
        } else if !want && t.rating >= LIKED {
            match ours.remove(&id) {
                Some(before) => {
                    db.execute("DELETE FROM liked_by_sync WHERE id=?", [id])?;
                    db.execute(
                        "INSERT OR REPLACE INTO rating_intents VALUES (?,?)",
                        params![id, before],
                    )?;
                    out.restored += 1;
                }
                None => {
                    out.kept.push(id);
                    out.five_star.insert(id);
                }
            }
        } else {
            if t.rating < LIKED && ours.remove(&id).is_some() {
                // lowered on the iPod since the sync liked it: the rating is the user's again
                db.execute("DELETE FROM liked_by_sync WHERE id=?", [id])?;
            }
            if t.rating >= LIKED {
                out.five_star.insert(id);
            }
        }
    }
    cache.close(on)?;
    Ok(out)
}

/// Apply queued ratings to the rows (after `Play Counts` is merged) and clear them.
pub fn apply_intents(
    cache: &Cache,
    rows: &mut std::collections::BTreeMap<String, Row>,
) -> Result<usize> {
    let queued = intents(cache)?;
    if queued.is_empty() {
        return Ok(0);
    }
    let mut n = 0;
    for row in rows.values_mut() {
        if let Some(&r) = queued.get(&row.id) {
            row.rating = r;
            cache.put(row)?;
            n += 1;
        }
    }
    cache.conn().execute("DELETE FROM rating_intents", [])?;
    Ok(n)
}

// ── RockWheel ──────────────────────────────────────────────────
//
// RockWheel keeps the ratings of sideloaded songs in its own library
// database, which `tagcache` reads and writes. There is no iTunesDB step, so
// a like is written at once. Ratings run 0..10 there; here they are scaled to
// the iTunesDB's 0..100, so `LIKED` (5 stars) is RockWheel's 10.

/// What the likes sync raised to 5 stars on a RockWheel iPod, by path
/// (lower case), with the rating it had before (0..10).
const ROCKWHEEL_LIKED: &str = ".walkman-sync/rockwheel_likes.json";
const ROCKWHEEL_BACKUP: &str = ".walkman-sync/rockwheel/database_idx.tcd.prev";

/// A RockWheel iPod with a library database to rate.
pub fn is_rockwheel(root: &Path) -> bool {
    super::tagcache::exists(root) && device::detect_firmware(root) == super::Firmware::RockWheel
}

/// Stable id for a song on a RockWheel iPod (its database position changes
/// with every library update).
fn rockwheel_id(path: &str) -> u32 {
    fnv(0x811c_9dc5, path.to_lowercase().as_bytes())
}

/// Stable number for a file: its place and its time, as a file replaced in the
/// same place is another one.
fn rockwheel_file(id: u32, mtime: i32) -> u32 {
    fnv(id, &mtime.to_le_bytes())
}

pub(crate) fn fnv(start: u32, bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(start, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193))
}

fn rockwheel_rated(db: &super::tagcache::Db) -> Vec<Rated> {
    db.entries
        .iter()
        // a podcast's stars are not a liked song
        .filter(|e| !crate::podcast::is_podcast_path(&e.path))
        .map(|e| {
            let tags = super::tags::TagInfo {
                title: e.title.clone(),
                artist: e.artist.clone(),
                artists: vec![e.artist.clone()],
                album: e.album.clone(),
                album_artist: e.album_artist.clone(),
                ..Default::default()
            };
            let row = Row {
                path: e.path.clone(),
                id: rockwheel_id(&e.path),
                tags: Some(tags),
                playcount: e.playcount,
                rating: e.rating * 10,
                last_played: e.last_played,
                ..Default::default()
            };
            Rated {
                file: rockwheel_file(row.id, e.mtime),
                rating: row.rating,
                row,
            }
        })
        .collect()
}

fn rockwheel_read(root: &Path) -> Result<Vec<Rated>> {
    Ok(rockwheel_rated(&super::tagcache::Db::open(root)?))
}

fn load_rockwheel_liked(root: &Path) -> HashMap<String, u32> {
    fs::read_to_string(root.join(ROCKWHEEL_LIKED))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_rockwheel_liked(root: &Path, liked: &HashMap<String, u32>) -> Result<()> {
    let path = root.join(ROCKWHEEL_LIKED);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let sorted: std::collections::BTreeMap<_, _> = liked.iter().collect();
    fs::write(&path, serde_json::to_string_pretty(&sorted)?)?;
    Ok(())
}

/// `queue_likes` for RockWheel: the same rules, written straight into its
/// library database. A 5-star rating given on the iPod is never cleared.
fn rockwheel_write(root: &Path, liked: &HashSet<u32>) -> Result<LikeWrite> {
    let mut db = super::tagcache::Db::open(root)?;
    let mut ours = load_rockwheel_liked(root);
    let mut out = LikeWrite {
        written_now: true,
        ..Default::default()
    };
    let max = super::tagcache::MAX_RATING;
    let mut changes = Vec::new();
    for e in &db.entries {
        let id = rockwheel_id(&e.path);
        let key = e.path.to_lowercase();
        let want = liked.contains(&id);
        if want && e.rating < max {
            ours.entry(key).or_insert(e.rating);
            changes.push((e.index, max));
            out.liked += 1;
            out.five_star.insert(id);
        } else if !want && e.rating >= max {
            match ours.remove(&key) {
                Some(before) => {
                    changes.push((e.index, before.min(max)));
                    out.restored += 1;
                }
                None => {
                    out.kept.push(id);
                    out.five_star.insert(id);
                }
            }
        } else {
            if e.rating < max {
                // lowered on the iPod since the sync liked it: the rating is the user's again
                ours.remove(&key);
            }
            if e.rating >= max {
                out.five_star.insert(id);
            }
        }
    }
    // songs no longer on the iPod are forgotten
    let present: HashSet<String> = db.entries.iter().map(|e| e.path.to_lowercase()).collect();
    ours.retain(|k, _| present.contains(k));
    if !changes.is_empty() {
        for (index, rating) in changes {
            db.set_rating(index, rating);
        }
        db.save(&root.join(ROCKWHEEL_BACKUP))?;
    }
    save_rockwheel_liked(root, &ours)?;
    Ok(out)
}

#[cfg(test)]
mod rockwheel_tests {
    use super::*;

    fn rockwheel(root: &Path, songs: &[(&str, &str, &str, u32)]) {
        super::super::tagcache::tests::fixture(root, songs);
        fs::write(
            root.join(".rockbox/rockbox-info.txt"),
            "Target: ipodvideo\nDistribution: RockWheel\n",
        )
        .unwrap();
    }

    #[test]
    fn rockwheel_five_stars_are_likes_both_ways() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        rockwheel(
            root,
            &[
                ("Music/A/1.flac", "Ann", "One", 6),
                ("Music/A/2.flac", "Ann", "Two", 10),
                ("Music/A/3.flac", "Ann", "Three", 0),
            ],
        );
        assert!(is_rockwheel(root));
        let tracks = read(root, false).unwrap();
        let rating = |title: &str| {
            tracks
                .iter()
                .find(|t| t.row.tags.as_ref().unwrap().title == title)
                .unwrap()
                .rating
        };
        assert_eq!(
            (rating("One"), rating("Two"), rating("Three")),
            (60, LIKED, 0)
        );
        let id = |title: &str| {
            tracks
                .iter()
                .find(|t| t.row.tags.as_ref().unwrap().title == title)
                .unwrap()
                .row
                .id
        };

        // liked elsewhere: One goes to 5 stars; Two (rated on the iPod) stays
        let w = queue_likes(&Target::ipod(root), &[id("One")].into(), false).unwrap();
        assert!(w.written_now);
        assert_eq!((w.liked, w.restored, w.kept.len()), (1, 0, 1));
        let now = |title: &str| {
            read(root, false)
                .unwrap()
                .into_iter()
                .find(|t| t.row.tags.as_ref().unwrap().title == title)
                .unwrap()
                .rating
        };
        assert_eq!(now("One"), LIKED);
        assert_eq!(
            now("Two"),
            LIKED,
            "a 5-star rating given on the iPod is kept"
        );

        // unliked elsewhere: One goes back to its 3 stars
        let w = queue_likes(&Target::ipod(root), &HashSet::new(), false).unwrap();
        assert_eq!(w.restored, 1);
        assert_eq!(now("One"), 60);
        assert!(root.join(ROCKWHEEL_BACKUP).is_file());

        // nothing to change: the database is not rewritten
        let before = fs::metadata(root.join(".rockbox/database_idx.tcd"))
            .unwrap()
            .modified()
            .unwrap();
        queue_likes(&Target::ipod(root), &[id("Two")].into(), false).unwrap();
        let after = fs::metadata(root.join(".rockbox/database_idx.tcd"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn a_file_replaced_in_the_same_place_is_another_file() {
        let of = |path: &str, mtime| rockwheel_file(rockwheel_id(path), mtime);
        assert_eq!(of("Music/A/1.flac", 5), of("music/a/1.FLAC", 5));
        assert_ne!(of("Music/A/1.flac", 5), of("Music/A/1.flac", 6));
        assert_ne!(of("Music/A/1.flac", 5), of("Music/A/2.flac", 5));
    }

    #[test]
    fn plain_rockbox_is_not_rated_here() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::tagcache::tests::fixture(tmp.path(), &[("Music/A/1.flac", "Ann", "One", 6)]);
        fs::write(
            tmp.path().join(".rockbox/rockbox-info.txt"),
            "Target: ipod6g\n",
        )
        .unwrap();
        assert!(!is_rockwheel(tmp.path()));
    }
}
