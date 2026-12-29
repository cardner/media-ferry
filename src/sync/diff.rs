//! What a sync would change, album by album, for the Preview and the dashboard.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::config::AppConfig;
use super::jobs::{build_copy_jobs, dest_adopt_held};
use super::plan::{CopyJob, CopyOp, DeviceScan, LibraryPlan, ScanReport};
use crate::storage;

/// A file a sync puts on the player.
#[derive(Clone, Debug, Default)]
pub struct NewFile {
    /// Its library path.
    pub rel: String,
    pub bytes: u64,
    /// Music, not a picture or an `.nfo` file that goes with it.
    pub music: bool,
}

/// A file a sync takes off the player.
#[derive(Clone, Debug, Default)]
pub struct RemovedFile {
    /// The library path it came from, or its path on the player.
    pub rel: String,
    /// Its size there; 0 for a leftover whose size is not kept.
    pub bytes: u64,
    /// Music, not a leftover such as cover art or a hidden `._` file.
    pub music: bool,
    /// The library still has it.
    pub in_library: bool,
}

/// What a sync does in one top-level folder.
#[derive(Clone, Debug, Default)]
pub struct AlbumChange {
    pub name: String,
    pub added: Vec<NewFile>,
    /// Files that take the place of an older version on the player.
    pub replaced: Vec<NewFile>,
    /// Size on the player of the versions `replaced` takes the place of.
    pub replaced_bytes: u64,
    pub removed: Vec<RemovedFile>,
}

impl AlbumChange {
    /// Files to copy: new ones and new versions.
    pub fn add_files(&self) -> u32 {
        (self.added.len() + self.replaced.len()) as u32
    }

    pub fn remove_files(&self) -> u32 {
        self.removed.len() as u32
    }

    pub fn add_bytes(&self) -> u64 {
        let files = self.added.iter().chain(&self.replaced);
        files.map(|f| f.bytes).sum()
    }

    /// The old versions' bytes too, as they are freed.
    pub fn remove_bytes(&self) -> u64 {
        self.replaced_bytes + self.removed.iter().map(|f| f.bytes).sum::<u64>()
    }

    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.replaced.is_empty() && self.removed.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlanDiff {
    /// Folders the player has no music from yet.
    pub added: Vec<AlbumChange>,
    /// Folders the player has music from, before and after.
    pub modified: Vec<AlbumChange>,
    /// Folders the player keeps no music from.
    pub removed: Vec<AlbumChange>,
    /// Files already on the player that a sync leaves as they are (neither
    /// replaced, renamed nor removed), and their size there.
    pub unchanged: usize,
    pub unchanged_bytes: u64,
    /// Files already on the player that are renamed into place (the library
    /// file moved), not copied again.
    pub moved: u32,
}

impl PlanDiff {
    /// Every folder a sync changes something in.
    pub fn folders(&self) -> impl Iterator<Item = &AlbumChange> {
        self.added.iter().chain(&self.modified).chain(&self.removed)
    }

    pub fn add_files(&self) -> u32 {
        self.folders().map(AlbumChange::add_files).sum()
    }

    pub fn remove_files(&self) -> u32 {
        self.folders().map(AlbumChange::remove_files).sum()
    }

    /// The songs among `remove_files`: no hidden files or cover art.
    pub fn remove_songs(&self) -> usize {
        let files = self.folders().flat_map(|a| &a.removed);
        files.filter(|f| f.music).count()
    }

    pub fn add_bytes(&self) -> u64 {
        self.folders().map(AlbumChange::add_bytes).sum()
    }

    pub fn remove_bytes(&self) -> u64 {
        self.folders().map(AlbumChange::remove_bytes).sum()
    }

