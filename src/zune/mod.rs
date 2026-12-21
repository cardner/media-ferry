//! Microsoft Zune players (Zune HD and the classic 30, 4/8/16, 80/120), over
//! MTP with the MTPZ handshake. See docs/zune-plan.md.
//!
//! So far: find the player, read its space, check the key file and the
//! handshake (phase 1), and list its tracks as library files for Preview
//! (phase 2), and sync: upload MP3, WMA and AAC with their artist and album
//! objects and covers, and delete (phase 3). Converting other formats comes in
//! phase 4; menu items for later phases are greyed out for a Zune.

pub mod device;
pub mod keys;
pub mod library;
pub mod convert;
pub mod objects;
pub mod upload;

/// Why an item is greyed out on a Zune for now.
pub const NOT_YET: &str = "not on a Zune yet — this build syncs MP3, WMA and AAC to a Zune";
