//! Plays counted in the iPod's `Play Counts` file, queued as scrobbles.
//!
//! `Play Counts` holds a count and the last play time per track, not one row per
//! play. Only tracks ListenBrainz already has plays for are queued. Plays already in
//! a scrobble log (RepriseOS Playback Log, Rockbox, or rows sent since the last
//! iTunesDB write) are subtracted, so each play is sent once.
//! The newest play keeps its exact time. Earlier ones are placed back to back
//! before it, one track length apart, and never at or before the last iTunesDB write.
//! Rows go into `/.scrobbler.log`, which the normal scrobble upload sends.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use super::cache::Row;
use crate::listenbrainz::MIN_LISTENED_AT;
use crate::scrobble_log::{parse_scrobbler_log, scrobble_log_body, ScrobbleEntry};
use crate::song_key::track_key;
use crate::storage::target::Target;

/// The scrobble log at the iPod root, written by RepriseOS and Rockbox.
pub const LOG: &str = ".scrobbler.log";
/// iPod log rows already uploaded since the last iTunesDB write. The upload
/// removes them from `LOG`; this copy lets the next merge see they were logged.
pub const SENT_LOG: &str = ".walkman-sync/scrobbled.log";
/// Header for a `LOG` this module creates.
pub const LOG_HEADER: &str =
    "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/media-ferry (iPod Play Counts)\n";

/// One track's plays since the last iTunesDB write, from `Play Counts`.
pub struct DevicePlay<'a> {
    pub row: &'a Row,
    pub plays: u32,
    /// Unix seconds.
    pub last_played: i64,
}

#[derive(Debug, Default)]
pub struct Queued {
    pub entries: Vec<ScrobbleEntry>,
    /// Plays already in a scrobble log, not queued again.
    pub already_logged: usize,
    /// Queued plays whose time is estimated (all but the newest of a track).
    pub approximate: usize,
    /// Plays left out because their estimated time would fall at or before the
    /// last iTunesDB write, or before 2002.
    pub dropped: usize,
}

/// Listened (`L`) rows per track key, newer than `since`, across the logs.
fn logged_since(logs: &[String], since: i64) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    for text in logs {
        let (_, entries) = parse_scrobbler_log(text);
        for e in entries {
            if e.source_flag.eq_ignore_ascii_case("L") && e.timestamp > since {
                *out.entry(track_key(&e.artist, &e.track)).or_insert(0) += 1;
            }
        }
    }
    out
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ").trim().to_string()
}

/// Scrobble rows for `plays`, minus what `logs` already hold. `since` is the time
/// of the last iTunesDB write (0 when unknown).
pub fn queue(plays: &[DevicePlay], logs: &[String], since: i64) -> Queued {
    let mut logged = logged_since(logs, since);
    let mut q = Queued::default();
    for p in plays {
        let Some(t) = &p.row.tags else { continue };
        let artist = if t.artist.trim().is_empty() {
            &t.album_artist
        } else {
            &t.artist
        };
        if p.plays == 0
            || p.last_played <= 0
            || artist.trim().is_empty()
            || t.title.trim().is_empty()
        {
            continue;
        }
        let left = logged.entry(track_key(artist, &t.title)).or_insert(0);
        let seen = (*left).min(p.plays);
        *left -= seen;
        q.already_logged += seen as usize;
        let secs = t.length_ms / 1000;
        let step = i64::from(secs.max(1));
        for k in 0..i64::from(p.plays - seen) {
            let ts = p.last_played - k * step;
            if (since > 0 && ts <= since) || ts < MIN_LISTENED_AT {
                q.dropped += 1;
                continue;
            }
            if k > 0 {
                q.approximate += 1;
            }
            q.entries.push(ScrobbleEntry {
                artist: clean(artist),
                album: clean(&t.album),
                track: clean(&t.title),
                track_number: if t.track > 0 {
                    t.track.to_string()
                } else {
                    String::new()
                },
                duration_secs: secs,
                timestamp: ts,
                source_flag: "L".into(),
                mbid: String::new(),
            });
        }
    }
    q.entries.sort_by_key(|e| e.timestamp);
    q
}

/// Append rows to a scrobble log, creating it with `header` when missing.
pub fn append(path: &Path, header: &str, entries: &[ScrobbleEntry]) -> std::io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let existing = fs::read(path).ok();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    match existing {
        None => f.write_all(header.as_bytes())?,
        Some(b) if !b.is_empty() && !b.ends_with(b"\n") => f.write_all(b"\n")?,
        _ => {}
    }
    f.write_all(scrobble_log_body(&[], entries).as_bytes())?;
    f.sync_all()
}

