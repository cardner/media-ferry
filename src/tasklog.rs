//! Logs of finished tasks (Sync, Cleanup, …), kept as text files in
//! `<data>/.sony-sync/logs/`, so what a sync did can be read after its screen
//! is closed. The newest [`KEEP`] are kept.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const KEEP: usize = 30;

pub fn dir() -> PathBuf {
    crate::paths::data_root().join(".sony-sync").join("logs")
}

/// `YYYY-MM-DD HHMMSS` (UTC) for a Unix time.
pub fn stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // days since 1970-01-01 to a civil date (H. Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// A task title as part of a file name: "Sync complete" → "sync-complete".
fn slug(title: &str) -> String {
    let s: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() {
        "task".into()
    } else {
        s
    }
}

/// Saves `lines` under `dir` and keeps the newest [`KEEP`] logs there.
pub fn save_in(dir: &Path, title: &str, lines: &[String], now: u64) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let at = stamp(now);
    let mut path = dir.join(format!("{at} {}.log", slug(title)));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{at} {}-{n}.log", slug(title)));
        n += 1;
    }
    let mut text = format!("{title} — {at} UTC\n\n");
    for l in lines {
        text.push_str(l);
        text.push('\n');
    }
    fs::write(&path, text)?;
    let mut logs: Vec<PathBuf> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    logs.sort();
    let extra = logs.len().saturating_sub(KEEP);
    for old in &logs[..extra] {
        let _ = fs::remove_file(old);
    }
    Ok(path)
}

/// Saves a finished task's log in [`dir`].
pub fn save(title: &str, lines: &[String]) -> io::Result<PathBuf> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    save_in(&dir(), title, lines, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(stamp(0), "1970-01-01 000000");
        assert_eq!(stamp(951_782_400), "2000-02-29 000000");
        assert_eq!(stamp(1_797_801_045), "2026-12-20 211045");
    }

    #[test]
    fn logs_are_saved_and_only_the_newest_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let lines = vec![
            "+ A/B/1.mp3".to_string(),
            "! A/B/2.mp3: response 0x2002".to_string(),
        ];
        let p = save_in(tmp.path(), "Sync complete", &lines, 100).unwrap();
        assert_eq!(
            p.file_name().unwrap(),
            "1970-01-01 000140 sync-complete.log"
        );
        let text = fs::read_to_string(&p).unwrap();
        assert!(
            text.starts_with("Sync complete — 1970-01-01 000140 UTC\n\n+ A/B/1.mp3\n! A/B/2.mp3")
        );
        let again = save_in(tmp.path(), "Sync complete", &lines, 100).unwrap();
        assert_ne!(p, again, "two in one second both kept");
        for i in 0..KEEP as u64 + 5 {
            save_in(tmp.path(), "Cleanup", &lines, 1_000 + i).unwrap();
        }
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), KEEP);
        assert!(!p.exists(), "the oldest went");
    }
}
