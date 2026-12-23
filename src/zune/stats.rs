//! Plays and hearts on a Zune.
//!
//! The Zune keeps them on each track, over MTP: Use Count (0xDC91), a running
//! total of plays with no dates, and Rating (0xDC8A), 8 for a heart, 3 for a
//! broken heart and 0 for neither (checked on a classic Zune).
//!
//! **Plays.** The catalog's `zune_plays` table remembers each track's count at
//! the last sync. A sync queues the increase as scrobbles in a log kept on this
//! computer ([`log_path`]), which Upload scrobbles sends like any other player's.
//! The Zune has no play dates, so the plays are dated at the sync, back to back
//! before it, one track length apart. The first read only records the counts:
//! plays from before Media Ferry are not sent. Podcast episodes are left out.
//!
//! **Hearts.** A heart is a like in the likes sync (`crate::likes`), where the
//! Zune is the device. Likes from elsewhere become hearts on it; a broken heart
//! is never overwritten.

use std::collections::HashMap;
use std::path::PathBuf;

use super::device::{Session, ZuneError};
use super::library::DeviceTrack;
use super::objects::Link;
use crate::catalog::Catalog;
use crate::likes::ScrobbleEntry;
use crate::sync::SyncResult;

/// Use Count: plays, all told.
pub const USE_COUNT: u16 = 0xDC91;
/// Rating: see [`HEART`] and [`BROKEN_HEART`].
pub const RATING: u16 = 0xDC8A;
/// Set on podcast episodes (it refers to the series).
pub const PODCAST_REF: u16 = 0xDA9E;
pub const HEART: u8 = 8;
pub const BROKEN_HEART: u8 = 3;

/// The header of a Zune's scrobble log.
pub const LOG_HEADER: &str =
    "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/media-ferry (Zune play counts)\n";

/// Where a Zune's plays wait for Upload scrobbles.
pub fn log_path(serial: &str) -> PathBuf {
    let safe: String = serial
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    crate::paths::data_root()
        .join(".sony-sync")
        .join("zune")
        .join(safe)
        .join(".scrobbler.log")
}

