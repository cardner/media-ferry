//! Microsoft Zune players (Zune HD and the classic 30, 4/8/16, 80/120), over
//! MTP with the MTPZ handshake. See docs/zune-plan.md.
//!
//! Phase 1: find the player, read its space, check the key file and the
//! handshake. Syncing music comes in later phases; until then the menu items
//! that read or write the player are greyed out for a Zune.

pub mod device;
pub mod keys;

/// Why an item is greyed out on a Zune for now.
pub const NOT_YET: &str = "not on a Zune yet — this build can find a Zune and check its key file";
