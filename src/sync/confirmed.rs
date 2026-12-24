//! What runs once a preview was said yes to. The library, the player and the
//! playlists may have changed since, so each looks again first, and removes
//! nothing that the preview did not show.

use std::collections::HashSet;

use super::{
    build_copy_jobs, build_scan_report, cleanup_stale, library_problem, sync_library,
    sync_library_with, sync_playlist_tracks, unconfirmed_removals, AppConfig, CopyJob, ScanOpts,
    ScanReport, SyncResult,
};
use crate::likes;
use crate::playlists::{self, IpodPlan};
use crate::podcast;
use crate::util::format::plural;
use crate::util::ProgressFn;

/// How it went.
pub enum Outcome {
    /// It ran to its end; `logs` say what was done and what failed.
    Done(Vec<String>),
    /// It could not start: why. Nothing was changed.
    Stopped(String),
    NotAsShown(NotAsShown),
}

/// More would be removed now than was shown. No music was changed: these are
/// the new preview and the scan behind it.
pub struct NotAsShown(pub Vec<String>, pub Box<ScanReport>);

/// Looks for the player again, and at everything on it and in the library.
pub fn scan(config: &mut AppConfig, progress: ProgressFn) -> ScanReport {
    progress("Detecting Walkman...", 0, 0);
    let _ = config.refresh_drives();
    build_scan_report(config, ScanOpts::BEFORE_SYNC, progress)
}

/// A whole sync: playlists, podcasts, music, likes. `shown` are the removals
/// the preview had (folded paths), and `held` the bytes of music on the player.
/// `about_to_copy` is told the files, before the first is copied.
pub fn sync(
    config: &mut AppConfig,
    shown: &HashSet<String>,
    held: u64,
    about_to_copy: &mut dyn FnMut(&[CopyJob]),
    progress: ProgressFn,
) -> Outcome {
    let _ = config.refresh_drives();
    if let Some(why) = library_problem(config).or_else(|| config.target_refusal()) {
        return Outcome::Stopped(why);
    }
    // iPod playlists first (library, plus Navidrome / AudioMuse when switched
    // on in Settings), so their tracks join the plan
    let mut logs = playlists::sync_step(config, &mut |msg: &str| progress(msg, 0, 0));
    // episodes next: the music is planned around their size
    podcast::sync::prepare(config, held, &mut logs, progress);
    let report = scan(config, progress);
    let extra = unconfirmed_removals(&report, shown);
    if !extra.is_empty() {
        let mut said = not_as_shown(&extra);
        said.extend(logs);
        said.extend(sync_library(config, &report, true, progress).logs);
        return Outcome::NotAsShown(NotAsShown(said, Box::new(report)));
    }
    if let Some(plan) = &report.plan {
        about_to_copy(&build_copy_jobs(config, plan, &report.device_scans));
    }
    let with_likes = config.settings.sync_steps.likes;
    let mut likes_step = |result: &mut SyncResult| sync_likes(with_likes, result);
    let result = sync_library_with(config, &report, false, &mut likes_step, progress);
    logs.extend(result.logs);
    Outcome::Done(logs)
}

fn sync_likes(on: bool, result: &mut SyncResult) {
    if !on {
        result.log("Likes: switched off in Settings");
        return;
    }
    let mut session = likes::Session::new();
    session.refresh(&mut |_| {});
    let applied = session.apply(false, &mut |_| {});
    result.log("Likes:");
    for line in applied.logs {
        result.log(format!("  {line}"));
    }
}

/// Removes the files that the plan no longer has.
pub fn cleanup(
    config: &mut AppConfig,
    shown: &HashSet<String>,
    progress: ProgressFn,
) -> Result<Vec<String>, NotAsShown> {
    let report = scan(config, progress);
    let extra = unconfirmed_removals(&report, shown);
    if !extra.is_empty() {
        let mut said = not_as_shown(&extra);
        said.extend(cleanup_stale(config, &report, true, progress).logs);
        return Err(NotAsShown(said, Box::new(report)));
    }
    Ok(cleanup_stale(config, &report, false, progress).logs)
}

