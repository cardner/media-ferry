//! What a step did, as lines for its log and counts.

use std::collections::HashSet;

/// Lines about files that a log keeps: the latest ones.
const LOG_CAP: usize = 400;

#[derive(Clone, Debug, Default)]
pub struct SyncResult {
    pub logs: Vec<String>,
    pub copied: u32,
    pub skipped: u32,
    pub failed: u32,
    pub artists_internal: u32,
    pub artists_sd: u32,
    pub artists_skipped: u32,
    /// Refused or cut off: the log says why.
    pub stopped: bool,
    /// Files on the player that stand in for songs which were not copied, so
    /// they stay. As `storage::same_on_card` has them.
    pub(super) needed: HashSet<String>,
    /// Lines about files that gave way to later ones.
    pub(super) omitted: u32,
}

/// A line about one file ("+ a.flac", "- b.mp3", "~ c", "! d: why"). Only the
/// last [`LOG_CAP`] of these are kept, and the others are counted; any other
/// line (a summary, a step's result) is always kept.
pub fn is_file_line(m: &str) -> bool {
    ["+ ", "- ", "~ ", "! "].iter().any(|p| m.starts_with(p))
}

impl SyncResult {
    pub fn log(&mut self, m: impl Into<String>) {
        let m = m.into();
        let of_file = is_file_line(&m);
        self.logs.push(m);
        if of_file && self.logs.iter().filter(|l| is_file_line(l)).count() > LOG_CAP {
            self.omit_oldest();
        }
    }

    /// The log of a later step, after this one.
    pub(super) fn append_log(&mut self, later: SyncResult) {
        let left_out = later.omitted_line();
        for line in later.logs {
            if left_out.as_ref() != Some(&line) {
                self.log(line);
            }
        }
        if later.omitted > 0 {
            // it kept LOG_CAP files of its own, so its first one is the oldest
            let at = self.take_omitted_line();
            self.omitted = self.omitted.saturating_add(later.omitted);
            let at = at.or_else(|| self.logs.iter().position(|l| is_file_line(l)));
            self.put_omitted_line(at.unwrap_or(self.logs.len()));
        }
    }

    /// Counts the oldest file instead of listing it: one that failed only when
    /// all have, as why it did is said nowhere else.
    fn omit_oldest(&mut self) {
        self.take_omitted_line();
        let done = |l: &String| is_file_line(l) && !l.starts_with("! ");
        let oldest = self.logs.iter().position(done);
        if let Some(at) = oldest.or_else(|| self.logs.iter().position(|l| is_file_line(l))) {
            self.logs.remove(at);
            self.omitted = self.omitted.saturating_add(1);
            self.put_omitted_line(at);
        }
    }

    /// "… and N more", which stands where the files left out were.
    fn omitted_line(&self) -> Option<String> {
        (self.omitted > 0).then(|| format!("… and {} more", self.omitted))
    }

    /// Takes that line out, and gives where it was.
    fn take_omitted_line(&mut self) -> Option<usize> {
        let line = self.omitted_line()?;
        let at = self.logs.iter().position(|l| *l == line)?;
        self.logs.remove(at);
        Some(at)
    }

    fn put_omitted_line(&mut self, at: usize) {
        if let Some(line) = self.omitted_line() {
            self.logs.insert(at, line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log of `files` removals, numbered from 0.
    fn long_log(files: usize) -> SyncResult {
        let mut result = SyncResult::default();
        for i in 0..files {
            result.log(format!("- line {i}"));
        }
        result
    }

    #[test]
    fn a_long_log_keeps_the_latest_files() {
        let logs = long_log(450).logs;
        assert_eq!(logs.len(), LOG_CAP + 1);
        assert_eq!(logs[..2], ["… and 50 more", "- line 50"]);
        assert_eq!(logs[LOG_CAP], "- line 449");
        assert_eq!(long_log(LOG_CAP).logs[0], "- line 0", "all of them fit");
    }

    #[test]
    fn summary_and_failed_lines_survive_a_long_log() {
        let mut result = SyncResult::default();
        result.log("Zune: 89 file(s) converted");
        result.log("- first");
        result.log("! bad.flac: could not read");
        for i in 0..450 {
            result.log(format!("+ {i}"));
        }
        result.log("Likes: 67 hearts set");
        assert_eq!(
            result.logs[..4],
            [
                "Zune: 89 file(s) converted",
                "! bad.flac: could not read",
                "… and 52 more",
                "+ 51"
            ]
        );
        assert_eq!(result.logs.last().unwrap(), "Likes: 67 hearts set");
    }

    #[test]
    fn long_logs_of_two_steps_count_what_is_left_out_once() {
        let more = |r: &SyncResult| -> Vec<String> {
            let more = r.logs.iter().filter(|l| l.starts_with('…'));
            more.cloned().collect()
        };
        for (first, then) in [(10, 450), (450, 10), (450, 450), (300, 300)] {
            let mut result = long_log(first);
            result.log("a step's result");
            result.append_log(long_log(then));
            let left_out = first + then - LOG_CAP;
            assert_eq!(more(&result), [format!("… and {left_out} more")]);
            let files = result.logs.iter().filter(|l| is_file_line(l)).count();
            assert_eq!(files, LOG_CAP, "{first} then {then}");
            assert_eq!(result.logs.last(), Some(&format!("- line {}", then - 1)));
            // where the files left out were: before all that are listed
            let at = |what: fn(&str) -> bool| result.logs.iter().position(|l| what(l));
            assert!(at(|l| l.starts_with('…')) < at(is_file_line));
        }
    }
}
