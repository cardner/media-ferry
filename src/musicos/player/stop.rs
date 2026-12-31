//! Ending a running sync because the user quits: no more files are changed, and
//! the app's record is still saved and the session ended, so that the player
//! does not wait for the rest.

use super::known;
use crate::musicos::client::{Kind, Result, Trouble};

/// While this is there, a sync with the player runs that [`stop`] can end.
pub struct Syncing(String);

impl Syncing {
    pub fn with(serial: &str) -> Self {
        known().syncing.insert(serial.to_string(), Stop::default());
        Self(serial.to_string())
    }
}

impl Drop for Syncing {
    fn drop(&mut self) {
        known().syncing.remove(&self.0);
    }
}

#[derive(Default)]
pub(super) struct Stop {
    wanted: bool,
    /// Something was left out because of it.
    felt: bool,
}

/// Asks the sync with this player to end. `false` when there is none, so that
/// nothing has to be waited for.
pub fn stop(serial: &str) -> bool {
    let mut known = known();
    let stop = known.syncing.get_mut(serial);
    stop.map(|s| s.wanted = true).is_some()
}

/// Whether a sync may make its next change. Ask only before something that is
/// left out if not.
pub fn goes_on(serial: &str) -> bool {
    let mut known = known();
    let stop = known.syncing.get_mut(serial).filter(|s| s.wanted);
    stop.map(|s| s.felt = true).is_none()
}

/// Whether the sync left something out because it was to end.
pub fn was_stopped(serial: &str) -> bool {
    known().syncing.get(serial).is_some_and(|s| s.felt)
}

/// Whether the user waits for the end: then nothing is waited for any more.
pub(super) fn is_wanted(serial: &str) -> bool {
    known().syncing.get(serial).is_some_and(|s| s.wanted)
}

pub(super) fn check(serial: &str) -> Result<()> {
    match goes_on(serial) {
        true => Ok(()),
        false => Err(Trouble::new(Kind::Stopped, "you stopped it")),
    }
}
