//! A whole sync, from first to last, and the names the rest of the app uses. Each
//! step is in a file of its own in `src/sync`.

use std::borrow::Cow;
use std::path::Path;

use crate::catalog::Catalog;
use crate::storage::{self, target};
use crate::util::ProgressFn;

pub(crate) mod config;
pub mod confirmed;
mod copy;
mod diff;
mod index;
mod ipod;
mod jobs;
mod library_plan;
pub(crate) mod plan;
mod playlists;
pub(crate) mod result;
mod scan;
#[cfg(test)]
mod today_tests;
mod zune;

pub use config::AppConfig;
pub use copy::execute_copies;
use copy::{cleanup_stale_files, execute_copies_ordered, refresh_dest_usage};
pub use diff::{classify_plan_diff, AlbumChange, Changes, NewFile, PlanDiff, RemovedFile};
pub use index::{
    catalog_index_line, device_scan_from_catalog, file_row_to_entry, index_library, index_walkman,
    library_problem, resolve_source_folders, source_files_from_catalog,
};
use ipod::{
    clean_ipod_apple_double, follow_moved_songs, ipod_refusal, migrate_ipod_layout,
    trim_ipod_playlists, write_rockwheel_covers,
};
pub use ipod::{
    fix_ipod_playlist_paths, missing_itunesdb, rebuild_ipod_database, write_ipod_database,
};
pub use jobs::build_copy_jobs;
use jobs::{dest_adopt_held, partition_stale};
pub use library_plan::build_library_plan;
pub use plan::{CopyJob, CopyOp, DeviceScan, FileEntry, LibraryPlan, RemotePlaylist, ScanReport};
pub use playlists::{write_playlist_files, CHOSEN_PLAYLISTS, LIBRARY_PLAYLISTS};
pub use result::{is_file_line, SyncResult};
pub use scan::{build_scan_report, unconfirmed_removals, ScanOpts};
use zune::{cleanup_zune, sync_zune};

/// Files that a sync preview lists of its removals, and of its copies.
const PREVIEW_CAP: usize = 80;

pub fn cleanup_stale(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    let _span = crate::trace::span("sync.cleanup_stale");
    if config.is_zune() {
        return cleanup_zune(config, &report.stale_files, dry_run, progress);
    }
    let result = cleanup_stale_files(config, &report.stale_files, dry_run, true, progress);
    if !dry_run {
        refresh_dest_usage(config);
    }
    result
}

pub fn sync_library(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    sync_library_with(config, report, dry_run, &mut |_| {}, progress)
}

