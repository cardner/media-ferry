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
            Rated { row, rating }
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
}

/// Queue ratings so exactly the tracks in `liked` (plus 5-star ratings given on
/// the iPod) are at 5 stars. Applied by the next iTunesDB write.
pub fn queue_likes(root: &Path, liked: &HashSet<u32>, otg_likes: bool) -> Result<LikeWrite> {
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
    cache.close()?;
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
