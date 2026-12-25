//! An iPod's part of a sync: short file names, its playlists' paths, the iTunesDB
//! and RockWheel's covers.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::config::AppConfig;
use super::jobs::dest_relative;
use super::plan::{CopyJob, CopyOp, DeviceScan};
use super::result::SyncResult;
use crate::catalog::{self, Catalog};
use crate::ipod::device::ipod_layout;
use crate::playlists::IpodPlan;
use crate::storage::target::Target;
use crate::storage::{self, volume};
use crate::util::{atomic, ProgressFn};

/// The active iPod and its music folder (see [`ipod_layout`]), when it may be
/// written to.
fn writable_ipod(config: &AppConfig) -> Option<(Target, String)> {
    let (_, folder) = ipod_layout(&config.dest_drive())?;
    Some((config.checked_target().ok()?, folder))
}

/// A playlist line on an iPod -> its path inside the music folder. `base` is
/// the playlist's own folder (relative to the root). Absolute lines may name
/// the music folder or the Rockbox-era `/Music`.
fn ipod_entry_rel(line: &str, folder: &str, base: &str) -> Option<String> {
    let entry = line
        .trim()
        .trim_start_matches('\u{feff}')
        .trim_matches('"')
        .replace('\\', "/");
    if entry.is_empty() || entry.starts_with('#') {
        return None;
    }
    let full = match entry.strip_prefix('/') {
        Some(abs) => crate::ipod::normpath(abs),
        None => crate::ipod::normpath(&format!("{base}/{entry}")),
    };
    for prefix in [folder, "Music"] {
        let n = prefix.len();
        if full.len() > n + 1
            && full.as_bytes()[n] == b'/'
            && full[..n].eq_ignore_ascii_case(prefix)
        {
            return Some(full[n + 1..].to_string());
        }
    }
    None
}

/// Tracks the playlists on an iPod reference, relative to its music folder:
/// those there now, or once `planned` is written.
pub(super) fn device_playlist_refs(
    root: &Path,
    folder: &str,
    planned: Option<&IpodPlan>,
    skip: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    let mut refs = Vec::new();
    let mut add = |base: &str, file: &Path, text: &str| {
        if !skip(file) {
            refs.extend(text.lines().filter_map(|l| ipod_entry_rel(l, folder, base)));
        }
    };
    for base in [crate::ipod::PLAYLISTS, folder] {
        if let Some(plan) = planned.filter(|p| p.root == root && p.dir == base) {
            for (file, text) in plan.files_after() {
                add(base, &file, &text);
            }
            continue;
        }
        for file in storage::playlist_files(&root.join(base)) {
            let raw = fs::read(&file).unwrap_or_default();
            add(base, &file, &String::from_utf8_lossy(&raw));
        }
    }
    refs
}

/// Point playlist lines at where their file now is: `/Music/...` lines (from
/// Rockbox tools such as navibeat) and library paths moved to short `Fnn/`
/// names. `/Playlists` lines stay absolute; playlists inside the music folder
/// (Liked Songs) stay relative. Returns how many playlist files changed.
pub fn fix_ipod_playlist_paths(on: &Target, folder: &str) -> usize {
    let root = on.root();
    let prefix = format!("/{folder}/");
    let music = root.join(folder);
    let mut changed = 0;
    for base in [crate::ipod::PLAYLISTS, folder] {
        let absolute = base == crate::ipod::PLAYLISTS;
        for file in storage::playlist_files(&root.join(base)) {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let mut dirty = false;
            let lines: Vec<String> = text
                .split('\n')
                .map(|line| {
                    let body = line.trim_end_matches('\r');
                    let Some(rel) = ipod_entry_rel(body, folder, base) else {
                        return line.to_string();
                    };
                    let target = if music.join(&rel).is_file() {
                        rel
                    } else if !crate::ipod::uses_short_names(folder) {
                        return line.to_string();
                    } else {
                        let short = crate::ipod::short_path(&rel);
                        if !music.join(&short).is_file() {
                            return line.to_string();
                        }
                        short
                    };
                    let fixed = if absolute {
                        format!("{prefix}{target}")
                    } else {
                        target
                    };
                    if fixed == body.trim_start_matches('\u{feff}') {
                        return line.to_string();
                    }
                    dirty = true;
                    let bom = if body.starts_with('\u{feff}') {
                        "\u{feff}"
                    } else {
                        ""
                    };
                    format!("{bom}{fixed}{}", &line[body.len()..])
                })
                .collect();
            if dirty {
                let written = atomic::write(&file, lines.join("\n").as_bytes());
                changed += usize::from(written.is_ok());
            }
        }
    }
    changed
}

