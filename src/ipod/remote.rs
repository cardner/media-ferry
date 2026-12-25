//! Plays counted elsewhere (ListenBrainz) matched to tracks on the iPod.
//!
//! They are stored apart from the device's own tally (`remote_plays` in the cache)
//! and the iTunesDB shows the larger of the two, so a play that is both counted
//! in `Play Counts` and uploaded is never counted twice.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::cache::Row;
use crate::song_key::{loose_key, norm_title, track_key};

/// One recording's plays, as the source names it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemotePlay {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub plays: u32,
    /// Unix seconds, 0 = unknown.
    pub last_played: i64,
}

#[derive(Clone, Debug, Default)]
pub struct RemotePlays {
    /// All-time counts. They replace every stored count.
    pub counts: Vec<RemotePlay>,
    /// Single listens newer than the last pull; they only move last-played.
    pub recent: Vec<RemotePlay>,
}

/// Fetches plays. Called with the newest listen time the previous pull saw
/// (0 on the first pull).
pub type FetchPlays = dyn FnMut(i64) -> Result<RemotePlays, String> + Send;

#[derive(Clone)]
pub struct PlaysSource(pub Arc<Mutex<Box<FetchPlays>>>);

impl PlaysSource {
    pub fn new(fetch: impl FnMut(i64) -> Result<RemotePlays, String> + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Box::new(fetch))))
    }
    pub fn fetch(&self, since: i64) -> Result<RemotePlays, String> {
        let mut f = self
            .0
            .lock()
            .map_err(|_| "play-count source poisoned".to_string())?;
        f(since)
    }
}

impl std::fmt::Debug for PlaysSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlaysSource")
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct MatchReport {
    /// Count rows that matched at least one iPod track.
    pub matched: usize,
    pub unmatched: usize,
    /// iPod tracks that now carry a remote count.
    pub tracks: usize,
}

struct Index {
    strict: HashMap<String, Vec<(u32, String)>>,
    loose: HashMap<String, Vec<(u32, String)>>,
}

impl Index {
    fn new<'a>(rows: impl Iterator<Item = &'a Row>) -> Self {
        let mut idx = Index {
            strict: HashMap::new(),
            loose: HashMap::new(),
        };
        for r in rows {
            let Some(t) = &r.tags else { continue };
            let artist = if t.artist.trim().is_empty() {
                &t.album_artist
            } else {
                &t.artist
            };
            if artist.trim().is_empty() || t.title.trim().is_empty() {
                continue;
            }
            let album = norm_title(&t.album);
            idx.strict
                .entry(track_key(artist, &t.title))
                .or_default()
                .push((r.id, album.clone()));
            idx.loose
                .entry(loose_key(artist, &t.title))
                .or_default()
                .push((r.id, album));
        }
        idx
    }

    /// Track ids for one remote row: exact artist + title, else the primary
    /// artist; among several, those on the same album when any are.
    fn find(&self, p: &RemotePlay) -> Vec<u32> {
        let hits = self
            .strict
            .get(&track_key(&p.artist, &p.title))
            .or_else(|| self.loose.get(&loose_key(&p.artist, &p.title)));
        let Some(hits) = hits else { return Vec::new() };
        let album = norm_title(&p.album);
        let same: Vec<u32> = hits
            .iter()
            .filter(|(_, a)| !album.is_empty() && *a == album)
            .map(|(id, _)| *id)
            .collect();
        if same.is_empty() {
            hits.iter().map(|(id, _)| *id).collect()
        } else {
            same
        }
    }
}

/// New `(plays, last_played)` per track id. `counts` replace the stored plays
/// unless there are none; last-played only ever moves forward.
pub fn match_plays<'a>(
    rows: impl Iterator<Item = &'a Row>,
    fetched: &RemotePlays,
    stored: &HashMap<u32, (u32, i64)>,
) -> (HashMap<u32, (u32, i64)>, MatchReport) {
    let rows: Vec<&Row> = rows.collect();
    let idx = Index::new(rows.iter().copied());
    // no stats (not computed yet, HTTP 204): keep the stored counts
    let keep_counts = fetched.counts.is_empty();
    let mut out: HashMap<u32, (u32, i64)> = rows
        .iter()
        .filter_map(|r| {
            stored
                .get(&r.id)
                .map(|&(n, last)| (r.id, (if keep_counts { n } else { 0 }, last)))
        })
        .collect();
    let mut report = MatchReport::default();
    for c in &fetched.counts {
        let ids = idx.find(c);
        if ids.is_empty() {
            report.unmatched += 1;
            continue;
        }
        report.matched += 1;
        for id in ids {
            let e = out.entry(id).or_default();
            e.0 += c.plays;
            e.1 = e.1.max(c.last_played);
        }
    }
    for l in &fetched.recent {
        for id in idx.find(l) {
            let e = out.entry(id).or_default();
            e.1 = e.1.max(l.last_played);
        }
    }
    out.retain(|_, v| *v != (0, 0));
    report.tracks = out.values().filter(|v| v.0 > 0).count();
    (out, report)
}

