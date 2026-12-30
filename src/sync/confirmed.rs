//! A preview of a sync, and what runs once a preview was said yes to. The
//! library and the player may have changed since, so each looks again first, and
//! removes nothing that the preview did not show.

use std::collections::HashSet;

use super::{
    build_copy_jobs, build_scan_report_with, cleanup_stale, library_problem, sync_library,
    sync_library_with, sync_playlist_tracks, unconfirmed_removals, AppConfig, CopyJob, ScanOpts,
    ScanReport, SyncResult,
};
use crate::likes;
use crate::playlists::{self, IpodPlan, SyncPlaylists};
use crate::podcast;
use crate::util::format::plural;
use crate::util::ProgressFn;

/// How it went.
pub enum Outcome {
    /// It ran to its end; `logs` say what was done and what failed.
    Done(Vec<String>),
    /// The player refused it at the start or went away: the last lines of `logs`
    /// say so, and what was done stays.
    CutOff(Vec<String>),
    /// It could not start: why. Nothing was changed.
    Stopped(String),
    NotAsShown(NotAsShown),
}

/// More would be removed now than was shown. No music was changed.
pub struct NotAsShown {
    /// How many files, and one of them.
    pub why: String,
    /// The new preview.
    pub preview: Box<Preview>,
}

/// What a sync or a cleanup would do.
pub struct Preview {
    pub logs: Vec<String>,
    /// The scan behind it.
    pub report: ScanReport,
    /// The playlists the sync puts on an iPod first.
    pub playlists: Option<SyncPlaylists>,
}

/// Looks for the player again, and at everything on it and in the library.
pub fn scan(config: &mut AppConfig, progress: ProgressFn) -> ScanReport {
    scan_with(config, None, progress)
}

fn scan_with(
    config: &mut AppConfig,
    playlists: Option<&SyncPlaylists>,
    progress: ProgressFn,
) -> ScanReport {
    progress("Detecting Walkman...", 0, 0);
    let _ = config.refresh_drives();
    let playlists = playlists.map(|p| &p.plan);
    build_scan_report_with(config, playlists, ScanOpts::BEFORE_SYNC, progress)
}

/// What [`sync`] would do. Reads the playlists first, as the music is planned
/// around them. `held` is the bytes of music on the player.
pub fn preview(config: &mut AppConfig, held: u64, progress: ProgressFn) -> Preview {
    let _ = config.refresh_drives();
    let planned = playlists::plan_sync(config, &mut |msg: &str| progress(msg, 0, 0));
    let podcasts = podcast::sync::preview(config, held, progress);
    let report = scan_with(config, planned.as_ref().ok(), progress);
    let mut logs = sync_library(config, &report, true, progress).logs;
    logs.extend(match &planned {
        Ok(playlists) => playlists.preview(),
        Err(why) => why.clone(),
    });
    // episodes are copied after the music
    logs.extend(podcasts);
    Preview {
        logs,
        report,
        playlists: planned.ok(),
    }
}

