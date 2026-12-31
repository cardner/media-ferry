//! The playlist files a sync writes on a Walkman or Android player.

use std::collections::HashSet;

use super::config::AppConfig;
use super::ipod::trim_ipod_playlists;
use super::plan::LibraryPlan;
use crate::ipod::device::ipod_layout;
use crate::storage::target::Target;
use crate::storage::{self, volume};
use crate::walkman;

/// On a Cinder or Android Walkman: the chosen Navidrome playlist files this
/// app wrote, under the volume root, so one no longer chosen is removed.
pub const CHOSEN_PLAYLISTS: &str = ".walkman-sync/chosen_playlists.json";

/// On a Cinder or Android Walkman: the library playlist files this app wrote,
/// under the volume root, so one no longer chosen (or now empty) is removed.
pub const LIBRARY_PLAYLISTS: &str = ".walkman-sync/library_playlists.json";

pub fn write_playlist_files(config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    let on = match config.checked_target() {
        Ok(on) => on,
        Err(why) => return vec![why],
    };
    if super::wifi::is_over_wifi(config) {
        return super::wifi::write_playlists(&on, plan);
    }
    // a stock Walkman's playlists share one plan with AudioMuse's mixes
    if let Some(dev) = crate::playlists::stock_device(config) {
        // a sync over Wi-Fi reads and writes the same files
        let profile = config.settings.active_profile();
        let beside = profile
            .filter(|p| !p.wifi_serial.is_empty())
            .map(|_| storage::join(on.folder(), &[super::wifi::PLAYLIST_RECORD]));
        return crate::playlists::stock_sync_step(&on, &dev, plan, beside.as_deref());
    }
    for (name, tracks) in &plan.playlist {
        let planned = plan.playlist_drive.get(name).map(String::as_str);
        let drive = planned.unwrap_or(on.folder());
        // planned for another drive than the one just checked
        let other = (drive != on.folder()).then(|| config.checked(drive));
        let on = match &other {
            None => &on,
            Some(Ok(other)) => other,
            Some(Err(_)) => continue,
        };
        if config.is_ipod() {
            // `crate::playlists` writes the iPod's `/Playlists` (library,
            // AudioMuse and Navidrome together, before the copy); only an old
            // copy at the music folder root is cleared here.
            if ipod_layout(drive).is_some() {
                let old = storage::join(drive, &[name]);
                if storage::exists(&old) {
                    let _ = on.remove(&old);
                }
                continue;
            }
        }
        let file_name = if config.is_stock() {
            walkman::stock_m3u_name(name)
        } else {
            name.clone()
        };
        let path = storage::join(drive, &[&file_name]);
        let mut body = String::from("#EXTM3U\n");
        for t in tracks {
            body.push_str(&t.replace('\\', "/"));
            body.push('\n');
        }
        let _ = on.write_text(&path, &body);
        if config.is_stock() {
            let sibling = storage::join(drive, &[name]);
            if storage::fold_path(&sibling) != storage::fold_path(&path) {
                let _ = on.remove(&sibling);
            }
        }
        if config.is_cinder() {
            let root = volume::volume_root(drive);
            let cinder = storage::join(&root, &["cinder_playlists", name]);
            let prefix = if config.dest_is_internal() {
                "/MUSIC/"
            } else {
                "/WALKMAN_EXT/MUSIC/"
            };
            let mut cinder_body = String::from("#EXTM3U\n");
            for t in tracks {
                cinder_body.push_str(prefix);
                cinder_body.push_str(&t.replace('\\', "/"));
                cinder_body.push('\n');
            }
            let _ = on.write_text(&cinder, &cinder_body);
        }
    }
    if config.is_ipod() {
        return trim_ipod_playlists(config);
    }
    // before the Navidrome files: one may now take a dropped library name
    let mut logs = forget_library_playlists(&on, config, plan);
    logs.extend(write_remote_playlists(&on, config, plan));
    logs
}