/// A song that [`migrate_ipod_layout`] moved, by its paths in the music folder.
pub(super) struct MovedSong {
    /// None when it came from another folder, which no plan looks in.
    old: Option<String>,
    new: String,
}

/// Bring a plan made before [`migrate_ipod_layout`] up to date with it. `scan`
/// is the player as the plan saw it. Returns what is to be removed, by the
/// names of now.
///
/// A song may have moved to where the plan puts one. That one is not removed,
/// and it is copied only if it is another song than the one now there.
pub(super) fn follow_moved_songs(
    moved: &[MovedSong],
    dest: &str,
    scan: Option<&DeviceScan>,
    jobs: &mut Vec<CopyJob>,
    stale: &[String],
) -> Vec<String> {
    let new_of: HashMap<String, &str> = moved
        .iter()
        .filter_map(|m| Some((storage::fold_rel(m.old.as_ref()?), m.new.as_str())))
        .collect();
    let old_of: HashMap<String, Option<&String>> = moved
        .iter()
        .map(|m| (storage::fold_rel(&m.new), m.old.as_ref()))
        .collect();
    let planned: HashSet<String> = jobs
        .iter()
        .map(|j| storage::fold_rel(&j.rel_path))
        .collect();

    jobs.retain_mut(|job| {
        let from = dest_relative(&job.adopt_from, dest)
            .and_then(|rel| new_of.get(&storage::fold_rel(&rel)));
        if let Some(new) = from {
            if storage::fold_rel(new) == storage::fold_rel(&job.rel_path) {
                return false; // it is where the plan moves it to
            }
            if planned.contains(&storage::fold_rel(new)) {
                // another planned song is this same file, and keeps it
                job.adopt_from.clear();
                job.op = CopyOp::Add;
            } else {
                job.adopt_from = storage::join(dest, &[new]);
            }
        }
        let Some(old) = old_of.get(&storage::fold_rel(&job.rel_path)) else {
            return true;
        };
        let held = old
            .and_then(|old| scan?.content_keys.get(&storage::fold_rel(old)))
            .map_or("", String::as_str);
        let differs = !held.is_empty() && !job.content_key.is_empty() && held != job.content_key;
        differs
            || fs::metadata(&job.dst)
                .map(|m| m.len() != job.transfer_bytes)
                .unwrap_or(true)
    });

    stale
        .iter()
        .filter_map(|rel| match new_of.get(&storage::fold_rel(rel)) {
            Some(new) if planned.contains(&storage::fold_rel(new)) => None,
            Some(new) => Some(new.to_string()),
            None => Some(rel.clone()),
        })
        .collect()
}

