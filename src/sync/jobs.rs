//! From a plan to the files to copy, and in which order.

use std::collections::{HashMap, HashSet};

use super::config::AppConfig;
use super::plan::{CopyJob, CopyOp, DeviceScan, FileEntry, LibraryPlan};
use crate::manifest::Manifest;
use crate::storage;

pub fn build_copy_jobs(
    config: &AppConfig,
    plan: &LibraryPlan,
    device_scans: &HashMap<String, DeviceScan>,
) -> Vec<CopyJob> {
    let mut span = crate::trace::span("sync.build_copy_jobs");
    let jobs = build_copy_jobs_inner(config, plan, device_scans);
    span.rows(jobs.len());
    jobs
}

fn build_copy_jobs_inner(
    config: &AppConfig,
    plan: &LibraryPlan,
    device_scans: &HashMap<String, DeviceScan>,
) -> Vec<CopyJob> {
    let dest_drive = config.dest_drive();
    let other_drive = config.other_drive();
    let empty_scan = DeviceScan::default();
    let dest_scan = device_scans.get(&dest_drive).unwrap_or(&empty_scan);
    let other_scan = device_scans.get(&other_drive).unwrap_or(&empty_scan);
    let dest_manifest = Manifest::load(&dest_drive);
    let mut jobs = Vec::new();
    let library = config.library();
    let mut entries: Vec<&FileEntry> = Vec::new();
    for (folder, assigned) in &plan.assignments {
        if storage::fold_path(assigned) != storage::fold_path(&dest_drive) {
            continue;
        }
        if let Some(files) = plan.source_files.get(folder) {
            entries.extend(files);
        }
    }
    entries.extend(&plan.extra_files);
    // after the music, which matters more if the player fills up
    entries.extend(&plan.companions);
    let mut taken: HashSet<String> = HashSet::new();
    {
        for entry in entries {
            let source_rel = &entry.rel_path;
            let device_rel = plan.device_rel(source_rel);
            if !taken.insert(storage::fold_rel(&device_rel)) {
                continue; // two library files with one short name (vanishingly rare)
            }
            let rel = &device_rel;
            let src = library.path(entry.folder, source_rel);
            let source_key = if entry.content_key.is_empty() {
                None
            } else {
                Some(entry.content_key.as_str())
            };
            let dest_meta = dest_scan.lookup(rel);
            let dest_size = dest_meta.map(|(s, _)| s);
            let dest_key = dest_scan
                .content_keys
                .get(&storage::fold_rel(rel))
                .cloned()
                .or_else(|| dest_manifest.lookup(rel).map(|r| r.content_key.clone()))
                .unwrap_or_default();
            let again = plan.reconvert.contains(&storage::fold_rel(source_rel));
            if !again
                && dest_manifest.up_to_date(rel, entry.size, entry.mtime, dest_size, source_key)
            {
                continue;
            }
            if let Some((dst_size, _)) = dest_meta.filter(|_| !again) {
                let sk = source_key.unwrap_or("");
                let both = !sk.is_empty() && !dest_key.is_empty();
                if both && dest_key == sk && entry.size == dst_size {
                    continue;
                }
                if !both && entry.size == dst_size {
                    continue;
                }
            }
            let mut adopt_from = String::new();
            if dest_meta.is_none() && !config.keep_existing() {
                if let Some(held) = plan.moves.get(&storage::fold_rel(source_rel)) {
                    adopt_from = storage::join(&dest_drive, &[held]);
                } else if let Some(key) = source_key {
                    if let Some(held) = dest_scan.rel_for_key(key) {
                        adopt_from = storage::join(&dest_drive, &[&held]);
                    } else if let Some(held) = other_scan.rel_for_key(key) {
                        adopt_from = storage::join(&other_drive, &[&held]);
                    }
                }
            }
            let op = if !adopt_from.is_empty() {
                CopyOp::Adopt
            } else if dest_meta.is_some() {
                CopyOp::Replace
            } else {
                CopyOp::Add
            };
            jobs.push(CopyJob {
                src,
                dst: storage::join(&dest_drive, &[rel]),
                rel_path: rel.clone(),
                source_rel: if plan.short_names {
                    source_rel.clone()
                } else {
                    String::new()
                },
                transfer_bytes: entry.size,
                source_mtime: entry.mtime,
                content_key: source_key.unwrap_or("").to_string(),
                adopt_from,
                op,
            });
        }
    }
    sort_copy_jobs(&mut jobs);
    jobs
}

