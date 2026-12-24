//! What every screen is made of. It knows nothing about players or music.

pub mod text;

#[cfg(all(test, target_os = "macos"))]
pub mod snapshot;