/// iPod: put this app's music where the iPod's firmware lists it, and point
/// playlists at the moved files.
/// - In `iPod_Control/Music` (Apple, RepriseOS, Rockbox): long paths move to
///   short `Fnn/` names (RepriseOS skips long paths).
/// - On RockWheel (`/Music`): music an earlier sync left in
///   `iPod_Control/Music` moves out, back to the library's names, since
///   RockWheel lists that folder only from an iTunesDB.
///
/// Returns the songs that moved: a plan made before still has their old names
/// ([`follow_moved_songs`]).
pub(super) fn migrate_ipod_layout(
    config: &AppConfig,
    dest: &str,
    result: &mut SyncResult,
) -> Vec<MovedSong> {
    let Some((_, folder)) = ipod_layout(dest) else {
        return Vec::new();
    };
    let on = match config.checked(dest) {
        Ok(on) => on,
        Err(why) => {
            result.log(why);
            return Vec::new();
        }
    };
    let mut logs = Vec::new();
    let moved: Vec<MovedSong> = if crate::ipod::uses_short_names(&folder) {
        let prefix = format!("{}/", folder.trim_matches('/'));
        let inner = |rel: &str| rel.strip_prefix(&prefix).map(str::to_string);
        crate::ipod::migrate_to_short_paths(&on, &folder, &mut logs)
            .into_iter()
            .filter_map(|(old, new)| {
                Some(MovedSong {
                    old: inner(&old),
                    new: inner(&new)?,
                })
            })
            .collect()
    } else {
        let library: Vec<String> = Catalog::open(None)
            .map(|cat| {
                cat.files_for(catalog::KIND_SOURCE, Some(&config.source_dir()))
                    .into_iter()
                    .map(|r| r.rel)
                    .collect()
            })
            .unwrap_or_default();
        crate::ipod::rockwheel::migrate_out_of_control(&on, &folder, &library, &mut logs)
            .into_iter()
            .map(|(_, new)| MovedSong { old: None, new })
            .collect()
    };
    for l in logs {
        result.log(l);
    }
    let fixed = fix_ipod_playlist_paths(&on, &folder);
    if fixed > 0 {
        result.log(format!(
            "Playlists: {fixed} file(s) now point at the moved music"
        ));
    }
    moved
}

/// iPod: delete macOS's `._*` files from the folders a sync writes.
pub(super) fn clean_ipod_apple_double(config: &AppConfig, result: &mut SyncResult) {
    let Some((on, folder)) = writable_ipod(config) else {
        return;
    };
    let removed = crate::ipod::rockwheel::clean_apple_double(
        &on,
        &[folder.as_str(), crate::ipod::PLAYLISTS, ".walkman-sync"],
    );
    if removed > 0 {
        result.log(format!("iPod: removed {removed} macOS ._ file(s)"));
    }
}

/// iPod, after the copy: the playlists this app wrote name only songs that
/// made it onto the iPod.
pub(super) fn trim_ipod_playlists(config: &AppConfig) -> Vec<String> {
    let Some((on, _)) = writable_ipod(config) else {
        return Vec::new();
    };
    let (files, lines) = crate::playlists::trim_to_device(&on);
    if lines == 0 {
        return Vec::new();
    }
    vec![format!("Playlists: {lines} song(s) not on the iPod (over budget or not copied) left out of {files} playlist(s)")]
}

/// Why the iTunesDB of the iPod could not be written after a sync. Its
/// software lists nothing copied without that.
pub(super) fn ipod_refusal(config: &AppConfig) -> Option<String> {
    let dest = config.dest_drive();
    if !config.is_ipod() || dest.is_empty() || storage::is_remote(&dest) {
        return None;
    }
    let root = volume::volume_root(&dest);
    let root = Path::new(&root);
    let profile = config.settings.active_profile();
    let setting = profile.map_or("", |p| p.ipod_firmware.trim());
    if !crate::ipod::Firmware::resolve(setting, root).needs_itunesdb() {
        return None;
    }
    let guid = profile
        .map(|p| p.ipod_guid.trim().to_string())
        .filter(|g| !g.is_empty());
    crate::ipod::refusal(root, guid)
}

