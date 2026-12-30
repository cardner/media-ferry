//! Every file on a storage of the player, in one request.
//!
//! The service compares a list of files with the player's (`sync/plan`).
//! Compared with none at all, everything there is extra. On a real NW-ZX300A
//! this gave 24,946 files in 20 to 28 seconds.
//!
//! What the list lacks, by the service's source:
//!
//! - names that begin with a dot, and what is in such folders;
//! - a file it cannot read, **without saying so**. So a file that is not listed
//!   may still be there: sending it again must not count on its absence;
//! - one of two names that differ only in capitals.
//!
//! A folder it cannot read makes the whole request fail.

use std::collections::HashSet;

use serde_json::json;

use super::client::{self, answer, text, Client, Kind, Result, Storage, Trouble};
use super::names;

/// A file in the player's music folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its path in there, spelled as on the player, but for the characters a card
    /// cannot hold (`names`).
    pub rel: String,
    pub size: u64,
    /// When it was changed, in seconds since 1970.
    pub mtime: u64,
}

/// Lists a storage, whole or not at all.
pub fn everything(player: &Client, storage: Storage) -> Result<Vec<Listed>> {
    let path = "/api/v1/sync/plan";
    let send = json!({ "root": storage.name(), "files": [], "include_extra": true });
    let said = client::json(answer(
        path,
        player.slow_request("POST", path).send_json(send),
    )?)?;
    let extra = said["extra"]
        .as_array()
        .ok_or_else(|| Trouble::changed("\"extra\""))?;
    let start = format!("/{}/", storage.name());
    let mut seen = HashSet::with_capacity(extra.len());
    let mut files = Vec::with_capacity(extra.len());
    for item in extra {
        let path = text(item, "path")?;
        let wrong = |why: &str| Trouble::new(Kind::Other, format!("{path} {why}"));
        let rel = path
            .strip_prefix(&start)
            .ok_or_else(|| wrong("is not on the storage that was asked for"))?;
        if !seen.insert(rel.to_string()) {
            return Err(wrong("is listed twice"));
        }
        files.push(Listed {
            rel: names::in_library(rel),
            size: item["size"]
                .as_u64()
                .ok_or_else(|| Trouble::changed("\"size\""))?,
            mtime: item["mtime"]
                .as_u64()
                .ok_or_else(|| Trouble::changed("\"mtime\""))?,
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::super::stand_in::{Fault, StandIn};
    use super::*;

    #[test]
    fn everything_on_one_storage_is_listed() {
        let player = StandIn::new(Fault::None);
        player.put("/sd/A/Cafe\u{301}/2 & 3%.FLAC", b"song");
        player.put("/sd/cover.jpg", b"picture");
        player.put("/internal/other.mp3", b"x");
        let files = everything(&player.client(), Storage::Sd).unwrap();
        let seen: Vec<_> = files.iter().map(|f| (&*f.rel, f.size, f.mtime)).collect();
        // spelled as on the player, not made the same as the library's
        assert_eq!(
            seen,
            [
                ("A/Cafe\u{301}/2 & 3%.FLAC", 4, StandIn::MTIME),
                ("cover.jpg", 7, StandIn::MTIME)
            ]
        );
        assert!(player.changed_nothing());
    }

    #[test]
    fn an_empty_storage_is_an_empty_list() {
        let player = StandIn::new(Fault::None);
        assert_eq!(everything(&player.client(), Storage::Sd), Ok(vec![]));
    }

    #[test]
    fn a_list_that_is_not_whole_is_an_error() {
        for fault in [
            Fault::ListCut,
            Fault::ListTwice,
            Fault::ListElsewhere,
            Fault::ListNoSize,
            Fault::ListGone,
            Fault::ListRefused,
        ] {
            let player = StandIn::new(fault);
            player.put("/sd/A/1.flac", b"song");
            let said = everything(&player.client(), Storage::Sd);
            assert!(said.is_err(), "{fault:?}: {said:?}");
        }
    }

    #[test]
    fn a_large_card_is_listed() {
        let player = StandIn::new(Fault::None);
        for n in 0..25_000 {
            player.put(&format!("/sd/Artist {}/Album/{n}.flac", n % 900), b"x");
        }
        let files = everything(&player.client(), Storage::Sd).unwrap();
        assert_eq!(files.len(), 25_000);
    }
}
