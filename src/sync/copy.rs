//! Copying files to a player that is a drive, and removing them.

use std::fs;

use super::config::AppConfig;
use super::jobs::{dest_relative, sort_copy_jobs};
use super::plan::CopyJob;
use super::result::SyncResult;
use crate::catalog::{self, Catalog};
use crate::manifest::Manifest;
use crate::storage;
use crate::util::ProgressFn;

pub fn execute_copies(config: &AppConfig, jobs: &[CopyJob], progress: ProgressFn) -> SyncResult {
    let mut ordered = jobs.to_vec();
    sort_copy_jobs(&mut ordered);
    execute_copies_ordered(config, &ordered, progress)
}

pub(super) fn execute_copies_ordered(
    config: &AppConfig,
    jobs: &[CopyJob],
    progress: ProgressFn,
) -> SyncResult {
    let mut result = SyncResult::default();
    let on = match config.checked_target() {
        Ok(on) => on,
        Err(why) => {
            result.failed = jobs.len() as u32;
            result.log(why);
            return result;
        }
    };
    let dest = on.folder().to_string();
    // a song may be moved over from the player's other drive
    let other = config.checked(&config.other_drive()).ok();
    let mut manifest = Manifest::load(&dest);
    let cat = Catalog::open(None).ok();
    let dest_kind = if config.dest_is_internal() {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let total: u64 = jobs.iter().map(|j| j.transfer_bytes).sum();
    let mut done = 0u64;
    for job in jobs {
        let label = job.progress_label();
        progress(&label, done, total);
        // planned for another drive than the one just checked
        if dest_relative(&job.dst, &dest).is_none() {
            result.failed += 1;
            result.log(format!("not copied, {} is not in {dest}", job.dst));
            continue;
        }
        if !job.adopt_from.is_empty() && !storage::is_remote(&job.adopt_from) {
            let mut checked = [Some(&on), other.as_ref()].into_iter().flatten();
            let holder = checked.find(|t| t.holds(&job.adopt_from));
            if holder.is_some_and(|t| on.take(t, &job.adopt_from, &job.dst).is_ok()) {
                result.copied += 1;
                result.log(label.as_str());
                let size = fs::metadata(&job.dst)
                    .map(|m| m.len())
                    .unwrap_or(job.transfer_bytes);
                manifest.remember(
                    &job.rel_path,
                    job.transfer_bytes,
                    job.source_mtime,
                    size,
                    &job.content_key,
                );
                if let Some(cat) = &cat {
                    cat.upsert_dest_file(
                        dest_kind,
                        &dest,
                        &job.rel_path,
                        size,
                        storage::now_mtime(&job.dst),
                        &job.content_key,
                    );
                    if let Some(old_rel) = dest_relative(&job.adopt_from, &dest) {
                        cat.forget_dest_file(dest_kind, &dest, &old_rel);
                    }
                }
                done += job.transfer_bytes;
                progress(&label, done, total);
                continue;
            }
        }
        match on.copy(&job.src, &job.dst, &mut |n| {
            progress(&label, done.saturating_add(n), total);
        }) {
            Ok(copied) => {
                result.copied += 1;
                result.log(label.as_str());
                manifest.remember(
                    &job.rel_path,
                    job.transfer_bytes,
                    job.source_mtime,
                    copied,
                    &job.content_key,
                );
                // the catalog has the player's music only
                if let Some(cat) = cat.as_ref().filter(|_| !job.is_companion()) {
                    cat.upsert_dest_file(
                        dest_kind,
                        &dest,
                        &job.rel_path,
                        copied,
                        storage::now_mtime(&job.dst),
                        &job.content_key,
                    );
                }
            }
            Err(e) => {
                result.failed += 1;
                result.log(format!("copy failed {}: {e}", job.rel_path));
            }
        }
        done += job.transfer_bytes;
        progress(&label, done, total);
    }
    let _ = manifest.save(&on, &dest);
    result
}

pub(super) fn cleanup_stale_files(
    config: &AppConfig,
    stale: &[String],
    dry_run: bool,
    log_missing: bool,
    progress: ProgressFn,
) -> SyncResult {
    let mut result = SyncResult::default();
    let on = match (dry_run, config.checked_target()) {
        (true, _) => None,
        (false, Ok(on)) => Some(on),
        (false, Err(why)) => {
            result.failed = 1;
            result.log(why);
            return result;
        }
    };
    let dest = config.dest_drive();
    let dest_kind = if config.dest_is_internal() {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let cat = Catalog::open(None).ok();
    let mut manifest = Manifest::load(&dest);
    let total = stale.len() as u64;
    if total == 0 {
        progress("nothing to remove", 1, 1);
        return result;
    }
    progress("removing stale files", 0, total);
    for (index, rel) in stale.iter().enumerate() {
        let line = format!("- {rel}");
        let done = index as u64;
        progress(&line, done, total);
        let path = storage::join(&dest, &[rel]);
        if !dry_run && !log_missing && !storage::exists(&path) {
            manifest.forget(rel);
            if let Some(cat) = &cat {
                cat.forget_dest_file(dest_kind, &dest, rel);
            }
            progress(&line, done + 1, total);
            continue;
        }
        result.log(line.clone());
        if on.as_ref().is_some_and(|on| on.remove(&path).is_ok()) {
            manifest.forget(rel);
            if let Some(cat) = &cat {
                cat.forget_dest_file(dest_kind, &dest, rel);
            }
        }
        progress(&line, done + 1, total);
    }
    if let Some(on) = &on {
        let _ = manifest.save(on, &dest);
    }
    result
}

pub(super) fn refresh_dest_usage(config: &AppConfig) {
    let dest = config.dest_drive();
    if dest.is_empty() {
        return;
    }
    let _ = storage::refresh_disk_usage(&dest);
}
