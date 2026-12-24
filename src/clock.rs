//! The time, for what the screens show. A test can stop it, so that what it
//! draws is the same at any moment.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970.
pub fn ms() -> u64 {
    #[cfg(test)]
    if let Some((ms, _)) = STOPPED.get() {
        return ms;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long ago `at` was.
pub fn since(at: Instant) -> Duration {
    #[cfg(test)]
    if let Some((_, now)) = STOPPED.get() {
        return now.saturating_duration_since(at);
    }
    at.elapsed()
}

#[cfg(test)]
thread_local! {
    static STOPPED: std::cell::Cell<Option<(u64, Instant)>> = const { std::cell::Cell::new(None) };
}

/// Stops this thread's clock until it is dropped.
#[cfg(test)]
pub struct Stopped {
    pub now: Instant,
}

/// Noon (UTC) on 18 December 2026.
#[cfg(test)]
pub fn stop() -> Stopped {
    let now = Instant::now();
    STOPPED.set(Some((1_797_595_200_000, now)));
    Stopped { now }
}

#[cfg(test)]
impl Drop for Stopped {
    fn drop(&mut self) {
        STOPPED.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_can_stop_it() {
        {
            let clock = stop();
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(ms(), 1_797_595_200_000);
            assert_eq!(since(clock.now), Duration::ZERO);
            assert_eq!(
                since(clock.now - Duration::from_secs(2)),
                Duration::from_secs(2)
            );
        }
        assert_ne!(ms(), 1_797_595_200_000);
    }
}
