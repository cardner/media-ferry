//! The music library: one folder, or several read as one.
//!
//! A song is named by its path inside its folder (`Artist/Album/song`), as in
//! rules and on players, so an artist with music in two folders is one artist.
//! Where two folders have the same path, the first folder's file is the one
//! used. Each folder has its own rows in the catalog.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::catalog::{
    Catalog, FileRow, ProgressFn, RefreshOpts, RefreshStats, VolumeInfo, KIND_SOURCE,
};
use crate::storage;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Library {
    folders: Vec<String>,
}

impl Library {
    /// Of these folders, in the order they count. Empty ones are left out.
    pub fn new(folders: impl IntoIterator<Item = String>) -> Self {
        Self {
            folders: folders.into_iter().filter(|f| !f.is_empty()).collect(),
        }
    }

    pub fn one(folder: &str) -> Self {
        Self::new([folder.to_string()])
    }

    pub fn folders(&self) -> &[String] {
        &self.folders
    }

    /// The first folder, or nothing when none is set. What is kept for a
    /// library, such as pulled playlists, is kept under this name.
    pub fn main(&self) -> &str {
        self.folders.first().map_or("", String::as_str)
    }

    /// The song `rel` of folder number `folder`.
    pub fn path(&self, folder: usize, rel: &str) -> String {
        let root = self.folders.get(folder).map_or("", String::as_str);
        storage::join(root, &[rel])
    }

    /// Where `rel`, a file or folder, is on the disk: in the first folder that
    /// has it. With one folder, or when none has it, that is not checked.
    pub fn locate(&self, rel: &str) -> PathBuf {
        let at = |root: &String| storage::on_disk(Path::new(&storage::join(root, &[rel])));
        let found = match self.folders.len() {
            0 | 1 => None,
            _ => self.folders.iter().map(at).find(|p| p.exists()),
        };
        found.unwrap_or_else(|| PathBuf::from(self.path(0, rel)))
    }

    /// The library's songs in the catalog, each path once.
    pub fn rows(&self, cat: &Catalog) -> Vec<FileRow> {
        self.rows_and_doubles(cat).0
    }

    /// The paths that a folder before theirs has too: those files are not used.
    pub fn doubles(&self, cat: &Catalog) -> Vec<String> {
        match self.folders.len() {
            0 | 1 => Vec::new(),
            _ => self.rows_and_doubles(cat).1,
        }
    }

    fn rows_and_doubles(&self, cat: &Catalog) -> (Vec<FileRow>, Vec<String>) {
        if let [only] = self.folders.as_slice() {
            return (cat.files_for(KIND_SOURCE, Some(only)), Vec::new());
        }
        let mut seen = HashSet::new();
        let (mut rows, mut doubles) = (Vec::new(), Vec::new());
        for (i, folder) in self.folders.iter().enumerate() {
            for mut row in cat.files_for(KIND_SOURCE, Some(folder)) {
                if seen.insert(storage::fold_rel(&row.rel)) {
                    row.folder = i;
                    rows.push(row);
                } else {
                    doubles.push(row.rel);
                }
            }
        }
        doubles.sort();
        (rows, doubles)
    }

    /// When the library's rows last changed, and how many there are.
    pub fn version(&self, cat: &Catalog) -> (f64, i64) {
        self.folders.iter().fold((0.0, 0), |(at, n), folder| {
            let (changed, count) = cat.library_version(folder);
            (f64::max(at, changed), n + count)
        })
    }

    /// The index of all folders as one: as old as its oldest part. None until
    /// every folder is indexed.
    pub fn volume(&self, cat: &Catalog) -> Option<VolumeInfo> {
        let mut parts = self
            .folders
            .iter()
            .map(|f| cat.volume_for_root(KIND_SOURCE, f));
        let mut all = parts.next()??;
        for part in parts {
            let part = part?;
            all.scanned_at = all.scanned_at.min(part.scanned_at);
            all.file_count += part.file_count;
            all.key_count += part.key_count;
        }
        Some(all)
    }

    /// Whether every folder has songs in the catalog.
    pub fn is_indexed(&self, cat: &Catalog) -> bool {
        !self.folders.is_empty()
            && self.folders.iter().all(|f| {
                cat.volume_for_root(KIND_SOURCE, f)
                    .is_some_and(|v| v.file_count > 0)
            })
    }

