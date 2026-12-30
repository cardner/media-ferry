//! Copying files to a player that is a drive, and removing them.

use std::io;

use super::config::AppConfig;
use super::jobs::{dest_relative, sort_copy_jobs};
use super::plan::CopyJob;
use super::result::SyncResult;
use super::unsaved::Unsaved;
use super::wifi;
use crate::catalog::{self, Catalog};
use crate::manifest::Manifest;
use crate::storage;
use crate::util::format::plural;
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
            result.needed = jobs.iter().flat_map(stands_in).collect();
            result.log(why);
            return result;
        }
    };
    let dest = on.folder().to_string();
    // a song may be moved over from the player's other drive
    let other = config.checked(&config.other_drive()).ok();
    let mut manifest = Manifest::load(&dest);
    let unsaved = Unsaved::of(&dest);
    let cat = Catalog::open(None).ok();
    let dest_kind = if config.dest_is_internal() {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let total: u64 = jobs.iter().map(|j| j.transfer_bytes).sum();
    let mut done = 0u64;
    let over_wifi = wifi::is_over_wifi(config);
    if over_wifi && jobs.is_empty() && unsaved.is_empty() {
        // the record would be sent, and the player look for songs, for nothing
        return result;
    }
    unsaved.complete(&mut manifest, &dest);
    for (index, job) in jobs.iter().enumerate() {
        if over_wifi && index > 0 && index % wifi::SAVE_EVERY == 0 {
            // the last save tells when it fails
            if manifest.save(&on, &dest).is_ok() {
                unsaved.saved();
            }
        }
        let label = job.progress_label();
        progress(&label, done, total);
        // planned for another drive than the one just checked
        if dest_relative(&job.dst, &dest).is_none() {
            result.failed += 1;
            result.needed.extend(stands_in(job));
            result.log(format!("not copied, {} is not in {dest}", job.dst));
            continue;
        }
        let movable = over_wifi || !storage::is_remote(&job.adopt_from);
        if !job.adopt_from.is_empty() && movable {
            let mut checked = [Some(&on), other.as_ref()].into_iter().flatten();
            let holder = checked.find(|t| t.holds(&job.adopt_from));
            if holder.is_some_and(|t| on.take(t, &job.adopt_from, &job.dst).is_ok()) {
                result.copied += 1;
                result.log(label.as_str());
                let size = storage::moved_size(&job.dst).unwrap_or(job.transfer_bytes);
                manifest.remember(
                    &job.rel_path,
                    job.transfer_bytes,
                    job.source_mtime,
                    size,
                    &job.content_key,
                );
                unsaved.sent(&manifest, &job.rel_path);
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
                unsaved.sent(&manifest, &job.rel_path);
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
            // the same would be said of each file after it
            Err(e) if storage::is_lost(&e) => {
                let left = jobs.len() - index;
                result.failed += left as u32;
                result
                    .needed
                    .extend(jobs[index..].iter().flat_map(stands_in));
                result.log(format!("{} not copied: {e}", plural(left, "file")));
                break;
            }
            Err(e) => {
                result.failed += 1;
                result.needed.extend(stands_in(job));
                result.log(format!("copy failed {}: {e}", job.rel_path));
            }
        }
        done += job.transfer_bytes;
        progress(&label, done, total);
    }
    let saved = manifest.save(&on, &dest);
    if saved.is_ok() {
        unsaved.saved();
    }
    if over_wifi {
        say_unsaved(saved, &mut result);
    }
    result
}

/// The files on the player that have the song of a job until it is done: the one
/// it is moved from, and one whose name the card takes for the same.
fn stands_in(job: &CopyJob) -> Vec<String> {
    let dest = job.dst.strip_suffix(&job.rel_path).unwrap_or_default();
    let from = dest_relative(&job.adopt_from, dest);
    let names = from.into_iter().chain([job.rel_path.clone()]);
    names.map(|rel| storage::same_on_card(&rel)).collect()
}

/// Forgets names that a copied song had before. Its file is there, under the
/// new one: it is not to be removed.
pub(super) fn forget_names(config: &AppConfig, names: &[String]) {
    let Ok(on) = config.checked_target() else {
        return;
    };
    let mut manifest = Manifest::load(on.folder());
    let kind = match config.dest_is_internal() {
        true => catalog::KIND_INTERNAL,
        false => catalog::KIND_SD,
    };
    let cat = Catalog::open(None).ok();
    for rel in names {
        manifest.forget(rel);
        if let Some(cat) = &cat {
            cat.forget_dest_file(kind, on.folder(), rel);
        }
    }
    let _ = manifest.save(&on, on.folder());
}

/// Over Wi-Fi a save can fail while the copies went well. A player that is gone
/// is said once, at the end.
fn say_unsaved(saved: io::Result<()>, result: &mut SyncResult) {
    if let Err(e) = saved {
        if !storage::is_lost(&e) {
            result.log(format!("the record of the copies could not be saved: {e}"));
        }
    }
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
    let unsaved = Unsaved::of(&dest);
    unsaved.complete(&mut manifest, &dest);
    let over_wifi = wifi::is_over_wifi(config);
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
        match on.as_ref().map(|on| on.remove(&path)) {
            Some(Ok(())) => {
                manifest.forget(rel);
                unsaved.removed(rel);
                if let Some(cat) = &cat {
                    cat.forget_dest_file(dest_kind, &dest, rel);
                }
            }
            Some(Err(e)) if over_wifi => {
                result.failed += 1;
                if storage::is_lost(&e) {
                    let left = stale.len() - index;
                    result.log(format!("{} not removed: {e}", plural(left, "file")));
                    break;
                }
                result.log(format!("not removed {rel}: {e}"));
            }
            Some(Err(_)) | None => {}
        }
        progress(&line, done + 1, total);
    }
    if let Some(on) = &on {
        let saved = manifest.save(on, &dest);
        if saved.is_ok() {
            unsaved.saved();
        }
        if over_wifi {
            say_unsaved(saved, &mut result);
        }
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