/// RockWheel: prepare the covers of the songs just copied, so the iPod's
/// Updating Library takes them instead of decoding each picture itself
/// (`ipod::covers_inbox`). The pictures are read from the library's files,
/// which the copies match byte for byte.
pub(super) fn write_rockwheel_covers(
    config: &AppConfig,
    jobs: &[CopyJob],
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let Some((on, _)) = writable_ipod(config) else {
        return;
    };
    if crate::ipod::covers_inbox::inbox_side(&on.root()).is_none() {
        return;
    }
    let songs: Vec<PathBuf> = jobs
        .iter()
        .filter(|j| {
            fs::metadata(&j.dst)
                .map(|m| m.len() == j.transfer_bytes)
                .unwrap_or(false)
        })
        .map(|j| storage::on_disk(Path::new(&j.src)))
        .collect();
    if songs.is_empty() {
        return;
    }
    progress("iPod: preparing covers", 0, songs.len() as u64);
    let total = songs.len();
    let started = std::time::Instant::now();
    // decoded in parallel: the step's bar shows only its start and end
    match crate::ipod::covers_inbox::write_for_songs(&on, &songs, &|_, _| {}) {
        Ok(Some(w)) => result.log(format!(
            "iPod (RockWheel): covers of {} of {} song(s) prepared, {} picture(s) and {:.1} MB in .rockbox/{} in {:.1} s; the iPod takes them at Updating Library",
            w.songs,
            total,
            w.pictures,
            w.bytes as f64 / 1_048_576.0,
            crate::ipod::covers_inbox::INBOX_NAME,
            started.elapsed().as_secs_f64(),
        )),
        Ok(None) => {}
        Err(e) => result.log(format!("iPod (RockWheel): covers not prepared: {e}")),
    }
    progress("iPod: preparing covers", total as u64, total as u64);
}

/// The iPod has no `iPod_Control/iTunes/iTunesDB` to rebuild: what that
/// means for this firmware and how to fix it, or None when the file is there.
/// This app cannot make an iTunesDB from nothing (it keeps Apple's own chunks
/// and signature from the existing one).
pub fn missing_itunesdb(
    root: &Path,
    folder: &str,
    firmware: crate::ipod::Firmware,
) -> Option<Vec<String>> {
    use crate::ipod::Firmware;
    let db = root.join(crate::ipod::device::ITUNES_DIR).join("iTunesDB");
    if db.is_file() {
        return None;
    }
    let tracks = crate::ipod::scan(root, &[folder.to_string()]).len();
    let mut lines = vec![format!(
        "iTunesDB: none on the iPod ({}), so {} lists none of the {tracks} track(s) in /{folder}.",
        db.display(),
        match firmware {
            Firmware::Rockbox => "the Apple side of the dual boot",
            other => other.label(),
        }
    )];
    if firmware == Firmware::Rockbox {
        lines.push("  Rockbox still plays them from its own database. For the Apple side, set the iPod up once in Finder/iTunes, then sync again.".into());
        return Some(lines);
    }
    lines.push("  To fix: connect the iPod to Finder (or iTunes), let it set the iPod up or restore it, eject, then sync again. That writes the empty iTunesDB this app fills in.".into());
    let info = crate::ipod::device::rockbox_info(root);
    if let Some(info) = info {
        lines.push(format!(
            "  This iPod has a Rockbox build ({}{}). If it boots that and not Apple's firmware, set ipod_firmware to \"{}\" in sync.json.",
            if info.distribution.is_empty() { "Rockbox" } else { &info.distribution },
            if info.version.is_empty() { String::new() } else { format!(" {}", info.version) },
            if info.is_rockwheel() { "rockwheel" } else { "rockbox" },
        ));
    }
    Some(lines)
}