    pub fn net_bytes(&self) -> i64 {
        self.add_bytes() as i64 - self.remove_bytes() as i64
    }
}

fn album_folder(rel: &str) -> String {
    Path::new(rel)
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_else(|| rel.to_string())
}

fn sort_changes(rows: &mut [AlbumChange]) {
    rows.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
}

/// What a sync would do by a report. Making it reads the manifest on the
/// player, so that is done once, for all that show it.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// By album, for the Preview and the dashboard.
    pub diff: PlanDiff,
    /// Bytes the player's volume gains and loses.
    pub add: u64,
    pub remove: u64,
}

impl Changes {
    pub fn of(config: &AppConfig, report: &ScanReport) -> Self {
        let jobs = match &report.plan {
            Some(plan) => build_copy_jobs(config, plan, &report.device_scans),
            None => Vec::new(),
        };
        let _span = crate::trace::span("sync.changes");
        let dest = config.dest_drive();
        let (add, remove) = dest_space_delta(&dest, report, &jobs);
        // files left alone are no part of what a sync changes
        let scan = report.device_scans.get(&dest);
        let without_kept = scan.filter(|_| !report.kept_twins.is_empty()).map(|scan| {
            let mut scan = scan.clone();
            for files in scan.artist_files.values_mut() {
                files.retain(|rel| !report.kept_twins.contains(&storage::fold_rel(rel)));
            }
            scan
        });
        let diff = classify_plan_diff(
            report.plan.as_ref(),
            without_kept.as_ref().or(scan),
            &dest,
            &jobs,
            &report.stale_files,
            &report.device_names,
        );
        Self { diff, add, remove }
    }
}