/// Writes a previewed iPod playlist plan, then copies the tracks that the iPod
/// lacks and lists the playlists in its iTunesDB.
pub fn write_playlists(
    config: &mut AppConfig,
    plan: &IpodPlan,
    progress: ProgressFn,
) -> Result<Vec<String>, String> {
    let _ = config.refresh_drives();
    let folder = plan.root.join(&plan.dir);
    let refused = config
        .target_refusal()
        .or_else(|| config.refusal_for(&folder.to_string_lossy()));
    if let Some(why) = refused {
        return Err(why);
    }
    let (written, removed) = playlists::apply(plan)?;
    let mut logs = vec![format!(
        "{} written, {} unchanged, {removed} removed",
        plural(written, "playlist file"),
        plan.write.len() - written
    )];
    logs.extend(sync_playlist_tracks(config, progress).logs);
    Ok(logs)
}

fn not_as_shown(extra: &[String]) -> Vec<String> {
    vec![
        format!(
            "Stopped: {} you were not shown would be removed too, such as {}.",
            plural(extra.len(), "file"),
            extra[0]
        ),
        "The library, playlists or player changed since the preview. No music was changed; this is the new preview:".into(),
        String::new(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::storage;
    use crate::sync::tests::test_config;
    use std::fs;
    use std::path::Path;

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, [0u8; 10]).unwrap();
    }

    /// A library with one song, and a player with another that is in no plan.
    fn library_and_player(root: &Path, serial: &str) -> AppConfig {
        let player = root.join("player");
        write(&root.join("library/New/Album/1.flac"));
        write(&player.join("Old/Album/1.flac"));
        // a serial of its own: the tests share a catalog
        fs::write(player.join(".sony-sync-serial"), serial).unwrap();
        let mut config = test_config(&player.to_string_lossy(), PlayerKind::Cinder);
        config.settings.source_dir = root.join("library").to_string_lossy().into_owned();
        config.settings.playlist_dir = root.join("none").to_string_lossy().into_owned();
        config
    }

    fn old_song() -> HashSet<String> {
        let rel: Vec<&str> = vec!["Old", "Album", "1.flac"];
        HashSet::from([storage::fold_rel(&rel.join(std::path::MAIN_SEPARATOR_STR))])
    }

    #[test]
    fn a_sync_removes_only_what_the_preview_showed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = library_and_player(tmp.path(), "confirmed-sync");
        let (old, new) = (
            tmp.path().join("player/Old/Album/1.flac"),
            tmp.path().join("player/New/Album/1.flac"),
        );
        let mut copies = 0;
        let mut run = |shown: &HashSet<String>| {
            let mut count = |jobs: &[CopyJob]| copies += jobs.len();
            sync(&mut config, shown, 0, &mut count, &mut |_, _, _| {})
        };
        let Outcome::NotAsShown(NotAsShown(logs, report)) = run(&HashSet::new()) else {
            panic!("a removal nobody was shown")
        };
        assert!(logs[0].contains("1 file you were not shown"), "{logs:?}");
        assert_eq!(report.stale_files.len(), 1);
        assert!(old.exists() && !new.exists(), "nothing is changed");

        let Outcome::Done(logs) = run(&old_song()) else {
            panic!("it was shown")
        };
        assert!(!old.exists() && new.exists(), "{logs:?}");
        assert_eq!(copies, 1, "told before the copy, and only then");
    }

    #[test]
    fn a_cleanup_removes_only_what_the_preview_showed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = library_and_player(tmp.path(), "confirmed-cleanup");
        let old = tmp.path().join("player/Old/Album/1.flac");
        assert!(cleanup(&mut config, &HashSet::new(), &mut |_, _, _| {}).is_err());
        assert!(old.exists());
        assert!(cleanup(&mut config, &old_song(), &mut |_, _, _| {}).is_ok());
        assert!(!old.exists());
        assert!(!tmp.path().join("player/New").exists(), "it copies nothing");
    }

    #[test]
    fn without_its_library_a_sync_stops() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = library_and_player(tmp.path(), "confirmed-away");
        fs::remove_dir_all(tmp.path().join("library")).unwrap();
        let copy = &mut |_: &[CopyJob]| panic!("nothing to copy");
        let done = sync(&mut config, &old_song(), 0, copy, &mut |_, _, _| {});
        assert!(matches!(done, Outcome::Stopped(why) if why.contains("not there")));
        assert!(tmp.path().join("player/Old/Album/1.flac").exists());
    }
}