/// iPod: rebuild and sign the Apple iTunesDB so the copied music shows in the
/// Apple firmware's menus. Skipped on RockWheel, which reads the tags of the
/// music in `/Music`; a missing iTunesDB is explained (`missing_itunesdb`).
pub fn write_ipod_database(
    config: &AppConfig,
    result: &mut SyncResult,
    removed: &[String],
    progress: ProgressFn,
) {
    let dest = config.dest_drive();
    if dest.is_empty() || storage::is_remote(&dest) {
        return;
    }
    let on = match config.checked_target() {
        Ok(on) => on,
        Err(why) => {
            result.failed += 1;
            result.log(why);
            return;
        }
    };
    let root = volume::volume_root(&dest);
    let root_path = std::path::Path::new(&root);
    if !crate::ipod::device::is_ipod_root(root_path) {
        result.log(format!(
            "{root}: no iPod_Control folder, iTunesDB not written"
        ));
        return;
    }
    let Some((_, folder)) = ipod_layout(&dest) else {
        return;
    };
    let profile = config.settings.active_profile();
    let firmware_setting = profile.map(|p| p.ipod_firmware.trim()).unwrap_or("");
    let firmware = crate::ipod::Firmware::resolve(firmware_setting, root_path);
    let detected = crate::ipod::Firmware::parse_setting(firmware_setting).is_none();
    result.log(format!(
        "iPod firmware: {}{}",
        firmware.label(),
        if detected {
            " (detected; set ipod_firmware in sync.json to override)"
        } else {
            " (ipod_firmware in sync.json)"
        }
    ));
    if !firmware.writes_itunesdb() {
        result.log(format!(
            "iTunesDB: not needed, {} reads the tags of the music in /{folder}",
            firmware.label()
        ));
        return;
    }
    if let Some(problem) = missing_itunesdb(root_path, &folder, firmware) {
        if firmware.needs_itunesdb() {
            result.failed += 1;
        }
        for line in problem {
            result.log(line);
        }
        return;
    }
    migrate_ipod_layout(config, &dest, result);
    // covers come from the library's album folders: on the iPod an Fnn
    // folder mixes albums
    let mut cover_dirs = HashMap::new();
    let src = config.source_dir();
    if let Ok(cat) = Catalog::open(None) {
        for row in cat.files_for(catalog::KIND_SOURCE, Some(&src)) {
            let rel = row.rel.replace('\\', "/");
            let dir = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let key = format!("{folder}/{}", crate::ipod::short_path(&rel)).to_lowercase();
            cover_dirs.insert(key, Path::new(&src).join(dir));
        }
    }
    // without them, episodes would be written as songs
    let episodes = match crate::podcast::sync::episodes_on(config) {
        Ok(episodes) => episodes,
        Err(e) => {
            result.failed += 1;
            result.log(format!("iTunesDB not written: podcasts: {e}"));
            return;
        }
    };
    let remote_plays = profile.map(|p| p.ipod_listenbrainz_plays).unwrap_or(true);
    let opts = crate::ipod::Options {
        folders: vec![folder.clone()],
        firmware,
        guid: profile
            .map(|p| p.ipod_guid.trim().to_string())
            .filter(|g| !g.is_empty()),
        artwork: profile.map(|p| p.ipod_artwork).unwrap_or(true),
        cover_dirs,
        episodes,
        all_podcasts_by_show: profile.is_some_and(|p| p.ipod_podcasts_by_show),
        remote_plays,
        plays_source: if remote_plays {
            listenbrainz_plays_source(config)
        } else {
            None
        },
        otg_likes: profile.map(|p| p.ipod_on_the_go_likes).unwrap_or(false),
        album_artists: profile.map(|p| p.ipod_album_artists).unwrap_or(true),
        // files this sync removed on purpose, root-relative like the cache
        expected_removed: removed
            .iter()
            .map(|rel| format!("{folder}/{}", rel.replace('\\', "/")).to_lowercase())
            .collect(),
        ..Default::default()
    };
    let outcome = crate::ipod::sync_db(&on, &opts, progress);
    if !outcome.ok {
        result.failed += 1;
    }
    for line in outcome.logs {
        result.log(line);
    }
}

/// Listens read back per pull: the first pull only looks at the last few
/// thousand; later ones stop at the newest listen the previous pull saw.
const FIRST_PULL_PAGES: usize = 3;

const LATER_PULL_PAGES: usize = 10;