#[cfg(test)]
mod tests {
    use super::super::tags::TagInfo;
    use super::*;

    fn row(id: u32, artist: &str, title: &str, album: &str) -> Row {
        Row {
            id,
            path: format!("Music/{id}.mp3"),
            tags: Some(TagInfo {
                artist: artist.into(),
                title: title.into(),
                album: album.into(),
                ..TagInfo::default()
            }),
            ..Row::default()
        }
    }

    fn play(artist: &str, title: &str, album: &str, plays: u32, last: i64) -> RemotePlay {
        RemotePlay {
            artist: artist.into(),
            title: title.into(),
            album: album.into(),
            plays,
            last_played: last,
        }
    }

    #[test]
    fn counts_match_by_key_and_prefer_the_same_album() {
        let rows = [
            row(1, "Queen", "Night", "Opera"),
            row(2, "Queen", "Night", "Greatest Hits"),
            row(
                3,
                "Queen feat. Bowie",
                "Pressure (2011 Remaster)",
                "Hot Space",
            ),
            row(4, "Other", "Song", "X"),
        ];
        let fetched = RemotePlays {
            counts: vec![
                play("Queen", "Night", "Opera", 7, 0),
                play("Queen", "Pressure", "", 4, 0),
                play("Nobody", "Nothing", "", 9, 0),
            ],
            recent: vec![play("queen", "night", "Greatest Hits", 0, 1_700_000_000)],
        };
        let (out, report) = match_plays(rows.iter(), &fetched, &HashMap::new());
        assert_eq!(out.get(&1), Some(&(7, 0)));
        assert_eq!(out.get(&2), Some(&(0, 1_700_000_000)));
        assert_eq!(
            out.get(&3),
            Some(&(4, 0)),
            "feat. and remaster noise are ignored"
        );
        assert!(!out.contains_key(&4));
        assert_eq!(
            report,
            MatchReport {
                matched: 2,
                unmatched: 1,
                tracks: 2
            }
        );
    }

    #[test]
    fn counts_replace_stored_but_last_played_only_moves_forward() {
        let rows = [row(1, "A", "T", "Al"), row(2, "B", "U", "Al")];
        let stored = HashMap::from([
            (1, (50, 1_800_000_000)),
            (2, (9, 1_600_000_000)),
            (99, (3, 5)),
        ]);
        let fetched = RemotePlays {
            counts: vec![play("A", "T", "", 12, 0)],
            recent: vec![play("A", "T", "", 0, 1_700_000_000)],
        };
        let (out, _) = match_plays(rows.iter(), &fetched, &stored);
        assert_eq!(out.get(&1), Some(&(12, 1_800_000_000)));
        assert_eq!(
            out.get(&2),
            Some(&(0, 1_600_000_000)),
            "dropped from the top list: count cleared"
        );
        assert!(!out.contains_key(&99), "track no longer on the iPod");
    }

    #[test]
    fn empty_stats_keep_stored_counts() {
        let rows = [row(1, "A", "T", "Al")];
        let stored = HashMap::from([(1, (50, 10))]);
        let fetched = RemotePlays {
            counts: vec![],
            recent: vec![play("A", "T", "", 0, 20)],
        };
        let (out, _) = match_plays(rows.iter(), &fetched, &stored);
        assert_eq!(out.get(&1), Some(&(50, 20)));
    }

    #[test]
    fn one_recording_on_two_albums_counts_on_both_when_no_album_given() {
        let rows = [row(1, "A", "T", "One"), row(2, "A", "T", "Two")];
        let fetched = RemotePlays {
            counts: vec![play("A", "T", "Three", 5, 0)],
            recent: vec![],
        };
        let (out, _) = match_plays(rows.iter(), &fetched, &HashMap::new());
        assert_eq!(out.get(&1), Some(&(5, 0)));
        assert_eq!(out.get(&2), Some(&(5, 0)));
    }
}
