//! What a sync of a Walkman over Wi-Fi does besides the steps of any other: a
//! session on the player around them, its playlists, and the player's own look
//! for the new songs at the end.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::time::{Duration, Instant};

use super::config::AppConfig;
use super::jobs::dest_relative;
use super::plan::{CopyJob, CopyOp, LibraryPlan};
use super::result::SyncResult;
use crate::likes::{ApplyResult, Session};
use crate::manifest::Manifest;
use crate::musicos::player::{self, Finished, Syncing, Totals};
use crate::playlists::{self, Origin};
use crate::storage::{self, target::Target};
use crate::util::ProgressFn;

/// Files that are copied over Wi-Fi before the record of them is saved: a sync that is cut off then knows most of what it did.
pub(super) const SAVE_EVERY: usize = 10;

/// How often the player is asked how its look for new songs is doing, and for
/// how long. A look at 25,000 songs takes minutes, and goes on without the app.
const POLL: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 2000 });
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 180 });
/// How long a look may take that began before the session ended, as it does when
/// the player was just unplugged. The new songs need another one after it, which
/// it only starts when asked then: giving up sooner leaves them out.
const PATIENCE_BEFORE: Duration = Duration::from_secs(if cfg!(test) { 4 } else { 900 });
/// It refuses to look during another look, and at times for no reason it gives.
const TIMES_ASKED: u32 = 5;
/// A look starts a moment after it was asked for.
const IDLE: u32 = 3;

/// Whether the active player is reached over Wi-Fi.
pub(super) fn is_over_wifi(config: &AppConfig) -> bool {
    config.settings.wifi_route().is_some()
}

/// While this is there, quitting the app ends the sync first.
fn syncing(config: &AppConfig) -> Option<Syncing> {
    let route = config.settings.wifi_route()?;
    Some(Syncing::with(&route.serial))
}

/// Whether a sync may take its next step: not when the user ends it.
pub(super) fn goes_on(config: &AppConfig) -> bool {
    let route = config.settings.wifi_route();
    route.is_none_or(|r| player::goes_on(&r.serial))
}

/// What a sync will upload: the files, and the record of them each time it is
/// saved, which the player counts too. The few playlists are left out. `None`
/// when no file is sent.
pub(super) fn totals(config: &AppConfig, jobs: &[CopyJob], removes: bool) -> Option<Totals> {
    if !is_over_wifi(config) {
        return None;
    }
    let dest = config.dest_drive();
    // a file is moved on its own storage only
    let moved = |job: &CopyJob| dest_relative(&job.adopt_from, &dest).is_some();
    if jobs.iter().all(moved) {
        return None;
    }
    let record = storage::read_text(&Manifest::path_for(&dest));
    let mut record = record.map_or(0, |text| text.len() as u64);
    let mut totals = Totals { files: 0, bytes: 0 };
    let mut add = |bytes| {
        totals.files += 1;
        totals.bytes += bytes;
    };
    if removes {
        add(record);
    }
    for (index, job) in jobs.iter().enumerate() {
        if index > 0 && index % SAVE_EVERY == 0 {
            add(record);
        }
        if !moved(job) {
            add(job.transfer_bytes);
        }
        if job.op == CopyOp::Add {
            // its line: the sizes and the time take about 40
            record += (job.rel_path.len() + job.content_key.len() + 40) as u64;
        }
    }
    add(record);
    Some(totals)
}

/// Runs the steps that change the player in a session, if it is on Wi-Fi.
pub(super) fn in_session(
    config: &AppConfig,
    totals: Option<Totals>,
    progress: ProgressFn,
    steps: &mut dyn FnMut(ProgressFn) -> SyncResult,
) -> SyncResult {
    let _syncing = syncing(config);
    let (mut result, ended) = session(config, totals, progress, steps);
    if let Some((on, looking)) = ended {
        if let Some(line) = wait_for_songs(config, &on, looking, progress) {
            result.log(line);
        }
    }
    result
}

/// Applies the likes that `session` read, in a session on the player if it is on
/// Wi-Fi. The player's look for new songs goes on by itself: there are none.
pub fn apply_likes(
    config: &AppConfig,
    likes: &mut Session,
    progress: ProgressFn,
) -> (ApplyResult, Vec<String>) {
    let _syncing = syncing(config);
    let mut applied = ApplyResult::default();
    let (result, _) = session(config, None, progress, &mut |progress| {
        applied = likes.apply(false, &mut |msg| progress(msg, 0, 0));
        SyncResult::default()
    });
    (applied, result.logs)
}