    /// The folders that cannot be told apart, in any of the library's.
    pub fn case_twins(&self, cat: &Catalog) -> Vec<storage::CaseTwins> {
        let folders = self.folders.iter();
        folders.flat_map(|f| cat.case_twins(f)).collect()
    }

    /// Brings the catalog up to date with every folder. `nothing_found` is set
    /// when any of them had no music.
    pub fn refresh(
        &self,
        cat: &mut Catalog,
        opts: RefreshOpts,
        progress: ProgressFn<'_>,
    ) -> RefreshStats {
        let mut all = RefreshStats::default();
        for folder in &self.folders {
            let stats = cat.refresh_source(folder, opts, Some(&mut *progress));
            all.added += stats.added;
            all.updated += stats.updated;
            all.removed += stats.removed;
            all.unchanged += stats.unchanged;
            all.keyed += stats.keyed;
            all.renamed += stats.renamed;
            all.nothing_found |= stats.nothing_found;
        }
        all
    }

    /// `path` inside the library, if it is in one of its folders. Goes by the
    /// words of it only: asking a network share takes long.
    pub fn strip(&self, path: &Path) -> Option<String> {
        self.folders.iter().find_map(|f| strip_folder(path, f))
    }

    /// Two folders where one is the other, or is in it: their songs would be
    /// in the library twice.
    pub fn overlap(&self) -> Option<(&str, &str)> {
        for (i, a) in self.folders.iter().enumerate() {
            for b in &self.folders[i + 1..] {
                if overlaps(a, b) {
                    return Some((a, b));
                }
            }
        }
        None
    }
}

/// Whether one folder is the other, or is in it, as the disk has them.
fn overlaps(a: &str, b: &str) -> bool {
    let real = |p: &str| {
        let real = std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
        PathBuf::from(storage::fold_path(&real.to_string_lossy()))
    };
    let (a, b) = (real(a), real(b));
    a.starts_with(&b) || b.starts_with(&a)
}

fn strip_folder(path: &Path, folder: &str) -> Option<String> {
    let path = path.to_string_lossy();
    let folded = storage::fold_path(&path);
    let folder = storage::fold_path(folder);
    let folder = folder.trim_end_matches(['\\', '/']);
    let after = folded.strip_prefix(folder)?;
    // `Music 2/x` is not in `Music`
    if !after.starts_with(['\\', '/']) {
        return None;
    }
    // folding keeps every length: the rest as it was written, for its case
    let rest = path.get(folder.len()..)?;
    let rest = rest.trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        return None;
    }
    Some(rest.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Library {
        Library::new(["/m/Music", "", "/m/Music 2"].map(String::from))
    }

    #[test]
    fn a_path_belongs_to_the_folder_it_is_in() {
        let lib = two();
        assert_eq!(lib.folders().len(), 2, "an empty one is none");
        let rel = |p: &str| lib.strip(Path::new(p)).map(|r| r.replace('\\', "/"));
        assert_eq!(rel("/m/Music/A/1.mp3").as_deref(), Some("A/1.mp3"));
        // not the first folder's `2/A/1.mp3`
        assert_eq!(rel("/m/Music 2/A/1.mp3").as_deref(), Some("A/1.mp3"));
        for outside in ["/m/Music 3/A/1.mp3", "/m/Music", "A/1.mp3"] {
            assert_eq!(rel(outside), None, "{outside}");
        }
    }

    #[test]
    fn only_a_folder_in_the_other_overlaps() {
        assert!(two().overlap().is_none());
        for other in ["/m/Music", "/m/Music/Artist", "/m"] {
            let lib = Library::new(["/m/Music".into(), other.into()]);
            assert!(lib.overlap().is_some(), "{other}");
        }
    }

    #[test]
    fn a_file_is_found_in_the_folder_that_has_it() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p);
        std::fs::create_dir_all(at("one/A")).unwrap();
        std::fs::create_dir_all(at("two/B")).unwrap();
        let lib = Library::new(["one", "two"].map(|f| at(f).to_string_lossy().into()));
        assert_eq!(lib.locate("A"), at("one/A"));
        assert_eq!(lib.locate("B"), at("two/B"));
        assert_eq!(lib.locate("C"), at("one/C"));
    }
}
