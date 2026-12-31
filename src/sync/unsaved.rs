//! What a sync over Wi-Fi changed since it last saved the record on the player.
//!
//! A player that goes away in the middle of a sync does not get the last lines
//! of its record. They are kept on this computer until a later sync has added
//! them: else the record would tell of files as they were before.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::manifest::{Manifest, Record};
use crate::musicos::client::Storage;
use crate::musicos::{listing::Listed, player};
use crate::{paths, storage};

/// A Walkman that is forgotten takes its kept lines with it.
pub fn forget_unsaved(serial: &str) {
    for storage in [Storage::Sd, Storage::Internal] {
        Unsaved::of(&player::address(serial, storage)).saved();
    }
    player::forget_left(serial);
}

/// The kept lines of one storage; of none for a player that is a drive.
pub(super) struct Unsaved(Option<PathBuf>);

impl Unsaved {
    pub(super) fn of(dest: &str) -> Self {
        Self(player::is_address(dest).then(|| {
            let name = dest.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            let folder = paths::data_root().join(".sony-sync").join("unsaved");
            folder.join(format!("{name}.tsv"))
        }))
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.0.as_deref().is_some_and(Path::exists)
    }

    /// Adds the kept lines that are true of the files on the player now. It may
    /// have been synced by cable or from another computer since.
    pub(super) fn complete(&self, record: &mut Manifest, dest: &str) {
        let kept = self.0.as_ref().and_then(|p| fs::read_to_string(p).ok());
        let Some(kept) = kept else {
            return;
        };
        add(record, &kept, &player::walked(dest));
    }

    /// A file was sent, and the record in memory has it.
    pub(super) fn sent(&self, record: &Manifest, rel: &str) {
        if let Some(r) = record.lookup(rel) {
            let (size, mtime, copy) = (r.source_size, r.source_mtime, r.copy_size);
            self.keep(&format!(
                "{rel}\t{size}\t{mtime:.6}\t{copy}\t{}",
                r.content_key
            ));
        }
    }

    pub(super) fn removed(&self, rel: &str) {
        self.keep(rel);
    }

    /// Without the line the record is only less complete, as it was before
    /// lines were kept: no reason to stop a sync.
    fn keep(&self, line: &str) {
        let Some(path) = &self.0 else {
            return;
        };
        let _ = path.parent().map(fs::create_dir_all);
        let file = OpenOptions::new().create(true).append(true).open(path);
        let _ = file.and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
    }

    /// The record on the player has it all.
    pub(super) fn saved(&self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn add(record: &mut Manifest, kept: &str, there: &[Listed]) {
    let sizes: std::collections::HashMap<String, u64> = there
        .iter()
        .map(|f| (storage::fold_rel(&f.rel), f.size))
        .collect();
    for line in kept.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let size = sizes.get(&storage::fold_rel(parts[0])).copied();
        match parts[..] {
            [rel] if size.is_none() => record.forget(rel),
            [rel, source, mtime, copy, key] => {
                let (Ok(source_size), Ok(source_mtime), Ok(copy_size)) =
                    (source.parse(), mtime.parse(), copy.parse())
                else {
                    continue;
                };
                let new = Record {
                    source_size,
                    source_mtime,
                    copy_size,
                    content_key: key.to_string(),
                };
                if size == Some(new.copy_size) {
                    record.remember(
                        rel,
                        new.source_size,
                        new.source_mtime,
                        new.copy_size,
                        &new.content_key,
                    );
                }
            }
            // removed and there again, or a line that was not written whole
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_true_of_the_player_is_added() {
        let mut record = Manifest::default();
        for rel in ["Old/1.flac", "Gone/1.flac", "Back/1.flac"] {
            record.remember(rel, 5, 1.0, 5, "");
        }
        let there = [("Old/1.flac", 7), ("Back/1.flac", 5), ("Other/1.flac", 9)];
        let there = there.map(|(rel, size)| Listed {
            rel: rel.into(),
            size,
            mtime: 0,
        });
        let kept = "Old/1.flac\t7\t2.0\t7\tkey\nGone/1.flac\nBack/1.flac\n\
                    Other/1.flac\t8\t2.0\t8\t\nNever/1.flac\t8\t2.0\t8\t\nOld/1.flac\t9\t2";
        add(&mut record, kept, &there);
        assert_eq!(record.lookup("Old/1.flac").unwrap().copy_size, 7);
        assert_eq!(record.lookup("Old/1.flac").unwrap().content_key, "key");
        assert!(record.lookup("Gone/1.flac").is_none());
        assert!(record.lookup("Back/1.flac").is_some());
        assert!(record.lookup("Other/1.flac").is_none());
        assert!(record.lookup("Never/1.flac").is_none());
    }

    #[test]
    fn a_forgotten_walkman_leaves_no_kept_lines() {
        let [sd, internal, other] = [
            ("0f0f0f", Storage::Sd),
            ("0f0f0f", Storage::Internal),
            ("0e0e0e", Storage::Sd),
        ]
        .map(|(serial, storage)| Unsaved::of(&player::address(serial, storage)));
        for kept in [&sd, &internal, &other] {
            kept.removed("A/1.flac");
        }
        forget_unsaved("0f0f0f");
        assert!(sd.is_empty() && internal.is_empty() && !other.is_empty());
    }
}