/// Records plays that were sent to ListenBrainz, so the merge of the iPod's
/// Play Counts sends none of them again.
pub fn record_sent(on: &Target, sent: &[ScrobbleEntry]) -> std::io::Result<()> {
    let header = "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/media-ferry (sent)\n";
    append(&on.root().join(SENT_LOG), header, sent)
}

/// The text of the iPod's scrobble log and of the sent-rows copy.
pub fn read_logs(root: &Path) -> Vec<String> {
    [LOG, SENT_LOG]
        .iter()
        .filter_map(|name| fs::read(root.join(name)).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::tags::TagInfo;
    use super::*;

    fn row(id: u32, title: &str, secs: u32) -> Row {
        Row {
            id,
            tags: Some(TagInfo {
                artist: "Queen".into(),
                title: title.into(),
                album: "Opera".into(),
                track: 3,
                length_ms: secs * 1000,
                ..TagInfo::default()
            }),
            ..Row::default()
        }
    }

    const T: i64 = 1_700_000_000;

    #[test]
    fn newest_play_is_exact_and_earlier_ones_back_to_back() {
        let r = row(1, "Night", 200);
        let q = queue(
            &[DevicePlay {
                row: &r,
                plays: 3,
                last_played: T,
            }],
            &[],
            T - 10_000,
        );
        let times: Vec<i64> = q.entries.iter().map(|e| e.timestamp).collect();
        assert_eq!(times, vec![T - 400, T - 200, T]);
        assert_eq!(q.approximate, 2);
        assert_eq!(q.entries[2].track, "Night");
        assert_eq!(q.entries[2].track_number, "3");
        assert_eq!(q.entries[2].duration_secs, 200);
    }

    #[test]
    fn logged_plays_are_subtracted_once() {
        let a = row(1, "Night", 200);
        let b = row(2, "Night (Remastered 2011)", 200);
        let log = format!(
            "#AUDIOSCROBBLER/1.1\nQueen\tOpera\tNight\t3\t200\tL\t{}\nQueen\tOpera\tNight\t3\t200\tS\t{}\nQueen\tOpera\tNight\t3\t200\tL\t{}\n",
            T - 50,
            T - 40,
            T - 99_999
        );
        // one L row is newer than the last write; the S row and the old row don't count
        let plays = [
            DevicePlay {
                row: &a,
                plays: 2,
                last_played: T,
            },
            DevicePlay {
                row: &b,
                plays: 1,
                last_played: T - 5,
            },
        ];
        let q = queue(&plays, &[log], T - 1_000);
        assert_eq!(q.already_logged, 1);
        assert_eq!(q.entries.len(), 2, "{:?}", q.entries);
    }

    #[test]
    fn times_never_reach_back_past_the_last_write() {
        let r = row(1, "Night", 300);
        let q = queue(
            &[DevicePlay {
                row: &r,
                plays: 4,
                last_played: T,
            }],
            &[],
            T - 700,
        );
        assert_eq!(q.entries.len(), 3);
        assert_eq!(q.dropped, 1);
        let q = queue(
            &[DevicePlay {
                row: &r,
                plays: 1,
                last_played: 86_400,
            }],
            &[],
            0,
        );
        assert!(q.entries.is_empty(), "before 2002");
    }

    #[test]
    fn append_creates_header_and_keeps_existing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOG);
        let r = row(1, "Night", 200);
        let q = queue(
            &[DevicePlay {
                row: &r,
                plays: 1,
                last_played: T,
            }],
            &[],
            0,
        );
        append(&path, LOG_HEADER, &q.entries).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{LOG_HEADER}Queen\tOpera\tNight\t3\t200\tL\t{T}\n")
        );

        fs::write(
            &path,
            "#AUDIOSCROBBLER/1.1\n#CLIENT/RepriseOS\nA\tB\tC\t1\t10\tS\t5",
        )
        .unwrap();
        append(&path, LOG_HEADER, &q.entries).unwrap();
        let (header, entries) = parse_scrobbler_log(&fs::read_to_string(&path).unwrap());
        assert_eq!(header, vec!["#AUDIOSCROBBLER/1.1", "#CLIENT/RepriseOS"]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].timestamp, T);
    }
}
