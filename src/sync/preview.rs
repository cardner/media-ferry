//! What a sync would do, as the lines its Preview shows. Changes nothing.

use super::config::AppConfig;
use super::plan::{CopyJob, CopyOp, ScanReport};
use super::result::SyncResult;
use super::wifi::is_over_wifi;
use super::zune::conversion_line;
use crate::storage::{self, target};
use crate::util::format::{human_size, plural};
use crate::util::ProgressFn;

/// Files that a sync preview lists of its removals, and of its copies.
const PREVIEW_CAP: usize = 80;

/// `refused` is why a sync would not start.
pub(super) fn preview_sync(
    config: &AppConfig,
    report: &ScanReport,
    jobs: &[CopyJob],
    refused: Option<&str>,
    progress: ProgressFn,
) -> SyncResult {
    let modify = jobs.iter().filter(|j| j.op != CopyOp::Add).count();
    let add = jobs.len().saturating_sub(modify);
    let mut r = SyncResult::default();
    if let Some(why) = refused {
        r.log(format!("A sync would stop here: {why}"));
    }
    r.log(format!("Writes to {}", config.target_line()));
    for src in config.library().folders() {
        for line in target::synced_copy_warnings(src) {
            r.log(line);
        }
    }
    for line in super::index::doubles_note(&report.doubles) {
        r.log(line);
    }
    for line in &report.twin_warnings {
        r.log(line);
    }
    if !report.kept_twins.is_empty() {
        r.log(format!(
            "  {} file(s) on the player may be from them and are not indexed: left as they are",
            report.kept_twins.len()
        ));
    }
    r.log(format!(
        "{} file(s) would remove, {} would modify, {} would add",
        report.stale_files.len(),
        modify,
        add
    ));
    let dest = config.dest_drive();
    if storage::has_other_card(&dest) {
        r.log("Another SD card seems to be in the Walkman than the one it had by cable: most of that one's songs are not on it. Check the removals: they are of the card that is in now.");
    }
    if let Some(line) = trash_line(&dest, report) {
        r.log(line);
    }
    if let Some(line) = long_copy_line(config, jobs) {
        r.log(line);
    }
    if config.is_zune() {
        if let Some(line) = conversion_line(config, jobs, progress) {
            r.log(line);
        }
    }
    // the last ones, as in the log of the sync itself
    let more = report.stale_files.len().saturating_sub(PREVIEW_CAP);
    if more > 0 {
        r.log(format!("... {more} more removals"));
    }
    for rel in &report.stale_files[more..] {
        r.log(format!("- {rel}"));
    }
    let more = jobs.len().saturating_sub(PREVIEW_CAP);
    if more > 0 {
        r.log(format!("... {more} more copies"));
    }
    for j in &jobs[more..] {
        r.log(j.progress_label());
    }
    r
}

/// Said when a sync over Wi-Fi would take more than about an hour. A real
/// NW-ZX300A took 1.7 to 2.3 MB in a second.
fn long_copy_line(config: &AppConfig, jobs: &[CopyJob]) -> Option<String> {
    const A_SECOND: u64 = 2_000_000;
    let sent = jobs.iter().filter(|j| j.op != CopyOp::Adopt);
    let bytes: u64 = sent.map(|j| j.transfer_bytes).sum();
    let hours = bytes / A_SECOND / 3600;
    (is_over_wifi(config) && hours > 0).then(|| {
        format!(
            "{} to send: over Wi-Fi that takes about {}. By cable it is much faster.",
            human_size(bytes),
            plural(hours, "hour")
        )
    })
}

/// musicOS keeps what is removed or replaced in a trash, which takes space until
/// the user empties it. Said when files were left out for want of space.
fn trash_line(dest: &str, report: &ScanReport) -> Option<String> {
    let left_out = report.plan.as_ref()?.no_room;
    if left_out == 0 {
        return None;
    }
    let now = match storage::in_trash(dest) {
        Some(0) | None => String::new(),
        Some(bytes) => format!(" Its trash holds {} now.", human_size(bytes)),
    };
    Some(format!(
        "{} left out: no room on the Walkman. What a sync over Wi-Fi removes goes to its trash, and takes space until you empty that on its web page.{now}",
        human_size(left_out)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;
    use crate::sync::plan::{DeviceScan, FileEntry, LibraryPlan};
    use crate::sync::sync_library;
    use crate::sync::tests::sep;

    #[test]
    fn sync_preview_lists_removals_before_copies() {
        let dest = "MUSIC".to_string();
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![
                FileEntry {
                    folder: 0,
                    rel_path: sep(&["Keep", "old.flac"]),
                    size: 10,
                    mtime: 9.0,
                    content_key: String::new(),
                },
                FileEntry {
                    folder: 0,
                    rel_path: sep(&["Keep", "new.flac"]),
                    size: 4,
                    mtime: 9.0,
                    content_key: String::new(),
                },
            ],
        );
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel(&sep(&["Keep", "old.flac"])), (3, 0.0));
        scan.files
            .insert(storage::fold_rel(&sep(&["Gone", "x.flac"])), (8, 0.0));
        let mut report = ScanReport {
            plan: Some(plan),
            stale_files: vec![sep(&["Gone", "x.flac"])],
            ..ScanReport::default()
        };
        report.device_scans.insert(dest.clone(), scan);

        let mut settings = crate::walkman::SyncSettings {
            auto_detect_drives: false,
            active_device: "test".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "test".into(),
            crate::walkman::DeviceProfile {
                name: "test".into(),
                allow_same_volume: true,
                internal_drive: dest,
                dest: "internal".into(),
                ..crate::walkman::DeviceProfile::default()
            },
        );
        let config = AppConfig {
            settings,
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };
        let preview = sync_library(&config, &report, true, &mut |_, _, _| {});
        let logs = preview.logs.join("\n");
        let remove_at = logs.find("- ").expect(&logs);
        let replace_at = logs.find("~ ").expect(&logs);
        let add_at = logs.find("+ ").expect(&logs);
        assert!(remove_at < replace_at && replace_at < add_at, "{logs}");
        assert!(logs.contains("would remove"));
        assert!(logs.contains("would modify"));
        assert!(logs.contains("would add"));
    }

    #[test]
    fn a_long_preview_lists_the_last_files() {
        let config = AppConfig {
            settings: crate::walkman::SyncSettings {
                auto_detect_drives: false,
                ..Default::default()
            },
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };
        let report = ScanReport {
            plan: Some(LibraryPlan::default()),
            stale_files: (0..200).map(|i| format!("{i}.flac")).collect(),
            ..ScanReport::default()
        };
        let logs = sync_library(&config, &report, true, &mut |_, _, _| {}).logs;
        let at = logs
            .iter()
            .position(|l| l == "... 120 more removals")
            .expect("the files left out");
        assert_eq!(logs[at + 1], "- 120.flac");
        assert_eq!(logs[at + PREVIEW_CAP], "- 199.flac");
        assert_eq!(logs.len(), at + PREVIEW_CAP + 1);
    }
}