/// ListenBrainz play counts for the iPod database, when a token is saved.
fn listenbrainz_plays_source(config: &AppConfig) -> Option<crate::ipod::remote::PlaysSource> {
    use crate::ipod::remote::{PlaysSource, RemotePlay, RemotePlays};
    let mut lb = crate::listenbrainz::ListenBrainz::new(&config.credentials)?;
    let convert = |p: crate::listenbrainz::RecordingPlays| RemotePlay {
        artist: p.artist,
        title: p.track,
        album: p.release,
        plays: p.plays,
        last_played: p.last_played,
    };
    Some(PlaysSource::new(move |since| {
        let counts = lb.recording_counts().map_err(|e| e.to_string())?;
        let pages = if since == 0 {
            FIRST_PULL_PAGES
        } else {
            LATER_PULL_PAGES
        };
        let recent = lb.listens_since(since, pages).map_err(|e| e.to_string())?;
        Ok(RemotePlays {
            counts: counts.into_iter().map(convert).collect(),
            recent: recent.into_iter().map(convert).collect(),
        })
    }))
}

/// Menu "rebuild iTunesDB": rewrite the iPod's database from the music already
/// on it, without copying anything from the library.
pub fn rebuild_ipod_database(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    if !config.is_ipod() {
        result.failed += 1;
        result.log("the active player is not an iPod");
        return result;
    }
    if !config.dest_is_connected() {
        result.failed += 1;
        result.log("iPod not connected");
        return result;
    }
    if !crate::ipod::device::is_ipod_root(std::path::Path::new(&volume::volume_root(
        &config.dest_drive(),
    ))) {
        result.failed += 1;
    }
    write_ipod_database(config, &mut result, &[], progress);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::jobs::{dest_adopt_held, partition_stale};
    use crate::sync::tests::test_config;

    #[test]
    fn a_plan_follows_the_songs_an_ipod_sync_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().to_string_lossy().into_owned();
        // every file is 4 bytes; the plan knew what is in these
        let mut scan = DeviceScan::default();
        for (rel, key) in [
            ("A/same.mp3", "same"),
            ("A/new.mp3", "old"),
            ("B/older.mp3", "renamed"),
        ] {
            scan.files.insert(rel.to_lowercase(), (4, 0.0));
            scan.content_keys.insert(rel.to_lowercase(), key.into());
        }
        let moved = [
            (Some("A/same.mp3"), "F01/SAME.mp3"),
            (Some("A/new.mp3"), "F02/NEW.mp3"),
            (Some("B/older.mp3"), "F03/OLDER.mp3"),
            (Some("C/unknown.mp3"), "F04/UNKNOW.mp3"),
            (Some("D/gone.mp3"), "F05/GONE.mp3"),
            // from another folder (RockWheel)
            (None, "F06/OTHER.mp3"),
        ]
        .map(|(old, new)| MovedSong {
            old: old.map(str::to_string),
            new: new.to_string(),
        });
        for m in &moved {
            let path = tmp.path().join(&m.new);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "song").unwrap();
        }
        let job = |rel: &str, key: &str, from: &str| CopyJob {
            dst: storage::join(&dest, &[rel]),
            rel_path: rel.into(),
            transfer_bytes: 4,
            content_key: key.into(),
            adopt_from: match from {
                "" => String::new(),
                from => storage::join(&dest, &[from]),
            },
            op: match from {
                "" => CopyOp::Add,
                _ => CopyOp::Adopt,
            },
            ..CopyJob::default()
        };
        let mut jobs = vec![
            job("F01/SAME.mp3", "same", "A/same.mp3"),
            job("F10/TWIN.mp3", "same", "A/same.mp3"),
            job("F02/NEW.mp3", "new", ""),
            job("F11/RENAME.mp3", "renamed", "B/older.mp3"),
            job("F04/UNKNOW.mp3", "k", ""),
            job("F06/OTHER.mp3", "k", ""),
            job("F12/ADDED.mp3", "k", ""),
        ];
        let stale = [
            "A/same.mp3",
            "A/new.mp3",
            "B/older.mp3",
            "C/unknown.mp3",
            "D/gone.mp3",
            "F20/DROP.mp3",
        ]
        .map(str::to_string);

        let stale = follow_moved_songs(&moved, &dest, Some(&scan), &mut jobs, &stale);
        let left: Vec<(&str, CopyOp, &str)> = jobs
            .iter()
            .map(|j| (j.rel_path.as_str(), j.op, j.adopt_from.as_str()))
            .collect();
        let older = storage::join(&dest, &["F03/OLDER.mp3"]);
        assert_eq!(
            left,
            [
                // the same file as the first, which keeps it
                ("F10/TWIN.mp3", CopyOp::Add, ""),
                // another recording of the same size
                ("F02/NEW.mp3", CopyOp::Add, ""),
                ("F11/RENAME.mp3", CopyOp::Adopt, older.as_str()),
                ("F12/ADDED.mp3", CopyOp::Add, ""),
            ]
        );
        // where the plan wants a song, nothing is removed
        assert_eq!(stale, ["F03/OLDER.mp3", "F05/GONE.mp3", "F20/DROP.mp3"]);
        let held = dest_adopt_held(&jobs, &dest);
        let (ready, deferred) = partition_stale(&stale, &held);
        assert_eq!(ready, ["F05/GONE.mp3", "F20/DROP.mp3"]);
        assert_eq!(deferred, ["F03/OLDER.mp3"], "moved first");
    }

    #[test]
    fn ipod_entries_map_old_and_new_music_folders() {
        let f = "iPod_Control/Music";
        assert_eq!(
            ipod_entry_rel("/Music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("/ipod_control/music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("A/1.flac\r", f, f).as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(
            ipod_entry_rel("../Music/A/1.flac", f, "Playlists").as_deref(),
            Some("A/1.flac")
        );
        assert_eq!(ipod_entry_rel("#EXTINF:1,x", f, f), None);
        assert_eq!(ipod_entry_rel("/Podcasts/x.mp3", f, "Playlists"), None);
    }

    #[test]
    fn rebuild_ipod_database_uses_music_already_on_the_ipod() {
        use crate::ipod::tests::{db_track_ids, fixture_ipod, wav};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fixture_ipod(root, "000A27001234ABCD");
        // music in iPod_Control/Music; the profile still names the old <volume>/Music
        std::fs::create_dir_all(root.join("iPod_Control/Music/Artist/Album")).unwrap();
        std::fs::write(
            root.join("iPod_Control/Music/Artist/Album/01 One.wav"),
            wav(44_100, 16, 200),
        )
        .unwrap();
        let saved = root.join("Music").to_string_lossy().into_owned();
        let music = root
            .join("iPod_Control/Music")
            .to_string_lossy()
            .into_owned();

        let walkman =
            rebuild_ipod_database(&test_config(&saved, PlayerKind::Cinder), &mut |_, _, _| {});
        assert_eq!(walkman.failed, 1, "only for an iPod: {:?}", walkman.logs);

        let mut config = test_config(&saved, PlayerKind::Ipod);
        config.settings.active_profile_mut().sd_drive = "/nonexistent/sd".into();
        config.settings.active_profile_mut().dest = "sd".into();
        // as paths: Windows takes either separator
        assert_eq!(
            Path::new(&config.dest_drive()),
            Path::new(&music),
            "an iPod has no SD card"
        );
        let result = rebuild_ipod_database(&config, &mut |_, _, _| {});
        assert_eq!(result.failed, 0, "{:?}", result.logs);
        assert_eq!(
            db_track_ids(root),
            vec![(
                1000,
                format!(
                    ":iPod_Control:Music:{}",
                    crate::ipod::short_path("Artist/Album/01 One.wav")
                )
                .replace('/', ":")
            )]
        );
        // the long path was moved to its short name, not copied
        assert!(!root
            .join("iPod_Control/Music/Artist/Album/01 One.wav")
            .exists());

        let unplugged = test_config(&root.join("gone").to_string_lossy(), PlayerKind::Ipod);
        assert_eq!(
            rebuild_ipod_database(&unplugged, &mut |_, _, _| {}).failed,
            1
        );
    }
}