/// Cinder or Android: remove the library playlists this app wrote earlier
/// that this plan no longer writes (left out of the selection, or none of
/// their tracks on the player), then record the ones it does write. Files
/// this app did not write are never touched; nothing is removed when the
/// playlist folder could not be read.
fn forget_library_playlists(on: &Target, config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    if !plan.library_playlists_read {
        return Vec::new();
    }
    let dest = on.folder();
    let root = volume::volume_root(dest);
    let record = storage::join(&root, &[LIBRARY_PLAYLISTS]);
    let before: Vec<String> = storage::read_text(&record)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut written: Vec<String> = plan.playlist.keys().cloned().collect();
    written.sort_by_key(|n| n.to_lowercase());
    let keep: HashSet<String> = written.iter().map(|f| f.to_lowercase()).collect();
    let mut logs = Vec::new();
    let mut removed = 0usize;
    for old in before.iter().filter(|f| !keep.contains(&f.to_lowercase())) {
        if on.remove(&storage::join(dest, &[old])).is_ok() {
            removed += 1;
        }
        if config.is_cinder() {
            let _ = on.remove(&storage::join(&root, &["cinder_playlists", old]));
        }
    }
    if removed > 0 {
        logs.push(format!(
            "Library playlists: {removed} no longer chosen removed"
        ));
    }
    if written != before {
        let body = serde_json::to_string_pretty(&written).unwrap_or_default();
        if let Err(e) = on.write_text(&record, &body) {
            logs.push(format!("could not save {LIBRARY_PLAYLISTS}: {e}"));
        }
    }
    logs
}