/// The plays made since the counts in `seen` were taken, as scrobbles dated
/// back to back before `now` (newest first). None for `seen` (the first read)
/// gives nothing. A track not in `seen` is new on the Zune and counts from 0;
/// a count that went down (the track was reset) gives nothing.
pub fn new_plays(
    tracks: &[DeviceTrack],
    seen: Option<&HashMap<u32, u32>>,
    now: i64,
) -> Vec<ScrobbleEntry> {
    let Some(seen) = seen else {
        return Vec::new();
    };
    let mut at = now;
    let mut out = Vec::new();
    for t in tracks {
        let before = seen.get(&t.handle).copied().unwrap_or(0);
        let artist = if t.artist.is_empty() {
            &t.album_artist
        } else {
            &t.artist
        };
        if t.plays <= before || t.podcast || t.title.is_empty() || artist.is_empty() {
            continue;
        }
        let secs = (t.duration_ms / 1000).max(30);
        for _ in before..t.plays {
            at -= secs as i64;
            out.push(ScrobbleEntry {
                artist: artist.clone(),
                album: t.album.clone(),
                track: t.title.clone(),
                track_number: if t.track_no > 0 {
                    t.track_no.to_string()
                } else {
                    String::new()
                },
                duration_secs: secs,
                timestamp: at,
                source_flag: "L".into(),
                mbid: String::new(),
            });
        }
    }
    out
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Queues the plays since the last sync and records today's counts.
pub fn record_plays(
    session: &mut Session,
    cat: &mut Catalog,
    serial: &str,
    result: &mut SyncResult,
) {
    let tracks = match session.tracks(&mut |_| {}) {
        Ok(t) => t,
        Err(e) => {
            result.log(format!("Zune: plays not read — {e}"));
            return;
        }
    };
    let seen = cat.zune_plays(serial);
    let entries = new_plays(&tracks, seen.as_ref(), now());
    let path = log_path(serial);
    if let Err(e) = crate::ipod::scrobble::append(&path, LOG_HEADER, &entries) {
        // keep the old counts, so these plays are found again next time
        result.log(format!("Zune: {} play(s) not queued — {e}", entries.len()));
        return;
    }
    let counts: HashMap<u32, u32> = tracks.iter().map(|t| (t.handle, t.plays)).collect();
    if let Err(e) = cat.set_zune_plays(serial, &counts) {
        result.log(format!("Zune: play counts not saved — {e}"));
    }
    match (seen.is_some(), entries.len()) {
        (false, _) => {
            result.log("Zune: play counts recorded; plays from now on go to ListenBrainz")
        }
        (true, 0) => {}
        (true, n) => result.log(format!(
            "Zune: {n} play(s) queued for ListenBrainz (Upload scrobbles sends them)"
        )),
    }
}

/// The Zune's music tracks, read without the handshake.
pub fn read_tracks(root: &str) -> Result<Vec<DeviceTrack>, ZuneError> {
    let serial = super::device::serial_of(root).ok_or(ZuneError::NotPlugged)?;
    let mut s = Session::open(serial, None)?;
    s.tracks(&mut |_| {})
}

/// Sets ratings (`(handle, rating)`). Needs the handshake. Returns how many
/// were set; the first error stops it.
pub fn set_ratings(root: &str, key_setting: &str, changes: &[(u32, u8)]) -> Result<usize, String> {
    if changes.is_empty() {
        return Ok(0);
    }
    let serial = super::device::serial_of(root).ok_or("no Zune for this player")?;
    let keys = super::keys::load(key_setting).map_err(|e| e.to_string())?;
    let mut s = Session::open(serial, Some(&keys)).map_err(|e| e.to_string())?;
    if s.asks_for_mtpz() && !s.trusted {
        return Err("the handshake did not run".into());
    }
    set_on(&mut s, changes)
}

fn set_on<L: Link>(link: &mut L, changes: &[(u32, u8)]) -> Result<usize, String> {
    let mut span = crate::trace::span("zune.set_ratings");
    span.rows(changes.len());
    let mut done = 0;
    for &(handle, rating) in changes {
        // the value goes back in the width the Zune gives it (UINT16 on the classic)
        let width = link
            .prop_raw(handle, RATING)
            .map(|r| r.len())
            .unwrap_or(2)
            .clamp(1, 4);
        let bytes = (rating as u32).to_le_bytes()[..width].to_vec();
        link.set_prop(handle, RATING, &bytes)
            .map_err(|e| format!("track {handle:#x}: {e}"))?;
        done += 1;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(handle: u32, title: &str, plays: u32) -> DeviceTrack {
        DeviceTrack {
            handle,
            title: title.into(),
            artist: "Oasis".into(),
            album: "Morning Glory".into(),
            track_no: 3,
            plays,
            duration_ms: 258_000,
            ..DeviceTrack::default()
        }
    }

    #[test]
    fn the_first_read_sends_nothing() {
        assert!(new_plays(&[t(1, "Wonderwall", 5)], None, 1_000_000).is_empty());
    }

    #[test]
    fn new_plays_are_dated_back_to_back_before_the_sync() {
        let seen = HashMap::from([(1, 1), (2, 4)]);
        let mut podcast = t(4, "Episode", 3);
        podcast.podcast = true;
        let tracks = [
            t(1, "Wonderwall", 3),
            t(2, "Hello", 2),
            t(3, "Roll With It", 1),
            podcast,
        ];
        let e = new_plays(&tracks, Some(&seen), 1_000_000);
        let got: Vec<(&str, i64)> = e.iter().map(|e| (e.track.as_str(), e.timestamp)).collect();
        // 2 new plays of Wonderwall, none of Hello (its count went down), 1 of a
        // track new on the Zune, none of the podcast
        assert_eq!(
            got,
            [
                ("Wonderwall", 999_742),
                ("Wonderwall", 999_484),
                ("Roll With It", 999_226)
            ]
        );
        assert_eq!(
            (
                e[0].artist.as_str(),
                e[0].album.as_str(),
                e[0].track_number.as_str(),
                e[0].duration_secs
            ),
            ("Oasis", "Morning Glory", "3", 258)
        );
    }

    #[test]
    fn ratings_go_back_in_the_width_the_zune_uses() {
        use crate::zune::objects::fake::Fake;
        let mut dev = Fake::default();
        let h = 7;
        let mut track = crate::zune::objects::fake::Object::default();
        track.raw.insert(RATING, vec![0, 0]);
        dev.objects.insert(h, track);
        assert_eq!(set_on(&mut dev, &[(h, HEART)]), Ok(1));
        assert_eq!(dev.objects[&h].raw[&RATING], vec![HEART, 0]);
    }

    #[test]
    fn replayed_plays_are_queued_once_and_podcasts_left_out() {
        let tracks = crate::zune::library::classic_tracks();
        assert!(
            new_plays(&tracks, None, 1_000_000).is_empty(),
            "the first read sends nothing"
        );
        let plays = new_plays(&tracks, Some(&HashMap::new()), 1_000_000);
        let titles: Vec<&str> = plays.iter().map(|p| p.track.as_str()).collect();
        assert_eq!(titles, ["Títle 1 — ünïcode", "Title 20", "Title 22"]);
        let first = &plays[0];
        assert_eq!(
            (first.artist.as_str(), first.album.as_str()),
            ("Artist 5", "Album 4")
        );
        assert_eq!(
            (first.track_number.as_str(), first.duration_secs),
            ("9", 146)
        );
        assert_eq!(first.timestamp, 1_000_000 - 146);
        assert_eq!(plays[1].timestamp, first.timestamp - 191, "back to back");
        let counts: HashMap<u32, u32> = tracks.iter().map(|t| (t.handle, t.plays)).collect();
        assert!(
            new_plays(&tracks, Some(&counts), 1_000_000).is_empty(),
            "nothing new"
        );
    }
}
