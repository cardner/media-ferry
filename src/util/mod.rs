//! Small pieces any part of the app may use. They know nothing about players
//! or music.

pub mod atomic;
pub mod clock;
pub mod format;
pub mod http;

/// Hears how far a task is: what it is doing, how much is done, and of how
/// much (0 when that is not known).
pub type ProgressFn<'a> = &'a mut dyn FnMut(&str, u64, u64);
