//! Microsoft Zune players (Zune HD and the classic 30, 4/8/16, 80/120), over
//! MTP with the MTPZ handshake.
//!
//! What a sync does, in order:
//!
//! - reads each track's plays, queuing the new ones as scrobbles (`stats`);
//! - converts what the Zune doesn't play to AAC 256k, or to WMA Lossless for
//!   a player set to it (`convert`, `wmal`, `asf`);
//! - uploads and deletes tracks, with their album objects and covers
//!   (`upload`, `objects`);
//! - swaps hearts with the likes sync (`crate::likes`, `stats`);
//! - writes the library playlists (`playlists`);
//! - puts podcast episodes on a classic Zune and reads their plays
//!   (`podcasts`, `crate::podcast::sync`);
//! - hands a Zune HD the artist pictures it asks for (`artists`).
//!
//! Listing what is on it (`library`, kept between reads by `listing`) makes Preview work as for any player.
//! The iPod database, AudioMuse mixes, Navidrome playlists and eject are
//! greyed out for a Zune.

pub mod artist_find;
mod artist_net;
pub mod artists;
pub mod asf;
pub mod convert;
pub mod device;
pub mod keys;
pub mod library;
mod listing;
pub mod objects;
pub mod playlists;
pub mod podcasts;
pub mod stats;
pub mod track;
pub mod upload;
pub mod wmal;

/// Why an item is greyed out on a Zune.
pub const NOT_YET: &str = "not on a Zune — it has no files for mixes or an iPod database";