pub(super) fn sort_copy_jobs(jobs: &mut [CopyJob]) {
    jobs.sort_by_key(|job| job.op.transfer_rank());
}

pub(super) fn dest_relative(path: &str, dest: &str) -> Option<String> {
    let folded = storage::fold_path(path);
    let dest = storage::fold_path(dest);
    let dest = dest.trim_end_matches(['\\', '/']);
    let rest = folded.strip_prefix(dest)?;
    let rest = rest.trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        None
    } else {
        Some(rest.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))
    }
}

pub(super) fn dest_adopt_held(jobs: &[CopyJob], dest: &str) -> HashSet<String> {
    jobs.iter()
        .filter(|job| job.op == CopyOp::Adopt && !job.adopt_from.is_empty())
        .filter_map(|job| dest_relative(&job.adopt_from, dest))
        .map(|rel| storage::fold_rel(&rel))
        .collect()
}

pub(super) fn partition_stale<'a>(
    stale: &'a [String],
    held: &HashSet<String>,
) -> (Vec<&'a String>, Vec<&'a String>) {
    let mut ready = Vec::new();
    let mut deferred = Vec::new();
    for rel in stale {
        if held.contains(&storage::fold_rel(rel)) {
            deferred.push(rel);
        } else {
            ready.push(rel);
        }
    }
    (ready, deferred)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::tests::{job, sep, test_config};
    use std::fs;

    #[test]
    fn copy_jobs_run_adopt_replace_then_add() {
        let mut jobs = vec![
            job("new.flac", CopyOp::Add, ""),
            job("old.flac", CopyOp::Replace, ""),
            job("moved.flac", CopyOp::Adopt, r"E:\MUSIC\held.flac"),
            job("later.flac", CopyOp::Add, ""),
        ];
        sort_copy_jobs(&mut jobs);
        assert_eq!(
            jobs.iter().map(|j| j.op).collect::<Vec<_>>(),
            vec![CopyOp::Adopt, CopyOp::Replace, CopyOp::Add, CopyOp::Add]
        );
    }

    #[test]
    fn adopt_sources_are_deferred_until_after_rename() {
        let dest = r"E:\MUSIC";
        let held = dest_adopt_held(
            &[job(
                "Artist\\track.flac",
                CopyOp::Adopt,
                &storage::join(dest, &["OldArtist", "track.flac"]),
            )],
            dest,
        );
        let stale = vec![sep(&["Gone", "x.flac"]), sep(&["OldArtist", "track.flac"])];
        let (ready, deferred) = partition_stale(&stale, &held);
        assert_eq!(ready, vec![&stale[0]]);
        assert_eq!(deferred, vec![&stale[1]]);
    }

    #[test]
    fn unkeyed_size_match_skips_despite_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let rel = "Keep/a.flac";
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![FileEntry {
                folder: 0,
                rel_path: rel.into(),
                size: 10,
                mtime: 1.0,
                content_key: String::new(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(rel), (10, 99_999.0));
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&test_config(&dest_s, PlayerKind::Stock), &plan, &scans);
        assert!(jobs.is_empty(), "{jobs:?}");
    }

    #[test]
    fn differing_content_keys_recopy_when_size_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let rel = "Keep/a.flac";
        let fold = storage::fold_rel(rel);
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![FileEntry {
                folder: 0,
                rel_path: rel.into(),
                size: 10,
                mtime: 1.0,
                content_key: "flac-new".into(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files.insert(fold.clone(), (10, 1.0));
        scan.content_keys.insert(fold, "flac-old".into());
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&test_config(&dest_s, PlayerKind::Stock), &plan, &scans);
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0].op, CopyOp::Replace);
    }
}