/// The steps in a session; with where it was and whether the player looks for
/// new songs, when something was changed.
fn session(
    config: &AppConfig,
    totals: Option<Totals>,
    progress: ProgressFn,
    steps: &mut dyn FnMut(ProgressFn) -> SyncResult,
) -> (SyncResult, Option<(Target, bool)>) {
    if !is_over_wifi(config) {
        return (steps(progress), None);
    }
    progress("Walkman: opening a sync over Wi-Fi", 0, 0);
    let begun = config.checked_target().and_then(|on| {
        let begun = player::begin(&on, totals);
        begun.map(|()| on).map_err(|e| format!("Over Wi-Fi: {e}."))
    });
    let on = match begun {
        Ok(on) => on,
        Err(why) => {
            let mut result = SyncResult {
                failed: 1,
                stopped: true,
                ..SyncResult::default()
            };
            result.log(why);
            result.log("Nothing was changed.");
            return (result, None);
        }
    };
    let mut result = steps(progress);
    let finished = player::finish(&on);
    let route = config.settings.wifi_route();
    let stopped = route.is_some_and(|r| player::was_stopped(&r.serial));
    if stopped && !matches!(finished, Finished::Lost(_)) {
        result.stopped = true;
        result.log(match finished {
            Finished::Unchanged => "Stopped, as you asked. Nothing was changed.",
            _ => "Stopped, as you asked. What was done before that stays; preview and sync again for the rest.",
        });
    }
    match finished {
        Finished::Unchanged => {}
        Finished::Changed { looking } => return (result, Some((on, looking))),
        Finished::Lost(why) => {
            result.failed = result.failed.max(1);
            result.stopped = true;
            result.log(format!(
                "Stopped: {why}. What was done before that stays; preview and sync again for the rest."
            ));
        }
    }
    (result, None)
}

/// Waits until the player has looked for the new songs, or until that takes too
/// long. Gives what the user should know of it.
fn wait_for_songs(
    config: &AppConfig,
    on: &Target,
    looking: bool,
    progress: ProgressFn,
) -> Option<String> {
    let mut began = Instant::now();
    let (mut looking, mut asked, mut idle) = (looking, 0, 0);
    let look = loop {
        let look = match player::look(on) {
            Ok(look) => look,
            Err(t) => {
                return Some(format!(
                "The files are on the Walkman. Whether it found the new songs is not known: {t}."
            ))
            }
        };
        if !goes_on(config) {
            let looks = looking || player::ask_to_look(on).is_ok();
            return Some(
                match looks {
                    true => "The Walkman looks for the new songs by itself.",
                    false => "The Walkman is busy with an earlier scan, which may miss the new songs. When that is done, start a library scan on it.",
                }
                .into(),
            );
        }
        let shown = match look.running && !looking {
            true => "The Walkman ends an earlier scan, then looks for the new songs",
            false => "The Walkman looks for the new songs",
        };
        match look.running {
            true => progress(shown, look.done, look.total),
            false => progress(shown, 0, 0),
        }
        if looking && began.elapsed() >= PATIENCE {
            return Some(
                "The Walkman is still looking for the new songs. That goes on by itself.".into(),
            );
        }
        if !looking && began.elapsed() >= PATIENCE_BEFORE {
            return Some("The files are on the Walkman, but it is still busy with an earlier scan, which may miss the new songs. When that is done, start a library scan on it.".into());
        }
        if look.running {
            idle = IDLE;
        } else if looking {
            idle += 1;
            if idle > IDLE {
                break look;
            }
        } else if asked == TIMES_ASKED {
            return Some("The files are on the Walkman, but it did not look for the new songs. Restart it, or start a library scan on it.".into());
        } else {
            // one that ran before now may have passed them already
            (asked, idle) = (asked + 1, 0);
            looking = player::ask_to_look(on).is_ok();
            began = Instant::now();
        }
        std::thread::sleep(POLL);
    };
    let songs = player::songs(on) as u64;
    // it leaves out a few files that it cannot play
    (look.songs * 50 < songs * 49).then(|| {
        format!(
            "The Walkman's library shows {} of the {songs} songs on it. The files are all there: musicOS does not find or show the rest.",
            look.songs
        )
    })
}

/// In the music folder, with the record of the songs: what is above it cannot be
/// reached over Wi-Fi. It goes with the card, whichever computer syncs it.
pub const PLAYLIST_RECORD: &str = ".walkman-sync-playlists.json";

struct Wanted {
    file: String,
    origin: Origin,
    body: String,
}