/// A whole sync: playlists, podcasts, music, likes. `shown` are the removals
/// the preview had (folded paths), `planned` its playlists, and `held` the
/// bytes of music on the player.
/// `about_to_copy` is told the files, before the first is copied.
pub fn sync(
    config: &mut AppConfig,
    shown: &HashSet<String>,
    planned: Option<SyncPlaylists>,
    held: u64,
    about_to_copy: &mut dyn FnMut(&[CopyJob]),
    progress: ProgressFn,
) -> Outcome {
    let _ = config.refresh_drives();
    if let Some(why) = library_problem(config).or_else(|| config.target_refusal()) {
        return Outcome::Stopped(why);
    }
    // answered while the songs are copied
    let with_likes = config.settings.sync_steps.likes;
    let mut loves = with_likes.then(likes::AskedLoves::ask).flatten();
    // iPod playlists first (library, plus Navidrome / AudioMuse when switched
    // on in Settings), so their tracks join the plan
    let planned = match planned.filter(|p| p.are_for(config)) {
        Some(shown) => Ok(shown),
        None => playlists::plan_sync(config, &mut |msg: &str| progress(msg, 0, 0)),
    };
    let mut logs = match &planned {
        Ok(playlists) => playlists.write(config),
        Err(why) => why.clone(),
    };
    // episodes next: the music is planned around their size
    podcast::sync::prepare(config, held, &mut logs, progress);
    let report = scan(config, progress);
    let extra = unconfirmed_removals(&report, shown);
    if !extra.is_empty() {
        logs.extend(sync_library(config, &report, true, progress).logs);
        return Outcome::NotAsShown(not_as_shown(&extra, logs, report, planned.ok()));
    }
    if let Some(plan) = &report.plan {
        about_to_copy(&build_copy_jobs(config, plan, &report.device_scans));
    }
    let config = &*config;
    let mut likes_step = |result: &mut SyncResult| {
        sync_likes(config, loves.take(), result);
    };
    let result = sync_library_with(config, &report, false, &mut likes_step, progress);
    logs.extend(result.logs);
    match result.stopped {
        true => Outcome::CutOff(logs),
        false => Outcome::Done(logs),
    }
}

fn sync_likes(config: &AppConfig, loves: Option<likes::AskedLoves>, result: &mut SyncResult) {
    if !config.settings.sync_steps.likes {
        result.log("Likes: switched off in Settings");
        return;
    }
    let mut session = likes::Session::with_loves(config, loves);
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
) -> Result<SyncResult, NotAsShown> {
    let report = scan(config, progress);
    let extra = unconfirmed_removals(&report, shown);
    if !extra.is_empty() {
        let logs = cleanup_stale(config, &report, true, progress).logs;
        return Err(not_as_shown(&extra, logs, report, None));
    }
    Ok(cleanup_stale(config, &report, false, progress))
}

/// Writes a previewed iPod playlist plan, then copies the tracks that the iPod
/// lacks and lists the playlists in its iTunesDB.
pub fn write_playlists(
    config: &mut AppConfig,
    plan: &IpodPlan,
    progress: ProgressFn,
) -> Result<Vec<String>, String> {
    let _ = config.refresh_drives();
    // nowhere to copy the tracks to, then no playlists of them either
    config.checked_target()?;
    let on = config.checked(&plan.folder().to_string_lossy())?;
    let (written, removed) = playlists::apply(&on, plan)?;
    let mut logs = vec![format!(
        "{} written, {} unchanged, {removed} removed",
        plural(written, "playlist file"),
        plan.write.len() - written
    )];
    logs.extend(sync_playlist_tracks(config, progress).logs);
    Ok(logs)
}

fn not_as_shown(
    extra: &[String],
    logs: Vec<String>,
    report: ScanReport,
    playlists: Option<SyncPlaylists>,
) -> NotAsShown {
    let why = format!(
        "Stopped: {} you were not shown would be removed too, such as {}.",
        plural(extra.len(), "file"),
        extra[0]
    );
    let mut said = vec![
        why.clone(),
        "The library, playlists or player changed since the preview. No music was changed; this is the new preview:".into(),
        String::new(),
    ];
    said.extend(logs);
    NotAsShown {
        why,
        preview: Box::new(Preview {
            logs: said,
            report,
            playlists,
        }),
    }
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
            sync(&mut config, shown, None, 0, &mut count, &mut |_, _, _| {})
        };
        let Outcome::NotAsShown(now) = run(&HashSet::new()) else {
            panic!("a removal nobody was shown")
        };
        assert!(now.why.contains("1 file you were not shown"), "{}", now.why);
        assert_eq!(now.preview.logs[0], now.why);
        assert_eq!(now.preview.report.stale_files.len(), 1);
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
        let done = sync(&mut config, &old_song(), None, 0, copy, &mut |_, _, _| {});
        assert!(matches!(done, Outcome::Stopped(why) if why.contains("not there")));
        assert!(tmp.path().join("player/Old/Album/1.flac").exists());
    }
}
