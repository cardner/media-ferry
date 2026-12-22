//! Microsoft Zune players (Zune HD and the classic 30, 4/8/16, 80/120), over
//! MTP with the MTPZ handshake. See docs/zune-plan.md.
//!
//! What a sync does, in order:
//!
//! - reads each track's plays, queuing the new ones as scrobbles (`stats`);
//! - converts what the Zune doesn't play to AAC 256k (`convert`);
//! - uploads and deletes tracks, with their album objects and covers
//!   (`upload`, `objects`);
//! - swaps hearts with the likes sync (`crate::likes`, `stats`);
//! - writes the library playlists (`playlists`).
//!
//! Listing what is on it (`library`, kept between reads by `listing`) makes Preview work as for any player.
//! The iPod database, AudioMuse mixes, Navidrome playlists and eject are
//! greyed out for a Zune.

pub mod convert;
pub mod device;
pub mod keys;
pub mod library;
mod listing;
pub mod objects;
pub mod playlists;
pub mod stats;
pub mod upload;

/// Why an item is greyed out on a Zune.
pub const NOT_YET: &str = "not on a Zune — it has no files for mixes or an iPod database";