/// Writes the playlists for musicOS: it reads `.m3u` files, whatever kind of
/// Walkman the profile says this is, with paths from their own folder. Files
/// that others put there stay.
pub(super) fn write_playlists(on: &Target, plan: &LibraryPlan) -> Vec<String> {
    let folder = on.folder();
    let record = storage::join(folder, &[PLAYLIST_RECORD]);
    let before = match storage::read_text(&record) {
        Ok(text) => playlists::WifiRecord::from_text(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => playlists::WifiRecord::default(),
        // without it, one no longer chosen would stay for good
        Err(e) => return vec![format!("Playlists: left as they are: {e}")],
    };
    let (before, dropped) = (before.owned, before.dropped);
    let mut logs = Vec::new();
    let mut wanted = wanted(folder, plan);
    let there: Vec<String> = player::walked(folder)
        .iter()
        .filter(|f| !f.rel.contains('/'))
        .map(|f| f.rel.clone())
        .collect();
    let named = |file: &str| there.iter().find(|t| same(t, file)).cloned();
    let read = |file: &str| storage::read_text(&storage::join(folder, &[file])).ok();
    let mut unchanged = HashSet::new();
    wanted.retain(|w| {
        let Some(file) = named(&w.file) else {
            return true;
        };
        if read(&file).as_deref() == Some(w.body.as_str()) {
            unchanged.insert(w.file.clone());
            return true;
        }
        // as by cable: a playlist of the library replaces one of its name
        let ours = w.origin == Origin::Library || before.keys().any(|f| same(f, &w.file));
        if !ours {
            logs.push(format!(
                "  {}: skipped, another playlist of that name is on the Walkman",
                w.file
            ));
        }
        ours
    });
    let read_now = |origin: Origin| match origin {
        Origin::Library => plan.library_playlists_read,
        Origin::Navidrome => plan.remote_playlists.is_some(),
        // these are put on by cable
        Origin::AudioMuse => false,
    };
    let is_wanted = |file: &str| wanted.iter().any(|w| same(&w.file, file));
    let (gone, kept): (Vec<_>, Vec<_>) = before
        .iter()
        .filter(|(file, _)| !is_wanted(file))
        .partition(|(_, origin)| read_now(**origin));
    let mut owned: BTreeMap<String, Origin> =
        kept.into_iter().map(|(f, o)| (f.clone(), *o)).collect();
    owned.extend(wanted.iter().map(|w| (w.file.clone(), w.origin)));

    // The record first, with those that go too: a file that is written and not
    // in it would be taken for somebody else's.
    let mut saved = before.clone();
    let mut save = |now: &BTreeMap<String, Origin>| -> io::Result<()> {
        if *now != saved {
            let mut dropped = dropped.clone();
            dropped.extend(before.keys().cloned());
            dropped.retain(|file| !now.keys().any(|n| same(n, file)));
            let owned = now.clone();
            let text = playlists::WifiRecord { owned, dropped }.text();
            on.write_text(&record, &text)?;
            saved.clone_from(now);
        }
        Ok(())
    };
    let mut both = owned.clone();
    both.extend(gone.iter().map(|(f, o)| ((*f).clone(), **o)));
    if let Err(e) = save(&both) {
        return vec![format!("Playlists: not written: {e}")];
    }
    let (mut written, mut removed) = (0, 0);
    for w in wanted.iter().filter(|w| !unchanged.contains(&w.file)) {
        let file = named(&w.file).unwrap_or_else(|| w.file.clone());
        match on.write_text(&storage::join(folder, &[&file]), &w.body) {
            Ok(()) => written += 1,
            Err(e) => logs.push(format!("  {}: {e}", w.file)),
        }
    }
    for (file, origin) in gone {
        match on.remove(&storage::join(folder, &[file])) {
            Ok(()) => removed += 1,
            Err(e) => {
                logs.push(format!("  {file}: not removed: {e}"));
                owned.insert(file.clone(), *origin);
            }
        }
    }
    if let Err(e) = save(&owned) {
        logs.push(format!("  the record of them could not be saved: {e}"));
    }
    if !owned.is_empty() || removed > 0 || !logs.is_empty() {
        logs.insert(
            0,
            format!(
                "Playlists: {} on the Walkman, {written} written, {removed} removed",
                owned.len()
            ),
        );
    }
    logs
}

fn same(a: &str, b: &str) -> bool {
    storage::display_rel(a).to_lowercase() == storage::display_rel(b).to_lowercase()
}

/// The playlists of the plan, one per name: the library's come first.
fn wanted(folder: &str, plan: &LibraryPlan) -> Vec<Wanted> {
    let mut library: Vec<_> = plan.playlist.iter().collect();
    library.sort();
    let library = library.into_iter().map(|(n, t)| (n, Origin::Library, t));
    let remote = plan.remote_playlists.iter().flatten();
    let remote = remote.map(|r| (&r.file_name, Origin::Navidrome, &r.tracks));
    let mut wanted: Vec<Wanted> = Vec::new();
    for (name, origin, tracks) in library.chain(remote) {
        // as by cable, where the same record is kept
        let stem = playlists::file_stem(playlists::strip_playlist_ext(name));
        let file = format!("{stem}.m3u");
        let taken = wanted.iter().any(|w| same(&w.file, &file));
        if tracks.is_empty() || taken || playlists::is_reserved(&file) {
            continue;
        }
        let mut body = String::from("#EXTM3U\n");
        for track in tracks {
            // musicOS finds a song by its path letter for letter
            body += &player::spelled_there(folder, track);
            body.push('\n');
        }
        wanted.push(Wanted { file, origin, body });
    }
    wanted
}