/// `names` maps an iPod's folded `Fnn/` paths to library paths (empty on
/// other players): files are grouped by the library album they came from.
/// An `Fnn/` file it does not name is not this app's and stays.
pub fn classify_plan_diff(
    plan: Option<&LibraryPlan>,
    dest_scan: Option<&DeviceScan>,
    dest_root: &str,
    jobs: &[CopyJob],
    stale: &[String],
    names: &HashMap<String, String>,
) -> PlanDiff {
    let dest_fold = storage::fold_path(dest_root);
    let dest_scan = dest_scan.cloned().unwrap_or_default();
    // top-level folders with music planned: whole assigned folders, plus the
    // folders of files chosen one by one (selection, sample, playlists)
    let planned: HashMap<String, String> = plan
        .map(|p| {
            p.assignments
                .keys()
                .cloned()
                .chain(p.extra_files.iter().map(|e| album_folder(&e.rel_path)))
                .map(|name| (storage::fold_rel(&name), name))
                .collect()
        })
        .unwrap_or_default();
    // the library path a device file stands for; None: not ours, kept
    let library_rel = |rel: &str| -> Option<String> {
        if names.is_empty() {
            return Some(rel.to_string());
        }
        match names.get(&storage::fold_rel(rel)) {
            Some(lib) => Some(lib.clone()),
            None if crate::ipod::is_short_layout(&rel.replace('\\', "/")) => None,
            None => Some(rel.to_string()),
        }
    };
    // album folder (folded) -> (its name, the device files in it)
    let mut dest_files: HashMap<String, (String, Vec<String>)> = HashMap::new();
    let mut device_rels: Vec<&String> = dest_scan.artist_files.values().flatten().collect();
    device_rels.sort();
    for rel in device_rels {
        let Some(lib) = library_rel(rel) else {
            continue;
        };
        let folder = album_folder(&lib);
        dest_files
            .entry(storage::fold_rel(&folder))
            .or_insert_with(|| (folder, Vec::new()))
            .1
            .push(rel.clone());
    }
    let dest_albums: HashMap<String, String> = dest_files
        .iter()
        .map(|(fold, (name, _))| (fold.clone(), name.clone()))
        .collect();

    let mut work: HashMap<String, AlbumChange> = HashMap::new();
    let ensure = |map: &mut HashMap<String, AlbumChange>, fold: &str, fallback: &str| {
        map.entry(fold.to_string()).or_insert_with(|| AlbumChange {
            name: planned
                .get(fold)
                .cloned()
                .or_else(|| dest_albums.get(fold).cloned())
                .unwrap_or_else(|| fallback.to_string()),
            ..AlbumChange::default()
        });
    };

    // files on the player a job renames into place: neither added nor removed
    let held = dest_adopt_held(jobs, dest_root);
    let mut moved = 0u32;
    for job in jobs {
        if job.op == CopyOp::Adopt && storage::fold_path(&job.adopt_from).starts_with(&dest_fold) {
            moved += 1;
            continue;
        }
        let folder = album_folder(job.library_rel());
        let fold = storage::fold_rel(&folder);
        ensure(&mut work, &fold, &folder);
        let row = work.get_mut(&fold).unwrap();
        let file = NewFile {
            rel: job.library_rel().to_string(),
            bytes: job.transfer_bytes,
            music: !job.is_companion(),
        };
        if job.op == CopyOp::Replace {
            row.replaced.push(file);
            row.replaced_bytes += dest_scan.lookup(&job.rel_path).map_or(0, |(old, _)| old);
        } else {
            row.added.push(file);
        }
    }

    // exactly the files a sync removes: one in a folder no longer chosen stays
    // when a playlist on the player names it, or when nothing is to be removed
    let library: HashSet<String> = plan
        .filter(|_| !stale.is_empty())
        .map(|p| p.source_files.values().flatten())
        .into_iter()
        .flatten()
        .map(|e| storage::fold_rel(&e.rel_path))
        .collect();
    let mut stale_folds: HashSet<String> = HashSet::new();
    for rel in stale {
        let key = storage::fold_rel(rel);
        if held.contains(&key) || !stale_folds.insert(key) {
            continue;
        }
        let name = library_rel(rel).unwrap_or_else(|| rel.clone());
        let folder = album_folder(&name);
        let fold = storage::fold_rel(&folder);
        ensure(&mut work, &fold, &folder);
        work.get_mut(&fold).unwrap().removed.push(RemovedFile {
            bytes: dest_scan.lookup(rel).map_or(0, |(size, _)| size),
            music: storage::is_audio(rel.rsplit(['/', '\\']).next().unwrap_or(rel)),
            in_library: library.contains(&storage::fold_rel(&name)),
            rel: name,
        });
    }

    let mut diff = PlanDiff {
        moved,
        ..PlanDiff::default()
    };
    // device files a sync writes over: not kept as they are
    let replaced: HashSet<String> = jobs
        .iter()
        .filter(|job| job.op == CopyOp::Replace)
        .map(|job| storage::fold_rel(&job.rel_path))
        .collect();
    // folders with a file that stays
    let mut keeping: HashSet<&String> = HashSet::new();
    for (fold, (_, files)) in &dest_files {
        let mut seen: HashSet<String> = HashSet::new();
        for rel in files {
            let key = storage::fold_rel(rel);
            if replaced.contains(&key)
                || stale_folds.contains(&key)
                || held.contains(&key)
                || !seen.insert(key)
            {
                continue;
            }
            keeping.insert(fold);
            diff.unchanged += 1;
            diff.unchanged_bytes += dest_scan.lookup(rel).map(|(sz, _)| sz).unwrap_or(0);
        }
    }

    for (fold, change) in work {
        if change.is_empty() {
            continue;
        }
        let stays = planned.contains_key(&fold) || keeping.contains(&fold);
        let rows = match (stays, dest_albums.contains_key(&fold)) {
            (true, true) => &mut diff.modified,
            (true, false) => &mut diff.added,
            (false, _) => &mut diff.removed,
        };
        rows.push(change);
    }

    sort_changes(&mut diff.added);
    sort_changes(&mut diff.modified);
    sort_changes(&mut diff.removed);
    diff
}

