//! The free space the progress screen shows while a task runs.
//!
//! A drive that is being written to can take long to say how full it is, so a
//! thread asks. Neither the screen nor the copy waits for the answer.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::task::Progress;
use crate::storage;

/// How often the thread looks whether it is time to ask again.
const LOOK: Duration = Duration::from_millis(200);
/// How old an answer gets: at least this, when a lot was copied since,
const SOONEST: Duration = Duration::from_millis(800);
const A_LOT: u64 = 8 * 1024 * 1024;
/// and at most this.
const LATEST: Duration = Duration::from_secs(2);

/// Keeps the numbers of the drive `dest` is on up to date, until the task drops
/// what this returns. `None` for a player that is not a drive: it answers one
/// question at a time, and those are the task's.
pub(super) fn watch(progress: &Arc<Mutex<Progress>>, dest: String) -> Option<Sender<()>> {
    if dest.is_empty() || storage::is_remote(&dest) {
        return None;
    }
    let (task, ended) = mpsc::channel();
    let progress = Arc::clone(progress);
    thread::spawn(move || {
        while ended.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
            renew(&progress, &ended, || storage::disk_usage(&dest));
        }
    });
    Some(task)
}

/// Asks for total and free bytes when it is time to, without the lock: the copy
/// needs it to say how far it is.
fn renew(
    progress: &Mutex<Progress>,
    ended: &Receiver<()>,
    ask: impl FnOnce() -> Option<(u64, u64)>,
) {
    let done = {
        let p = progress.lock().unwrap();
        if !due(&p) {
            return;
        }
        p.done
    };
    let Some((total, free)) = ask() else {
        return;
    };
    let mut p = progress.lock().unwrap();
    // these may be the next task's numbers by now. It starts after this one has
    // ended, so with the lock held the answer to that stays true
    if ended.try_recv() == Err(TryRecvError::Disconnected) {
        return;
    }
    p.dest_total = total.max(1);
    p.probe_used = total.saturating_sub(free);
    p.probe_done = done;
    p.probe_at = Some(Instant::now());
}

fn due(p: &Progress) -> bool {
    let age = p.probe_at.map_or(Duration::MAX, |at| at.elapsed());
    let copied = p.done.abs_diff(p.probe_done);
    p.dest_total > 0 && (age >= LATEST || (age >= SOONEST && copied >= A_LOT))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers of a task that is `done` bytes in, read `age` ago.
    fn progress(done: u64, age: Duration) -> Progress {
        Progress {
            dest_total: 100,
            probe_used: 10,
            done,
            probe_at: Instant::now().checked_sub(age),
            ..Progress::default()
        }
    }

    #[test]
    fn asks_when_the_answer_is_old_or_much_was_copied() {
        let (little, second) = (A_LOT - 1, Duration::from_secs(1));
        assert!(!due(&progress(A_LOT, Duration::ZERO)));
        assert!(!due(&progress(little, second)));
        assert!(due(&progress(A_LOT, second)));
        assert!(due(&progress(0, LATEST)));
        // a task that shows no drive
        let none = Progress::default();
        assert!(!due(&none));
    }

    #[test]
    fn a_slow_drive_keeps_no_one_waiting() {
        let shared = Mutex::new(progress(5, LATEST));
        let (_task, ended) = mpsc::channel();
        renew(&shared, &ended, || {
            // the copy goes on meanwhile
            shared.try_lock().expect("the lock is free").done = 30;
            Some((200, 120))
        });
        let p = shared.lock().unwrap();
        assert_eq!((p.dest_total, p.probe_used), (200, 80));
        assert_eq!(p.probe_done, 5, "what was copied since counts on top");
        assert!(p.probe_at.unwrap().elapsed() < SOONEST);
    }

    #[test]
    fn an_answer_after_the_task_changes_nothing() {
        let shared = Mutex::new(progress(5, LATEST));
        let (task, ended) = mpsc::channel();
        renew(&shared, &ended, || {
            drop(task);
            Some((200, 120))
        });
        assert_eq!(shared.lock().unwrap().dest_total, 100);
    }

    #[test]
    fn only_a_drive_is_watched_and_only_during_the_task() {
        let shared = Arc::new(Mutex::new(progress(0, LATEST)));
        for dest in ["", "adb://serial/sdcard/Music", "mtp://WALKMAN/SD/Music"] {
            assert!(watch(&shared, dest.into()).is_none(), "{dest}");
        }
        let dir = tempfile::tempdir().unwrap();
        let task = watch(&shared, dir.path().to_string_lossy().into_owned());
        let began = Instant::now();
        while shared.lock().unwrap().dest_total == 100 {
            assert!(began.elapsed() < Duration::from_secs(20), "no answer");
            thread::sleep(Duration::from_millis(5));
        }
        // the thread lets go of the numbers once the task has ended
        drop(task);
        while Arc::strong_count(&shared) > 1 {
            assert!(began.elapsed() < Duration::from_secs(20), "still there");
            thread::sleep(Duration::from_millis(5));
        }
    }
}
