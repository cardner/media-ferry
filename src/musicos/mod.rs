//! Walkmans that run [musicOS](https://musicos.ntzyz.io/musicos/connectivity)
//! instead of Sony's software (NW-ZX300A, NW-WM1A), reached over Wi-Fi.
//!
//! The app finds and pairs with one (`tui::wifi`), and makes a Preview for it.
//! **Sync over Wi-Fi is not there yet**: `upload` waits for it. In here:
//!
//! - looks for players on the network, by serial too (`find`);
//! - finds out what answers at an address, and holds the token (`client`);
//! - asks to be let in, which the user approves on the Walkman (`pair`);
//! - remembers which saved player it is, and its token (`saved`);
//! - lists every file on a storage (`listing`);
//! - makes it a player the app can read, with addresses for `storage` (`player`);
//! - sends a file (`upload`).
//!
//! The service on the player is `musicos-webd`, HTTP on port 8080. The
//! connection is not encrypted, so:
//!
//! - it goes to addresses of a home network only, and follows no redirect;
//! - a token is sent only to a player that gave the serial it belongs to
//!   ([`client::Found::sign_in`]). A device that lies about its serial still
//!   gets it; plain HTTP cannot tell.
//!
//! Tests talk to a stand-in on this computer (`stand_in`), and cannot reach
//! anything else.

pub mod client;
pub mod find;
pub mod listing;
pub mod pair;
pub mod player;
pub mod saved;
#[cfg(test)]
pub(crate) mod stand_in;
pub mod upload;

pub use client::{Client, Found, Storage, Token, Trouble};