/// Cinder or Android: write the chosen Navidrome playlists beside the library
/// playlists, and remove the ones this app wrote that are no longer chosen.
fn write_remote_playlists(on: &Target, config: &AppConfig, plan: &LibraryPlan) -> Vec<String> {
    let Some(remote) = &plan.remote_playlists else {
        return Vec::new();
    };
    let dest = on.folder();
    let root = volume::volume_root(dest);
    let record = storage::join(&root, &[CHOSEN_PLAYLISTS]);
    let before: Vec<String> = storage::read_text(&record)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let prefix = if config.dest_is_internal() {
        "/MUSIC/"
    } else {
        "/WALKMAN_EXT/MUSIC/"
    };
    let mut logs = Vec::new();
    let mut written: Vec<String> = Vec::new();
    for r in remote {
        let mut body = String::from("#EXTM3U\n");
        let mut cinder = String::from("#EXTM3U\n");
        for t in &r.tracks {
            let t = t.replace('\\', "/");
            body.push_str(&t);
            body.push('\n');
            cinder.push_str(prefix);
            cinder.push_str(&t);
            cinder.push('\n');
        }
        let path = storage::join(dest, &[&r.file_name]);
        if storage::read_text(&path).ok().as_deref() != Some(body.as_str()) {
            if let Err(e) = on.write_text(&path, &body) {
                logs.push(format!("Navidrome playlist {}: {e}", r.file_name));
                continue;
            }
        }
        if config.is_cinder() {
            let _ = on.write_text(
                &storage::join(&root, &["cinder_playlists", &r.file_name]),
                &cinder,
            );
        }
        written.push(r.file_name.clone());
    }
    // a name a library playlist now has is the library's file: leave it
    let keep: HashSet<String> = written
        .iter()
        .chain(plan.playlist.keys())
        .map(|f| f.to_lowercase())
        .collect();
    let mut removed = 0usize;
    for old in before.iter().filter(|f| !keep.contains(&f.to_lowercase())) {
        if on.remove(&storage::join(dest, &[old])).is_ok() {
            removed += 1;
        }
        if config.is_cinder() {
            let _ = on.remove(&storage::join(&root, &["cinder_playlists", old]));
        }
    }
    if !written.is_empty() || removed > 0 {
        logs.push(format!(
            "Navidrome playlists: {} on the player, {removed} no longer chosen removed",
            written.len()
        ));
    }
    if written != before {
        let body = serde_json::to_string_pretty(&written).unwrap_or_default();
        if let Err(e) = on.write_text(&record, &body) {
            logs.push(format!("could not save {CHOSEN_PLAYLISTS}: {e}"));
        }
    }
    logs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::tests::test_config;
    use std::fs;

    #[test]
    fn cinder_removes_library_playlists_no_longer_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("WALKMAN");
        let dest = root.join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let config = test_config(&dest_s, PlayerKind::Cinder);
        let plan_of = |names: &[&str], read: bool| {
            let mut plan = LibraryPlan {
                library_playlists_read: read,
                ..LibraryPlan::default()
            };
            for n in names {
                plan.playlist
                    .insert(n.to_string(), vec!["A/B/1.flac".into()]);
                plan.playlist_drive.insert(n.to_string(), dest_s.clone());
            }
            plan
        };
        // the user's own playlist, never written by this app
        fs::write(dest.join("Mine.m3u8"), "#EXTM3U\n").unwrap();

        write_playlist_files(&config, &plan_of(&["Mix.m3u8", "Gym.m3u8"], true));
        assert!(dest.join("Mix.m3u8").is_file() && dest.join("Gym.m3u8").is_file());
        assert!(root.join("cinder_playlists/Gym.m3u8").is_file());

        // the playlist folder unreachable: nothing is removed
        write_playlist_files(&config, &plan_of(&[], false));
        assert!(dest.join("Mix.m3u8").is_file() && dest.join("Gym.m3u8").is_file());

        // Gym left out: its file and Cinder copy go, the others stay
        write_playlist_files(&config, &plan_of(&["Mix.m3u8"], true));
        assert!(dest.join("Mix.m3u8").is_file());
        assert!(
            !dest.join("Gym.m3u8").exists() && !root.join("cinder_playlists/Gym.m3u8").exists()
        );
        assert!(
            dest.join("Mine.m3u8").is_file(),
            "a playlist this app did not write is kept"
        );
    }

    #[test]
    fn stock_removes_library_playlists_no_longer_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        let config = test_config(&dest.to_string_lossy(), PlayerKind::Stock);
        let plan_of = |names: &[&str], read: bool| {
            let track = || vec!["A/B/1.flac".to_string()];
            LibraryPlan {
                library_playlists_read: read,
                playlist: names.iter().map(|n| (n.to_string(), track())).collect(),
                ..LibraryPlan::default()
            }
        };
        let there = |name: &str| dest.join(name).is_file();
        // the user's own playlist, never written by this app
        fs::write(dest.join("Mine.m3u"), "#EXTM3U\nA/B/2.flac\n").unwrap();

        write_playlist_files(&config, &plan_of(&["Mix.m3u8", "Gym.m3u8"], true));
        assert!(there("Mix.m3u") && there("Gym.m3u"));

        // the playlist folder unreachable: nothing is removed
        let logs = write_playlist_files(&config, &plan_of(&[], false));
        assert!(there("Mix.m3u") && there("Gym.m3u"), "{logs:?}");
        assert!(logs.join("\n").contains("not reachable"), "{logs:?}");

        // they still count as this app's: one that is left out goes after that
        write_playlist_files(&config, &plan_of(&["Mix.m3u8"], true));
        assert!(there("Mix.m3u") && !there("Gym.m3u"));

        // the last one too, when the folder was read
        write_playlist_files(&config, &plan_of(&[], true));
        assert!(!there("Mix.m3u"));
        assert!(
            there("Mine.m3u"),
            "a playlist this app did not write is kept"
        );
    }

    #[test]
    fn stock_playlist_is_relative_m3u_without_cinder_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("MUSIC");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("Mix.m3u8"), "old").unwrap();
        let dest_s = dest.to_string_lossy().into_owned();
        let mut plan = LibraryPlan {
            library_playlists_read: true,
            ..LibraryPlan::default()
        };
        plan.playlist
            .insert("Mix.m3u8".into(), vec!["Artist/Album/01.flac".into()]);
        plan.playlist_drive
            .insert("Mix.m3u8".into(), dest_s.clone());
        let config = test_config(&dest_s, PlayerKind::Stock);
        write_playlist_files(&config, &plan);
        let body = fs::read_to_string(dest.join("Mix.m3u")).unwrap();
        assert!(body.contains("Artist/Album/01.flac"), "{body}");
        assert!(!body.contains("/MUSIC/"), "{body}");
        assert!(!dest.join("Mix.m3u8").exists());
        assert!(!tmp.path().join("cinder_playlists").exists());
    }
}