/// `sync_library`, running `before_ipod_db` (the likes sync) after the copy and
/// just before an iPod's iTunesDB is written, so one write carries both.
pub fn sync_library_with(
    config: &AppConfig,
    report: &ScanReport,
    dry_run: bool,
    before_ipod_db: &mut dyn FnMut(&mut SyncResult),
    progress: ProgressFn,
) -> SyncResult {
    let _span = crate::trace::span("sync.sync_library");
    let Some(plan) = &report.plan else {
        let mut r = SyncResult::default();
        r.log(if report.blocked.is_empty() {
            "No plan."
        } else {
            &report.blocked
        });
        r.log("Nothing was changed.");
        return r;
    };
    let refused = config.target_refusal().or_else(|| ipod_refusal(config));
    if let (Some(why), false) = (&refused, dry_run) {
        let mut r = SyncResult {
            failed: 1,
            ..SyncResult::default()
        };
        r.log(why);
        r.log("Nothing was changed.");
        return r;
    }
    let jobs = build_copy_jobs(config, plan, &report.device_scans);
    let modify = jobs.iter().filter(|j| j.op != CopyOp::Add).count();
    let add = jobs.len().saturating_sub(modify);
    if dry_run {
        let mut r = SyncResult::default();
        if let Some(why) = &refused {
            r.log(format!("A sync would stop here: {why}"));
        }
        r.log(format!("Writes to {}", config.target_line()));
        for line in target::synced_copy_warnings(&config.source_dir()) {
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
        if config.is_zune() {
            let cat = Catalog::open(None).ok();
            let total = jobs.len() as u64;
            let mut convert = 0;
            for (i, j) in jobs.iter().enumerate() {
                if i % 64 == 0 {
                    progress("Zune: checking formats", i as u64, total);
                }
                let path = Path::new(&j.src);
                let needs = match &cat {
                    Some(cat) => crate::zune::upload::needs_converting(cat, path, &j.content_key),
                    None => {
                        crate::zune::upload::zune_format(&crate::ipod::tags::ext_of(&j.src), "aac")
                            .is_none()
                    }
                };
                convert += usize::from(needs);
            }
            if convert > 0 {
                use crate::zune::convert;
                let setting = &config.settings.zune_ffmpeg;
                let lossless = config.zune_lossless();
                let to = convert::Preset::for_ext("", lossless).label();
                r.log(match convert::find(setting) {
                    Ok(ff) => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first, with {}; converted files are kept for next time",
                        convert::tool(&ff, lossless)
                    ),
                    Err(why) if setting.trim().is_empty() && convert::can_fetch() => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first; {why}, so the sync downloads one"
                    ),
                    Err(why) => format!(
                        "Zune: {convert} of these (FLAC, ALAC and the like) need converting, and will be skipped: {why}"
                    ),
                });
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
        return r;
    }
    if config.is_zune() {
        // worked out first, as the music was planned around it
        let podcasts = crate::podcast::sync::Room::of(config, 0);
        let removed = crate::podcast::sync::remove(config, podcasts);
        let mut result = sync_zune(config, report, &jobs, progress);
        for line in removed {
            result.log(line);
        }
        for line in crate::podcast::sync::copy(config, podcasts, progress) {
            result.log(line);
        }
        progress("Zune: writing playlists", 0, 0);
        if let (Ok(on), Ok(mut cat)) = (config.checked_target(), Catalog::open(None)) {
            let (playlists, all) = plan.zune_playlists();
            crate::zune::playlists::sync(
                &on,
                &config.settings.zune_key_file,
                &playlists,
                all,
                &mut cat,
                &mut result,
            );
        }
        // likes after the uploads, so hearts can go on the tracks just sent
        progress("Zune: syncing likes", 0, 0);
        before_ipod_db(&mut result);
        if let Ok(mut cat) = Catalog::open(None) {
            let finder = config.settings.sync_steps.artist_pictures.then(|| {
                let key = config.credentials.secret("fanart_key").unwrap_or_else(|e| {
                    result.log(format!("fanart.tv key: {e}; looking without it"));
                    String::new()
                });
                crate::zune::artist_find::Finder::new(&key)
            });
            let sent = config.checked_target().and_then(|on| {
                crate::zune::artists::sync(
                    &on,
                    &config.settings.zune_key_file,
                    Path::new(&config.source_dir()),
                    finder.as_ref(),
                    &mut cat,
                    progress,
                )
            });
            match sent {
                Ok(report) => {
                    let lines = [report.download_summary(), report.summary()];
                    for line in lines.into_iter().flatten() {
                        result.log(line);
                    }
                }
                Err(e) => result.log(format!("Zune: artist pictures not sent: {e}")),
            }
        }
        return result;
    }
    let dest = config.dest_drive();
    let mut jobs = jobs;
    let mut pre = SyncResult::default();
    let mut stale = Cow::Borrowed(&report.stale_files);
    if config.is_ipod() {
        let moved = migrate_ipod_layout(config, &dest, &mut pre);
        if !moved.is_empty() {
            let scan = report.device_scans.get(&dest);
            stale = Cow::Owned(follow_moved_songs(&moved, &dest, scan, &mut jobs, &stale));
        }
    }
    let held = dest_adopt_held(&jobs, &dest);
    let (ready, deferred): (Vec<String>, Vec<String>) = {
        let (ready, deferred) = partition_stale(&stale, &held);
        (
            ready.into_iter().cloned().collect(),
            deferred.into_iter().cloned().collect(),
        )
    };
    // before anything comes off: what does would count as free and as held
    let music = report.device_scans.get(&dest).map_or(0, |s| s.total_size());
    let podcasts = crate::podcast::sync::Room::of(config, music);
    let mut result = if ready.is_empty() {
        SyncResult::default()
    } else {
        cleanup_stale_files(config, &ready, false, true, progress)
    };
    let mut early = std::mem::take(&mut pre.logs);
    early.append(&mut result.logs);
    result.logs = early;
    for line in crate::podcast::sync::remove(config, podcasts) {
        result.log(line);
    }
    let copies = execute_copies_ordered(config, &jobs, progress);
    result.copied += copies.copied;
    result.skipped += copies.skipped;
    result.failed += copies.failed;
    let copies_failed = copies.failed > 0;
    result.append_log(copies);
    if copies_failed {
        // a song in one of two twins is not there while the other is shown
        for line in &report.twin_warnings {
            result.log(line);
        }
    }
    if !deferred.is_empty() {
        let leftovers = cleanup_stale_files(config, &deferred, false, false, progress);
        result.append_log(leftovers);
    }
    for line in crate::podcast::sync::copy(config, podcasts, progress) {
        result.log(line);
    }
    for line in write_playlist_files(config, plan) {
        result.log(line);
    }
    if config.is_ipod() {
        progress("iPod: syncing likes", 0, 0);
        before_ipod_db(&mut result);
        write_ipod_database(config, &mut result, &stale, progress);
        write_rockwheel_covers(config, &jobs, &mut result, progress);
        clean_ipod_apple_double(config, &mut result);
    }
    refresh_dest_usage(config);
    result
}

/// iPod: copy the library tracks that playlists on the iPod reference but the
/// iPod lacks (after AudioMuse or likes wrote a playlist), then rebuild the
/// iTunesDB. Nothing is removed.
pub fn sync_playlist_tracks(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    if !config.is_ipod() || !config.dest_is_connected() {
        return result;
    }
    if let Some(why) = config.target_refusal() {
        result.failed += 1;
        result.log(why);
        return result;
    }
    migrate_ipod_layout(config, &config.dest_drive(), &mut result);
    let report = build_scan_report(config, ScanOpts::BEFORE_SYNC, progress);
    let Some(plan) = &report.plan else {
        result.failed += 1;
        result.log("Playlists: no plan, tracks not copied");
        return result;
    };
    let jobs: Vec<CopyJob> = build_copy_jobs(config, plan, &report.device_scans)
        .into_iter()
        .filter(|j| plan.playlist_refs.contains(&storage::fold_rel(&j.rel_path)))
        .collect();
    if jobs.is_empty() {
        result.log("Playlists: every track is already on the iPod");
    } else {
        let copies = execute_copies_ordered(config, &jobs, progress);
        let copied = copies.copied;
        result.copied += copied;
        result.failed += copies.failed;
        result.append_log(copies);
        result.log(format!("Playlists: copied {copied} track(s) to the iPod"));
    }
    for line in trim_ipod_playlists(config) {
        result.log(line);
    }
    write_ipod_database(config, &mut result, &[], progress);
    refresh_dest_usage(config);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;
    use crate::likes::{list_scrobble_files, missing_scrobble_message};
    use crate::player::PlayerKind;
    use crate::storage::target::Target;
    use crate::sync::scan::collect_stale_files;
    use std::collections::HashMap;
    use std::fs;

    pub(super) fn sep(parts: &[&str]) -> String {
        parts.join(std::path::MAIN_SEPARATOR_STR)
    }

    pub(super) fn job(rel: &str, op: CopyOp, adopt_from: &str) -> CopyJob {
        CopyJob {
            rel_path: rel.into(),
            adopt_from: adopt_from.into(),
            op,
            ..CopyJob::default()
        }
    }

    #[test]
    fn sync_preview_lists_removals_before_copies() {
        let dest = "MUSIC".to_string();
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![
                FileEntry {
                    rel_path: sep(&["Keep", "old.flac"]),
                    size: 10,
                    mtime: 9.0,
                    content_key: String::new(),
                },
                FileEntry {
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

    #[test]
    fn sync_deletes_before_replace_before_add() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("lib");
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(src.join("Keep")).unwrap();
        fs::create_dir_all(dest.join("Keep")).unwrap();
        fs::create_dir_all(dest.join("Gone")).unwrap();
        fs::write(src.join("Keep").join("old.flac"), b"replaced").unwrap();
        fs::write(src.join("Keep").join("new.flac"), b"added!").unwrap();
        fs::write(dest.join("Keep").join("old.flac"), b"old").unwrap();
        fs::write(dest.join("Gone").join("x.flac"), b"stale").unwrap();

        let dest_s = dest.to_string_lossy().into_owned();
        let src_s = src.to_string_lossy().into_owned();
        let keep_old = sep(&["Keep", "old.flac"]);
        let keep_new = sep(&["Keep", "new.flac"]);
        let gone = sep(&["Gone", "x.flac"]);

        let mut plan = LibraryPlan::default();
        plan.assignments.insert("Keep".into(), dest_s.clone());
        plan.source_files.insert(
            "Keep".into(),
            vec![
                FileEntry {
                    rel_path: keep_old.clone(),
                    size: 8,
                    mtime: 99.0,
                    content_key: String::new(),
                },
                FileEntry {
                    rel_path: keep_new.clone(),
                    size: 6,
                    mtime: 99.0,
                    content_key: String::new(),
                },
            ],
        );
        plan.desired_files.insert(keep_old.clone());
        plan.desired_files.insert(keep_new.clone());

        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(&keep_old), (3, 0.0));
        scan.files.insert(storage::fold_rel(&gone), (5, 0.0));
        scan.artist_files
            .insert("Keep".into(), vec![keep_old.clone()]);
        scan.artist_files.insert("Gone".into(), vec![gone.clone()]);

        let mut report = ScanReport {
            plan: Some(plan),
            stale_files: vec![gone.clone()],
            ..ScanReport::default()
        };
        report.device_scans.insert(dest_s.clone(), scan);

        let mut settings = crate::walkman::SyncSettings {
            source_dir: src_s,
            auto_detect_drives: false,
            active_device: "test".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "test".into(),
            crate::walkman::DeviceProfile {
                name: "test".into(),
                allow_same_volume: true,
                internal_drive: dest_s,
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

        let mut labels = Vec::new();
        let result = sync_library(&config, &report, false, &mut |msg, _, _| {
            if msg.starts_with(['-', '~', '+']) && labels.last().map(String::as_str) != Some(msg) {
                labels.push(msg.to_string());
            }
        });
        assert_eq!(result.failed, 0, "{:?} labels={labels:?}", result.logs);
        let remove_at = labels
            .iter()
            .position(|s| s.starts_with('-'))
            .expect("remove");
        let replace_at = labels
            .iter()
            .position(|s| s.starts_with('~'))
            .expect("replace");
        let add_at = labels.iter().position(|s| s.starts_with('+')).expect("add");
        assert!(remove_at < replace_at && replace_at < add_at, "{labels:?}");
        // the log lists what was seen going by, copies too
        let mut listed = result.logs.clone();
        listed.retain(|l| is_file_line(l));
        assert_eq!(listed, labels);
        assert!(!dest.join("Gone").join("x.flac").exists());
        assert_eq!(
            fs::read(dest.join("Keep").join("old.flac")).unwrap(),
            b"replaced"
        );
        assert_eq!(
            fs::read(dest.join("Keep").join("new.flac")).unwrap(),
            b"added!"
        );
    }

    pub(super) fn test_config(dest: &str, kind: PlayerKind) -> AppConfig {
        let mut settings = crate::walkman::SyncSettings {
            auto_detect_drives: false,
            active_device: "wm".into(),
            ..crate::walkman::SyncSettings::default()
        };
        settings.devices.insert(
            "wm".into(),
            crate::walkman::DeviceProfile {
                name: "WM1A".into(),
                allow_same_volume: true,
                internal_drive: dest.to_string(),
                dest: "internal".into(),
                device_kind: kind,
                ..crate::walkman::DeviceProfile::default()
            },
        );
        AppConfig {
            settings,
            credentials: Credentials::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        }
    }

    /// What a sync would do: (the library files chosen, the files copied, the
    /// files removed), sorted.
    pub(super) fn planned(config: &AppConfig) -> (ScanReport, [Vec<String>; 3]) {
        let report = build_scan_report(config, ScanOpts::BEFORE_SYNC, &mut |_, _, _| {});
        let plan = report.plan.as_ref().expect(&report.blocked);
        let jobs = build_copy_jobs(config, plan, &report.device_scans);
        let mut lists = [
            plan.desired_files.iter().cloned().collect::<Vec<_>>(),
            jobs.iter().map(|j| j.library_rel().to_string()).collect(),
            report.stale_files.clone(),
        ]
        .map(|rels| {
            rels.iter()
                .map(|r| r.replace('\\', "/"))
                .collect::<Vec<_>>()
        });
        lists.iter_mut().for_each(|l| l.sort());
        (report, lists)
    }

    #[test]
    fn plans_agree_whichever_of_two_case_twins_the_share_shows() {
        let share = storage::stand_in::TwinShare::new();
        let player = share.path("player");
        let on_player = |rel: &str| {
            fs::create_dir_all(player.join(rel).parent().unwrap()).unwrap();
            fs::write(player.join(rel), [0u8; 10]).unwrap();
        };
        let mut config = test_config(&player.to_string_lossy(), PlayerKind::Cinder);
        config.settings.source_dir = share.root();
        config.settings.playlist_dir = share.path("none").to_string_lossy().into_owned();
        // a serial of its own: the tests share a catalog
        fs::create_dir_all(&player).unwrap();
        fs::write(player.join(".sony-sync-serial"), "case-twins").unwrap();
        on_player("Mae/Morning/1.flac");
        on_player("Mae/Evening/1.flac");
        on_player("Mae/Evening/cover.jpg");
        on_player("Old/Album/1.flac");
        // indexed while the server had one of the two folders
        share.one_name();
        let (_, before) = planned(&config);
        assert_eq!(
            before[2],
            [
                "Mae/Evening/1.flac",
                "Mae/Evening/cover.jpg",
                "Old/Album/1.flac"
            ]
        );

        share.two_names();
        for shown in ["two", "one", "two"] {
            share.show(shown);
            let (report, [chosen, copied, removed]) = planned(&config);
            assert_eq!(
                chosen,
                [
                    "Mae/Morning/1.flac",
                    "Mae/Morning/2.flac",
                    "Other/Album/1.flac"
                ],
                "{shown}"
            );
            assert_eq!(
                copied,
                ["Mae/Morning/2.flac", "Other/Album/1.flac"],
                "{shown}"
            );
            // the song only the player has may be in the folder not shown
            assert_eq!(removed, ["Old/Album/1.flac"], "{shown}");
            let changes = Changes::of(&config, &report);
            assert_eq!(changes.diff.remove_files(), 1, "{shown}");
            let said = sync_library(&config, &report, true, &mut |_, _, _| {}).logs;
            assert!(
                said.iter().any(|l| l == "  Mae / mae (2 song(s) indexed)"),
                "{said:?}"
            );
            assert!(
                said.iter().any(|l| l.contains("1 file(s) on the player")),
                "{said:?}"
            );
        }

        // not chosen for this player: it goes, as any other song would
        config.settings.excluded_albums = "Mae".into();
        let (_, [chosen, _, removed]) = planned(&config);
        assert_eq!(chosen, ["Other/Album/1.flac"]);
        assert_eq!(removed.len(), 4, "{removed:?}");
        config.settings.excluded_albums.clear();

        // merged on the server
        share.one_name();
        share.show("one");
        assert_eq!(planned(&config).1, before);
    }

    #[test]
    fn keep_existing_removes_nothing_and_never_moves_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("Music");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, PlayerKind::Ipod);
        config.settings.active_profile_mut().keep_existing = true;
        assert!(config.keep_existing());
        let mut plan = LibraryPlan::default();
        plan.assignments.insert("A".into(), dest_s.clone());
        plan.source_files.insert(
            "A".into(),
            vec![FileEntry {
                rel_path: "A/new.flac".into(),
                size: 4,
                mtime: 1.0,
                content_key: "k".into(),
            }],
        );
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel("Old/held.flac"), (4, 1.0));
        scan.content_keys
            .insert(storage::fold_rel("Old/held.flac"), "k".into());
        let mut scans = HashMap::new();
        scans.insert(dest_s.clone(), scan);
        let jobs = build_copy_jobs(&config, &plan, &scans);
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            jobs[0].op,
            CopyOp::Add,
            "copied, not moved from Old/held.flac"
        );
    }

    #[test]
    fn chosen_music_plans_only_the_selection_and_its_playlists() {
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in [
            "Radiohead/OK/1.flac",
            "Radiohead/OK/2.flac",
            "Radiohead/KidA/1.flac",
            "Bjork/Post/1.flac",
            "Other/X/1.flac",
        ] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Road.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Bjork/Post/1.flac").display()),
        )
        .unwrap();
        fs::write(
            lists.join("Gym.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Radiohead/OK/1.flac").display()),
        )
        .unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, PlayerKind::Cinder);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist {
                    artist: "Radiohead".into(),
                },
                Rule::Playlist {
                    playlist: "library".into(),
                    name: "Road".into(),
                    id: String::new(),
                },
            ],
            exclude: vec![Rule::Track {
                track: "Radiohead/OK/2.flac".into(),
                key: String::new(),
            }],
            likes: false,
        };
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();

        let mut chosen: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        chosen.sort();
        assert_eq!(
            chosen,
            [
                "Bjork/Post/1.flac",
                "Radiohead/KidA/1.flac",
                "Radiohead/OK/1.flac"
            ],
            "{:?}",
            result.logs
        );
        assert!(
            plan.assignments.is_empty(),
            "nothing is planned by whole folder"
        );
        assert_eq!(build_copy_jobs(&config, &plan, &HashMap::new()).len(), 3);
        // only the chosen playlist is written
        let mut names: Vec<&String> = plan.playlist.keys().collect();
        names.sort();
        assert_eq!(names, ["Road.m3u8"]);
        assert_eq!(
            plan.why.get("bjork/post/1.flac").map(String::as_str),
            Some("library playlist “Road”")
        );
        assert!(
            result
                .logs
                .iter()
                .any(|l| l.starts_with("Music on this player: chosen")),
            "{:?}",
            result.logs
        );

        // the preview counts the chosen folders as planned, not removed
        let diff = classify_plan_diff(Some(&plan), None, &dest_s, &[], &[], &HashMap::new());
        assert!(diff.removed.is_empty());

        // a default selection is not written to sync.json
        let json = serde_json::to_string(&crate::walkman::DeviceProfile::default()).unwrap();
        assert!(!json.contains("selection"), "{json}");
    }

    #[test]
    fn walkman_keeps_the_fuller_of_a_library_and_navidrome_playlist_with_one_name() {
        use crate::playlists::{Origin, RemoteCache, Source, SourcePlaylist, TEST_CACHE};
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/One/1.flac", "B/Two/2.flac", "C/Three/3.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lib_s = lib.to_string_lossy().into_owned();
        let abs = |rel: &str| lib.join(rel).to_string_lossy().into_owned();
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("road trip.m3u8"),
            format!("#EXTM3U\n{}\n", abs("A/One/1.flac")),
        )
        .unwrap();
        fs::write(
            lists.join("Gym.m3u8"),
            format!(
                "#EXTM3U\n{}\n{}\n",
                abs("A/One/1.flac"),
                abs("B/Two/2.flac")
            ),
        )
        .unwrap();
        let cache_path = tmp.path().join("remote.json");
        TEST_CACHE.with(|c| *c.borrow_mut() = Some(cache_path.clone()));
        let mut cache = RemoteCache {
            library: lib_s.clone(),
            ..RemoteCache::default()
        };
        let list = |name: &str, id: &str, tracks: &[&str]| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            ..SourcePlaylist::default()
        };
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![
                list("Road-Trip", "nd-1", &["A/One/1.flac", "B/Two/2.flac"]),
                list("gym", "nd-2", &["C/Three/3.flac"]),
            ],
        });
        cache.save_to(&cache_path).unwrap();

        let dest = tmp.path().join("WALKMAN").join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let mut config = test_config(&dest.to_string_lossy(), PlayerKind::Cinder);
        config.settings.source_dir = lib_s;
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        let pl = |origin: &str, name: &str, id: &str| Rule::Playlist {
            playlist: origin.into(),
            name: name.into(),
            id: id.into(),
        };
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist { artist: "A".into() },
                Rule::Artist { artist: "B".into() },
                Rule::Artist { artist: "C".into() },
                pl("library", "road trip", ""),
                pl("library", "Gym", ""),
                pl("navidrome", "Road-Trip", "nd-1"),
                pl("navidrome", "gym", "nd-2"),
            ],
            exclude: vec![],
            likes: false,
        };
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        TEST_CACHE.with(|c| *c.borrow_mut() = None);
        let mut library: Vec<&str> = plan.playlist.keys().map(String::as_str).collect();
        library.sort();
        assert_eq!(
            library,
            ["Gym.m3u8"],
            "the library's Gym has more tracks; its road trip has fewer: {:?}",
            result.logs
        );
        let remote: Vec<&str> = plan
            .remote_playlists
            .as_ref()
            .unwrap()
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(remote, ["Road-Trip"], "{:?}", result.logs);
    }

    #[test]
    fn chosen_navidrome_playlist_goes_on_a_walkman_with_its_tracks() {
        use crate::playlists::{Origin, RemoteCache, Source, SourcePlaylist, TEST_CACHE};
        use crate::selection::{Mode, Rule, Selection};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/One/1.flac", "B/Two/2.flac", "C/Three/3.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lib_s = lib.to_string_lossy().into_owned();
        // a Navidrome pull cached two playlists
        let cache_path = tmp.path().join("remote.json");
        TEST_CACHE.with(|c| *c.borrow_mut() = Some(cache_path.clone()));
        let mut cache = RemoteCache {
            library: lib_s.clone(),
            ..RemoteCache::default()
        };
        let list = |name: &str, id: &str, tracks: &[&str]| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            ..SourcePlaylist::default()
        };
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![
                list("Late Night", "nd-1", &["B/Two/2.flac"]),
                list("Gym", "nd-2", &["C/Three/3.flac"]),
            ],
        });
        cache.save_to(&cache_path).unwrap();

        let dest = tmp.path().join("WALKMAN").join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut config = test_config(&dest_s, PlayerKind::Cinder);
        config.settings.source_dir = lib_s;
        config.settings.playlist_dir = tmp.path().join("no-lists").to_string_lossy().into_owned();
        let choose = |config: &mut AppConfig, include: Vec<Rule>| {
            config.settings.active_profile_mut().selection = Selection {
                mode: Mode::Chosen,
                include,
                exclude: vec![],
                likes: false,
            };
        };
        choose(
            &mut config,
            vec![
                Rule::Artist { artist: "A".into() },
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Late Night".into(),
                    id: "nd-1".into(),
                },
            ],
        );
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        let mut chosen: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        chosen.sort();
        assert_eq!(
            chosen,
            ["A/One/1.flac", "B/Two/2.flac"],
            "the playlist brings its track: {:?}",
            result.logs
        );
        let remote = plan.remote_playlists.clone().unwrap();
        assert_eq!(
            remote
                .iter()
                .map(|r| r.file_name.as_str())
                .collect::<Vec<_>>(),
            ["Late Night.m3u8"]
        );

        let (zune, all) = plan.zune_playlists();
        assert!(!all, "no library playlist folder here: remove none");
        assert_eq!(
            zune["Late Night.m3u8"],
            ["B/Two/2.flac"],
            "a Zune gets it too"
        );

        write_playlist_files(&config, &plan);
        assert_eq!(
            fs::read_to_string(dest.join("Late Night.m3u8")).unwrap(),
            "#EXTM3U\nB/Two/2.flac\n"
        );
        let root = tmp.path().join("WALKMAN");
        assert_eq!(
            fs::read_to_string(root.join("cinder_playlists/Late Night.m3u8")).unwrap(),
            "#EXTM3U\n/MUSIC/B/Two/2.flac\n"
        );
        assert!(!dest.join("Gym.m3u8").exists(), "not chosen");

        // choosing the other one instead swaps the files
        choose(
            &mut config,
            vec![
                Rule::Artist { artist: "A".into() },
                Rule::Playlist {
                    playlist: "navidrome".into(),
                    name: "Gym".into(),
                    id: "nd-2".into(),
                },
            ],
        );
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        write_playlist_files(&config, &plan);
        assert!(dest.join("Gym.m3u8").is_file());
        assert!(
            !dest.join("Late Night.m3u8").exists()
                && !root.join("cinder_playlists/Late Night.m3u8").exists()
        );
        TEST_CACHE.with(|c| *c.borrow_mut() = None);
    }

    #[test]
    fn liked_songs_on_an_ipod_bring_no_tracks() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/X/1.flac", "B/Y/2.flac"] {
            let p = lib.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"fLaC").unwrap();
        }
        let ipod = tmp.path().join("ipod");
        crate::ipod::tests::fixture_ipod(&ipod, "000A27001234ABCD");
        let music = ipod.join("iPod_Control/Music");
        fs::create_dir_all(&music).unwrap();
        let short = crate::ipod::short_path;
        fs::write(
            music.join("Liked Songs.m3u8"),
            format!(
                "#EXTM3U\n{}\n{}\n",
                short("A/X/1.flac"),
                short("B/Y/2.flac")
            ),
        )
        .unwrap();
        let mut config = test_config(&music.to_string_lossy(), PlayerKind::Ipod);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = String::new();
        // only chosen music, and nothing chosen (just podcasts, say)
        config.settings.active_profile_mut().selection.mode = crate::selection::Mode::Chosen;
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let planned = |config: &AppConfig| {
            let mut r = SyncResult::default();
            build_library_plan(config, &mut r, &HashMap::new(), &cat, None).unwrap()
        };
        let plan = planned(&config);
        assert!(plan.desired_files.is_empty(), "{:?}", plan.desired_files);
        assert!(build_copy_jobs(&config, &plan, &HashMap::new()).is_empty());

        // a liked song this app copied earlier is no longer kept for the list
        let mut scan = DeviceScan::default();
        scan.files
            .insert(storage::fold_rel(&short("B/Y/2.flac")), (4, 1.0));
        let mut stale = Vec::new();
        collect_stale_files(&plan, &scan, &|_| true, &mut stale, &mut |_, _, _| {});
        assert_eq!(stale, [storage::fold_rel(&short("B/Y/2.flac"))]);

        // choosing one of them brings that one
        config.settings.active_profile_mut().selection.include =
            vec![crate::selection::Rule::Artist { artist: "A".into() }];
        let plan = planned(&config);
        // on Windows a walked path can mix the two separators
        let desired: Vec<String> = plan
            .desired_files
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        assert_eq!(desired, ["A/X/1.flac"]);
    }

    #[test]
    fn ipod_playlists_pull_in_their_tracks_and_live_in_playlists_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in [
            "Keep/A/1.flac",
            "Skip/B/2.flac",
            "Skip/B/3.flac",
            "Skip/B/4.flac",
        ] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), b"fLaC").unwrap();
        }
        let lists = tmp.path().join("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Mix.m3u8"),
            format!("#EXTM3U\n{}\n", lib.join("Skip/B/2.flac").display()),
        )
        .unwrap();
        let ipod = tmp.path().join("ipod");
        crate::ipod::tests::fixture_ipod(&ipod, "000A27001234ABCD");
        let music = ipod.join("iPod_Control/Music");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(ipod.join("Playlists")).unwrap();
        // a Rockbox-era playlist from another tool, still naming /Music
        fs::write(
            ipod.join("Playlists/Nav.m3u8"),
            "#EXTM3U\r\n/Music/Skip/B/3.flac\r\n",
        )
        .unwrap();

        let dest = music.to_string_lossy().into_owned();
        let mut config = test_config(&dest, PlayerKind::Ipod);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        config.settings.excluded_albums = "Skip".into();
        // playlists sync only when chosen
        config.settings.active_profile_mut().selection.include =
            vec![crate::selection::Rule::Playlist {
                playlist: "library".into(),
                name: "Mix.m3u8".into(),
                id: String::new(),
            }];
        let cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut result = SyncResult::default();
        let plan = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();

        let mut extra: Vec<String> = plan
            .extra_files
            .iter()
            .map(|e| e.rel_path.replace('\\', "/"))
            .collect();
        extra.sort();
        // with a rule saved the selection plans the whole library too
        assert_eq!(
            extra,
            ["Keep/A/1.flac", "Skip/B/2.flac", "Skip/B/3.flac"],
            "{:?}",
            result.logs
        );
        assert!(!plan.desired_files.iter().any(|d| d.ends_with("4.flac")));
        let jobs = build_copy_jobs(&config, &plan, &HashMap::new());
        assert_eq!(jobs.len(), 3, "Keep/A/1 plus both playlist tracks");

        // the iPod's playlists are written by the central planner
        write_playlist_files(&config, &plan);
        assert!(
            !ipod.join("Playlists/Mix.m3u8").exists(),
            "write_playlist_files leaves the iPod to crate::playlists"
        );
        let index = crate::likes::LibraryIndex::from_entries(&config.source_dir(), Vec::new());
        let source =
            crate::playlists::library_source(&config.playlist_dir(), &config.source_dir(), &index)
                .unwrap();
        let lists_plan = crate::playlists::plan_ipod(&ipod, "iPod_Control/Music", vec![source]);
        crate::playlists::apply(&Target::ipod(&ipod), &lists_plan).unwrap();
        // tracks are stored under short Fnn/ names, and playlists name those
        let short2 = crate::ipod::short_path("Skip/B/2.flac");
        let short3 = crate::ipod::short_path("Skip/B/3.flac");
        assert!(
            jobs.iter()
                .all(|j| crate::ipod::is_short_layout(&j.rel_path)),
            "{jobs:?}"
        );
        assert!(jobs
            .iter()
            .any(|j| j.rel_path == short2 && j.library_rel() == "Skip/B/2.flac"));
        let mix = fs::read_to_string(ipod.join("Playlists/Mix.m3u8")).unwrap();
        assert!(
            mix.contains(&format!("/iPod_Control/Music/{short2}")),
            "{mix}"
        );
        assert!(!music.join("Mix.m3u8").exists());

        // once the track is copied, the old /Music line is pointed at it
        fs::create_dir_all(music.join(&short3).parent().unwrap()).unwrap();
        fs::write(music.join(&short3), b"fLaC").unwrap();
        assert_eq!(
            fix_ipod_playlist_paths(&Target::ipod(&ipod), "iPod_Control/Music"),
            1
        );
        assert_eq!(
            fs::read_to_string(ipod.join("Playlists/Nav.m3u8")).unwrap(),
            format!("#EXTM3U\r\n/iPod_Control/Music/{short3}\r\n")
        );
        assert_eq!(
            fix_ipod_playlist_paths(&Target::ipod(&ipod), "iPod_Control/Music"),
            0
        );
        // a playlist naming a short path resolves back to the library file
        let mut result = SyncResult::default();
        let again = build_library_plan(&config, &mut result, &HashMap::new(), &cat, None).unwrap();
        assert!(again.playlist_refs.contains(&storage::fold_rel(&short3)));

        // a device file only a playlist names is not stale
        let mut scan = DeviceScan::default();
        for rel in [short3.as_str(), "Other/x.flac"] {
            scan.files.insert(storage::fold_rel(rel), (4, 1.0));
        }
        let mut plan = again;
        plan.desired_files.remove("Skip/B/3.flac");
        let mut stale = Vec::new();
        collect_stale_files(&plan, &scan, &|_| false, &mut stale, &mut |_, _, _| {});
        assert_eq!(stale, ["other/x.flac"]);
        // once it is no longer wanted, a short-named file this app copied is
        // swept; one it did not copy (Finder's) is kept
        plan.playlist_refs.clear();
        let finder = "F07/ABCD.mp3";
        scan.files.insert(storage::fold_rel(finder), (4, 1.0));
        let mut stale = Vec::new();
        let ours = storage::fold_rel(&short3);
        collect_stale_files(&plan, &scan, &|f| f == ours, &mut stale, &mut |_, _, _| {});
        stale.sort();
        let mut want = vec!["other/x.flac".to_string(), storage::fold_rel(&short3)];
        want.sort();
        assert_eq!(stale, want);
    }

    #[test]
    fn ipod_scrobbler_log_at_volume_root_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("iPod_Control/Music")).unwrap();
        let config = test_config(&root.join("Music").to_string_lossy(), PlayerKind::Ipod);
        assert!(list_scrobble_files(&config).is_empty());
        assert!(missing_scrobble_message(&config).contains("Playback Log"));

        std::fs::write(
            root.join(".scrobbler.log"),
            "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/RepriseOS\n\
             Queen\tOpera\tNight\t1\t200\tL\t1700000000\n\
             Queen\tOpera\tSkip\t2\t200\tS\t1700000300\n",
        )
        .unwrap();
        let files = list_scrobble_files(&config);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(
            std::path::Path::new(&files[0].path),
            root.join(".scrobbler.log")
        );
        assert_eq!(files[0].pending, 1);
    }
}