/// Bytes the dest volume will gain and lose once this sync finishes.
fn dest_space_delta(dest: &str, report: &ScanReport, jobs: &[CopyJob]) -> (u64, u64) {
    let dest_fold = storage::fold_path(dest);
    let add = jobs
        .iter()
        .map(|job| match job.op {
            CopyOp::Add => job.transfer_bytes,
            CopyOp::Replace => 0,
            CopyOp::Adopt => {
                if storage::fold_path(&job.adopt_from).starts_with(&dest_fold) {
                    0
                } else {
                    job.transfer_bytes
                }
            }
        })
        .sum();
    let scan = report.device_scans.get(dest);
    let held = dest_adopt_held(jobs, dest);
    let remove = report
        .stale_files
        .iter()
        .filter(|rel| !held.contains(&storage::fold_rel(rel)))
        .map(|rel| {
            scan.and_then(|s| s.lookup(rel).map(|(sz, _)| sz))
                .unwrap_or(0)
        })
        .sum();
    (add, remove)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::plan::FileEntry;
    use crate::sync::tests::sep;

    #[test]
    fn preview_kept_counts_files_left_as_they_are() {
        let entry = |rel: &str| FileEntry {
            rel_path: rel.into(),
            size: 10,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan::default();
        for (artist, files) in [
            ("Kept", vec!["Kept/A/1.mp3", "Kept/A/2.mp3"]),
            (
                "Grew",
                vec![
                    "Grew/A/1.mp3",
                    "Grew/A/2.mp3",
                    "Grew/B/1.mp3",
                    "Grew/B/2.mp3",
                ],
            ),
        ] {
            plan.assignments.insert(artist.into(), "/w".into());
            plan.source_files
                .insert(artist.into(), files.iter().map(|f| entry(f)).collect());
        }
        let mut scan = DeviceScan::default();
        let on_player = [
            ("Kept/A/1.mp3", 7),
            ("Kept/A/2.mp3", 7),
            ("Grew/A/1.mp3", 5),
            ("Grew/A/2.mp3", 5),
            ("Grew/A/old.mp3", 5),
            ("Gone/C/1.mp3", 9),
        ];
        for (rel, size) in on_player {
            let rel = sep(&rel.split('/').collect::<Vec<_>>());
            scan.files.insert(storage::fold_rel(&rel), (size, 0.0));
            scan.artist_files
                .entry(
                    rel.split(std::path::MAIN_SEPARATOR)
                        .next()
                        .unwrap()
                        .to_string(),
                )
                .or_default()
                .push(rel);
        }
        let job = |rel: &str, op| CopyJob {
            rel_path: sep(&rel.split('/').collect::<Vec<_>>()),
            transfer_bytes: 10,
            op,
            ..CopyJob::default()
        };
        let jobs = [
            job("Grew/A/2.mp3", CopyOp::Replace),
            job("Grew/B/1.mp3", CopyOp::Add),
            job("Grew/B/2.mp3", CopyOp::Add),
        ];
        let stale = vec![sep(&["Grew", "A", "old.mp3"]), sep(&["Gone", "C", "1.mp3"])];

        let diff = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            "/w",
            &jobs,
            &stale,
            &HashMap::new(),
        );
        // Kept/A/1, Kept/A/2 and Grew/A/1 stay; Grew/A/2 is replaced, old.mp3 is stale, Gone is removed
        assert_eq!((diff.unchanged, diff.unchanged_bytes), (3, 19), "{diff:?}");
        assert_eq!(diff.modified.len(), 1, "{diff:?}");
        assert_eq!(diff.removed.len(), 1, "{diff:?}");
    }

    /// A player's music folder: `files` are (path, size).
    fn scan_of(files: &[(&str, u64)]) -> DeviceScan {
        let mut scan = DeviceScan::default();
        for (rel, size) in files {
            let rel = sep(&rel.split('/').collect::<Vec<_>>());
            scan.files.insert(storage::fold_rel(&rel), (*size, 0.0));
            scan.artist_files
                .entry(album_folder(&rel))
                .or_default()
                .push(rel);
        }
        scan
    }

    #[test]
    fn preview_counts_as_removed_only_what_a_sync_removes() {
        // a playlist on the player still names Kept/A/1: the sweep leaves it
        let scan = scan_of(&[
            ("Kept/A/1.mp3", 7),
            ("Kept/A/2.mp3", 7),
            ("Gone/B/1.mp3", 9),
        ]);
        let stale = [sep(&["Kept", "A", "2.mp3"]), sep(&["Gone", "B", "1.mp3"])];
        let plan = LibraryPlan::default();
        let diff = |stale: &[String]| {
            classify_plan_diff(Some(&plan), Some(&scan), "/w", &[], stale, &HashMap::new())
        };
        let some = diff(&stale);
        assert_eq!(
            (some.remove_files(), some.remove_bytes()),
            (2, 16),
            "{some:?}"
        );
        assert_eq!((some.unchanged, some.unchanged_bytes), (1, 7), "{some:?}");
        let names = |rows: &[AlbumChange]| rows.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            (names(&some.modified), names(&some.removed)),
            (vec!["Kept".into()], vec!["Gone".into()])
        );
        // keep_existing: nothing is removed
        let none = diff(&[]);
        assert_eq!(none.remove_files(), 0, "{none:?}");
        assert!(none.removed.is_empty(), "{none:?}");
    }

    #[test]
    fn ipod_preview_groups_short_named_files_by_library_album() {
        use crate::ipod::short_path;
        let entry = |rel: &str| FileEntry {
            rel_path: rel.into(),
            size: 10,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("Kept".into(), "/ipod".into());
        plan.source_files.insert(
            "Kept".into(),
            vec![entry("Kept/A/1.flac"), entry("Kept/A/2.flac")],
        );
        plan.desired_files
            .extend(["Kept/A/1.flac".to_string(), "Kept/A/2.flac".to_string()]);

        let (kept1, kept2) = (short_path("Kept/A/1.flac"), short_path("Kept/A/2.flac"));
        let dropped = short_path("Dropped/B/1.flac");
        let orphan = short_path("Renamed/C/1.flac");
        let finders = "F03/FINDER.m4a".to_string();
        let mut scan = DeviceScan::default();
        for rel in [&kept1, &kept2, &dropped, &orphan, &finders] {
            scan.files.insert(storage::fold_rel(rel), (10, 0.0));
            scan.artist_files
                .entry(rel[..3].to_string())
                .or_default()
                .push(rel.clone());
        }
        let names: HashMap<String, String> = [
            (&kept1, "Kept/A/1.flac"),
            (&kept2, "Kept/A/2.flac"),
            (&dropped, "Dropped/B/1.flac"),
            (&orphan, "Old Artist/C/Song"),
        ]
        .into_iter()
        .map(|(k, v)| (storage::fold_rel(k), v.to_string()))
        .collect();
        let stale = vec![dropped.clone(), orphan.clone()];

        let diff = classify_plan_diff(Some(&plan), Some(&scan), "/ipod", &[], &stale, &names);
        assert!(
            diff.added.is_empty() && diff.modified.is_empty(),
            "{diff:?}"
        );
        assert_eq!(
            (diff.unchanged, diff.unchanged_bytes),
            (2, 20),
            "the chosen album's two files already on the iPod stay"
        );
        let removed: Vec<(&str, u32)> = diff
            .removed
            .iter()
            .map(|a| (a.name.as_str(), a.remove_files()))
            .collect();
        assert_eq!(
            removed,
            [("Dropped", 1), ("Old Artist", 1)],
            "no Fnn rows, and Finder's file stays"
        );

        // without the names every Fnn folder would look removed
        let blind = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            "/ipod",
            &[],
            &stale,
            &HashMap::new(),
        );
        assert!(blind.removed.iter().any(|a| a.name.starts_with('F')));
    }
}
