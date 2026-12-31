//! The Preview and the sync of a Walkman on Wi-Fi, against those of the same
//! files by cable. The player is a stand-in on this computer.

use std::fs;
use std::path::Path;

use super::confirmed;
use super::tests::test_config;
use super::*;
use crate::credentials::walkman_field;
use crate::likes::{Entry, LibraryIndex, Session, State};
use crate::musicos::player;
use crate::musicos::stand_in::{Fault, StandIn};
use crate::selection::Rule;
use crate::song_key::{track_key, TrackMeta};
use crate::storage;
use crate::walkman::{DetectedDevice, OverWifi};

const RECORD: &str = ".sony-sync-manifest.tsv";

/// On the player: a song as it is in the library, one that only the record
/// knows as the library's (its tags were changed there), one that is another
/// file now, one the library does not have, and pictures.
const ON_PLAYER: [(&str, usize); 8] = [
    ("Same/Album/1.flac", 10),
    ("Recorded/Album/1 & 2%.flac", 14),
    ("Changed/Album/1.flac", 7),
    ("Gone/Album/1.flac", 9),
    ("Gone/Album/cover.jpg", 5),
    ("Same/Album/cover.jpg", 5),
    ("Same/Album/old.jpg", 5),
    ("Mix.m3u8", 3),
];
const IN_LIBRARY: [(&str, usize); 6] = [
    ("Same/Album/1.flac", 10),
    ("Same/Album/cover.jpg", 5),
    ("Recorded/Album/1 & 2%.flac", 12),
    ("Changed/Album/1.flac", 8),
    ("New/Album/1.flac", 6),
    ("New/Album/cover.jpg", 4),
];

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

struct Both {
    dir: tempfile::TempDir,
    walkman: StandIn,
    cable: AppConfig,
    wifi: AppConfig,
}

impl Both {
    fn new(fault: Fault, kind: PlayerKind) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let walkman = StandIn::own(fault);
        let player = dir.path().join("player");
        let recorded = ["Recorded", "Album", "1 & 2%.flac"].join(std::path::MAIN_SEPARATOR_STR);
        let record = format!("rel\tsize\tmtime\tcopy\tkey\n{recorded}\t12\t0\t14\t\n");
        let files = ON_PLAYER.map(|(rel, size)| (rel, vec![1; size]));
        let record = (RECORD, record.into_bytes());
        for (rel, data) in files.iter().chain([&record]) {
            write(&player.join(rel), data);
            walkman.put(&format!("/sd/{rel}"), data);
        }
        for (rel, size) in IN_LIBRARY {
            write(&dir.path().join("library").join(rel), &vec![2; size]);
        }
        // musicOS never lists its own folders; the cable shows them
        for rel in [
            ".musicos-trash/1a.data/Gone/Album/01.flac",
            ".musicos-trash/1a.json",
            ".musicos-tmp/half.flac",
        ] {
            write(&player.join(rel), &[1; 5]);
        }
        // the tests share a catalog
        write(
            &player.join(".sony-sync-serial"),
            format!("cable-{}", walkman.serial).as_bytes(),
        );

        let mut cable = test_config(&player.to_string_lossy(), kind);
        cable.settings.source_dir = dir.path().join("library").to_string_lossy().into_owned();
        cable.settings.playlist_dir = dir.path().join("none").to_string_lossy().into_owned();
        // not what happens to be free on this computer
        let profile = cable.settings.active_profile_mut();
        (profile.internal_max_gb, profile.sd_max_gb) = (1.0, 1.0);

        let mut wifi = cable.clone();
        let profile = wifi.settings.active_profile_mut();
        profile.internal_drive.clear();
        profile.dest = "sd".into();
        profile.wifi_serial = walkman.serial.clone();
        profile.wifi_address = walkman.address.clone();
        let field = walkman_field(&walkman.serial);
        let file = dir.path().join("credentials.json");
        let token = StandIn::token();
        wifi.credentials
            .store_in(&file, &field, token.secret())
            .unwrap();
        Self {
            dir,
            walkman,
            cable,
            wifi,
        }
    }
}

/// What a sync would do: the files copied with how, and those removed.
fn changes(config: &AppConfig, report: &ScanReport) -> (Vec<String>, Vec<String>) {
    let plan = report.plan.as_ref().expect(&report.blocked);
    let jobs = build_copy_jobs(config, plan, &report.device_scans);
    let mut copies: Vec<String> = jobs.iter().map(CopyJob::progress_label).collect();
    let mut removed = report.stale_files.clone();
    copies.sort();
    removed.sort();
    (copies, removed)
}

#[test]
fn the_preview_is_the_same_by_cable_and_over_wifi() {
    for kind in [PlayerKind::Stock, PlayerKind::Cinder] {
        let mut both = Both::new(Fault::None, kind);
        let by_cable = confirmed::scan(&mut both.cable, &mut |_, _, _| {});
        let over_wifi = confirmed::preview(&mut both.wifi, 0, &mut |_, _, _| {});
        let changed = changes(&both.cable, &by_cable);
        assert_eq!(changed, changes(&both.wifi, &over_wifi.report), "{kind:?}");
        // and it is the right one
        let (copies, removed) = changed;
        assert_eq!(copies.len(), 3, "{copies:?}");
        assert_eq!(removed.len(), 3, "{removed:?}");
        assert!(!copies.iter().any(|c| c.contains("Recorded")), "{copies:?}");

        let logs = over_wifi.logs.join("\n");
        assert!(!logs.contains("A sync would stop here"), "{logs}");
        assert!(
            logs.contains("SD card of the NW-ZX300A, over Wi-Fi"),
            "{logs}"
        );
        assert!(both.walkman.changed_nothing(), "{:?}", both.walkman.asked());
    }
}

#[test]
fn a_list_that_failed_plans_nothing() {
    for fault in [
        Fault::ListCut,
        Fault::ListRefused,
        Fault::CardOut,
        Fault::FileCut,
    ] {
        let mut both = Both::new(fault, PlayerKind::Stock);
        let preview = confirmed::preview(&mut both.wifi, 0, &mut |_, _, _| {});
        let report = &preview.report;
        assert!(report.plan.is_none() && report.stale_files.is_empty());
        assert!(!report.blocked.is_empty(), "{fault:?}");
        assert!(preview.logs.contains(&report.blocked), "{:?}", preview.logs);
    }
}

/// A plan from the catalog alone needs the record as much.
#[test]
fn without_the_record_the_catalog_is_not_enough() {
    let mut both = Both::new(Fault::FileCut, PlayerKind::Stock);
    assert!(both.wifi.refresh_drives() || both.wifi.settings.wifi_route().is_some());
    let report = build_scan_report(&both.wifi, ScanOpts::CATALOG, &mut |_, _, _| {});
    assert!(report.plan.is_none(), "{:?}", report.result.logs);
    assert!(report.blocked.contains("record"), "{}", report.blocked);
}

/// Syncs as the app does after its preview was said yes to.
fn sync_now(config: &mut AppConfig) -> confirmed::Outcome {
    let preview = confirmed::preview(config, 0, &mut |_, _, _| {});
    let removed = preview.report.stale_files.iter();
    let shown = removed.map(|r| storage::fold_rel(r)).collect();
    confirmed::sync(config, &shown, None, 0, &mut |_| {}, &mut |_, _, _| {})
}

/// The log of a sync that ran.
fn synced(config: &mut AppConfig) -> String {
    match sync_now(config) {
        confirmed::Outcome::Done(logs) => logs.join("\n"),
        confirmed::Outcome::CutOff(logs) => panic!("{logs:#?}"),
        confirmed::Outcome::Stopped(why) => panic!("{why}"),
        confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
    }
}

/// The log of a sync that the player broke off.
fn cut_off(config: &mut AppConfig) -> String {
    match sync_now(config) {
        confirmed::Outcome::CutOff(logs) => logs.join("\n"),
        confirmed::Outcome::Done(logs) => panic!("not cut off: {logs:#?}"),
        confirmed::Outcome::Stopped(why) => panic!("{why}"),
        confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
    }
}

fn nothing_to_do(config: &mut AppConfig) {
    let report = confirmed::scan(config, &mut |_, _, _| {});
    assert_eq!(changes(config, &report), (vec![], vec![]));
}

impl Both {
    /// The files over Wi-Fi are those of the drive from now on: it is plugged in.
    fn plug_in(&self) {
        let player = self.dir.path().join("player");
        for entry in fs::read_dir(&player).unwrap().flatten() {
            if entry.path().is_dir() {
                fs::remove_dir_all(entry.path()).unwrap();
            }
        }
        for path in self.walkman.files() {
            write(&player.join(&path[4..]), &self.walkman.file(&path).unwrap());
        }
    }

    fn song(&self, rel: &str, size: usize) {
        let song = self.dir.path().join("library").join(rel);
        write(&song, &vec![3; size]);
    }

    fn list(&mut self, name: &str, tracks: &[&str]) {
        let folder = self.dir.path().join("playlists");
        write(&folder.join(name), tracks.join("\n").as_bytes());
        for config in [&mut self.cable, &mut self.wifi] {
            config.settings.playlist_dir = folder.to_string_lossy().into_owned();
            let profile = config.settings.active_profile_mut();
            profile.selection.include.push(Rule::Playlist {
                playlist: "library".into(),
                name: name.into(),
                id: String::new(),
            });
        }
    }

    fn on_player(&self, path: &str) -> String {
        let file = self.walkman.file(path);
        String::from_utf8(file.unwrap_or_else(|| panic!("no {path}"))).unwrap()
    }
}

#[test]
fn after_a_sync_there_is_nothing_to_do_by_either_way() {
    for kind in [PlayerKind::Stock, PlayerKind::Cinder] {
        let mut both = Both::new(Fault::None, kind);
        let logs = synced(&mut both.wifi);
        let walkman = &both.walkman;
        assert_eq!(
            walkman.files(),
            [
                "/sd/.sony-sync-manifest.tsv",
                "/sd/Changed/Album/1.flac",
                "/sd/Mix.m3u8",
                "/sd/New/Album/1.flac",
                "/sd/New/Album/cover.jpg",
                "/sd/Recorded/Album/1 & 2%.flac",
                "/sd/Same/Album/1.flac",
                "/sd/Same/Album/cover.jpg",
            ],
            "{logs}"
        );
        assert_eq!(walkman.file("/sd/Changed/Album/1.flac"), Some(vec![2; 8]));
        let mut trashed = walkman.trashed();
        trashed.sort();
        let gone = [
            "/sd/Gone/Album/1.flac",
            "/sd/Gone/Album/cover.jpg",
            "/sd/Same/Album/old.jpg",
        ];
        assert_eq!(trashed, gone);
        assert!(both
            .on_player("/sd/.sony-sync-manifest.tsv")
            .contains("New/Album/1.flac\t6"));
        assert!(!walkman.session_open() && !walkman.upload_open());
        assert!(
            !logs.contains("failed") && !logs.contains("Stopped"),
            "{logs}"
        );
        assert!(logs.contains("Likes:"), "{logs}");

        // in the plan's order, all in one session
        let asked = walkman.asked();
        let at = |what: &str| asked.iter().position(|a| a.contains(what)).expect(what);
        assert!(at("sync/begin") < at("DELETE /api/v1/files"));
        assert!(at("DELETE /api/v1/files") < at("POST /api/v1/uploads"));
        assert!(at("POST /api/v1/uploads") < at("/commit"));
        assert_eq!(asked.iter().filter(|a| a.contains("sync/begin")).count(), 1);

        nothing_to_do(&mut both.wifi);
        both.plug_in();
        nothing_to_do(&mut both.cable);

        // and another sync changes nothing, nor has it look for songs
        let before = both.walkman.asked().len();
        synced(&mut both.wifi);
        let asked = both.walkman.asked().split_off(before);
        let session = ["sync/begin", "DELETE /api/v1/sync/"];
        let changing = asked
            .iter()
            .filter(|a| !a.starts_with("GET ") && !a.ends_with("/plan"));
        let other: Vec<_> = changing
            .filter(|a| !session.iter().any(|s| a.contains(s)))
            .collect();
        assert!(other.is_empty(), "{other:?}");
    }
}

#[test]
fn only_music_and_playlists_go_over_wifi() {
    let mut both = Both::new(Fault::None, PlayerKind::Cinder);
    let config = &mut both.wifi;
    let _ = config.refresh_drives();
    let sd = config.dest_drive();
    assert!(config.target_refusal().is_none());
    assert!(config.checked(&sd).unwrap_err().contains("cable"));
    index_walkman(config, &mut |_, _, _| {});
    assert!(both.walkman.changed_nothing(), "{:?}", both.walkman.asked());
}

#[test]
fn a_cleanup_removes_only_what_was_shown() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let config = &mut both.wifi;
    let none = confirmed::cleanup(config, &Default::default(), &mut |_, _, _| {});
    assert!(none.is_err());
    assert!(both.walkman.changed_nothing(), "{:?}", both.walkman.asked());
    let report = confirmed::scan(config, &mut |_, _, _| {});
    let shown = report.stale_files.iter().map(|r| storage::fold_rel(r));
    let shown = shown.collect();
    assert!(confirmed::cleanup(config, &shown, &mut |_, _, _| {}).is_ok());
    assert_eq!(both.walkman.trashed().len(), 3);
    assert!(both.walkman.file("/sd/New/Album/1.flac").is_none());
    assert!(!both.walkman.session_open());
}

#[test]
fn a_player_that_takes_no_changes_keeps_all_it_has() {
    for (fault, why) in [
        (Fault::Busy, "another sync"),
        (Fault::NoSessions, "several times"),
        (Fault::ReadOnly, "read-only"),
    ] {
        let mut both = Both::new(fault, PlayerKind::Stock);
        let before = both.walkman.files();
        let logs = match sync_now(&mut both.wifi) {
            confirmed::Outcome::CutOff(logs) => logs.join("\n"),
            confirmed::Outcome::Stopped(why) => why,
            confirmed::Outcome::Done(logs) => panic!("{logs:#?}"),
            confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
        };
        assert!(logs.contains(why), "{fault:?}: {logs}");
        assert_eq!(both.walkman.files(), before, "{fault:?}");
        assert!(both.walkman.trashed().is_empty());
    }
}

#[test]
fn sessions_that_end_early_are_opened_again() {
    let mut both = Both::new(Fault::ShortSessions, PlayerKind::Stock);
    let logs = synced(&mut both.wifi);
    assert!(
        !logs.contains("Stopped") && !logs.contains("failed"),
        "{logs}"
    );
    let asked = both.walkman.asked();
    assert!(asked.iter().filter(|a| a.contains("sync/begin")).count() > 2);
    nothing_to_do(&mut both.wifi);
}

#[test]
fn a_sync_that_was_cut_off_goes_on_the_next_time() {
    for fault in [Fault::Leaves, Fault::LeavesMidway, Fault::CardLeaves] {
        let mut both = Both::new(fault, PlayerKind::Stock);
        for n in 0..20 {
            both.song(&format!("More/Album/{n}.flac"), 20 + n);
        }
        let logs = cut_off(&mut both.wifi);
        assert!(logs.contains("Stopped: "), "{logs}");
        assert!(logs.contains(" files not "), "{logs}");
        // it is not asked again for each file that is left
        let asked = both.walkman.asked();
        let asked = asked.iter().filter(|a| *a != "GET /api/v1/status").count();
        assert!(asked < 100, "{asked}");
        assert!(both.walkman.file("/sd/Same/Album/1.flac").is_some());

        both.walkman.now(Fault::None);
        player::expect(&both.walkman.serial);
        let logs = synced(&mut both.wifi);
        assert!(!logs.contains("Stopped"), "{logs}");
        nothing_to_do(&mut both.wifi);
        assert_eq!(both.walkman.trashed().len(), 3, "{fault:?}");
    }
}

/// The record is saved on the way, so this holds for songs that only the
/// record tells apart, too.
#[test]
fn songs_that_arrived_are_not_sent_again() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    for n in 0..25 {
        both.song(&format!("More/Album/{n}.flac"), 20 + n);
    }
    let _ = both.wifi.refresh_drives();
    synced(&mut both.wifi);
    let saves = |asked: Vec<String>| asked.iter().filter(|a| a.ends_with("/complete")).count();
    // 28 files, the record after 10, 20 and 28, and once after the removals
    assert_eq!(saves(both.walkman.asked()), 28 + 4);
}

#[test]
fn what_the_player_shows_after_it_is_said() {
    for (fault, said) in [
        (Fault::None, None),
        (Fault::LateLook, None),
        (Fault::OldLook, None),
        (Fault::LongLook, None),
        (Fault::EndlessLook, Some("start a library scan on it")),
        (Fault::NoLook, Some("did not look for the new songs")),
        (Fault::HalfShown, Some("shows 2 of the 4 songs")),
    ] {
        let mut both = Both::new(fault, PlayerKind::Stock);
        let logs = synced(&mut both.wifi);
        match said {
            Some(said) => assert!(logs.contains(said), "{fault:?}: {logs}"),
            None => assert!(!logs.contains("The Walkman"), "{fault:?}: {logs}"),
        }
        // one that had begun before does not know the new songs
        let asked = both.walkman.asked();
        let asked = asked.iter().any(|a| a == "POST /api/v1/library/scan");
        let old = matches!(fault, Fault::OldLook | Fault::LongLook);
        assert!(asked || !old, "{fault:?}: not asked to look again");
        assert!(!logs.contains("goes on by itself"), "{fault:?}: {logs}");
    }
}

#[test]
fn playlists_are_written_for_musicos_and_removed_when_dropped() {
    for kind in [PlayerKind::Stock, PlayerKind::Cinder] {
        let mut both = Both::new(Fault::None, kind);
        // the player spells the folder another way than the library
        both.walkman.remove("/sd/Same/Album/1.flac");
        both.walkman.put("/sd/SAME/Album/1.flac", &[1; 10]);
        both.walkman.put("/sd/Theirs.m3u", b"mine");
        both.list("Road.m3u8", &["New/Album/1.flac", "Same/Album/1.flac"]);
        both.list("Old.m3u8", &["New/Album/1.flac"]);
        let logs = synced(&mut both.wifi);
        assert!(
            logs.contains("Playlists: 2 on the Walkman, 2 written"),
            "{logs}"
        );
        assert_eq!(
            both.on_player("/sd/Road.m3u"),
            "#EXTM3U\nNew/Album/1.flac\nSAME/Album/1.flac\n"
        );
        assert!(both
            .on_player("/sd/.walkman-sync-playlists.json")
            .contains("Road.m3u"));

        fs::remove_file(both.dir.path().join("playlists/Old.m3u8")).unwrap();
        let logs = synced(&mut both.wifi);
        assert!(
            logs.contains("1 on the Walkman, 0 written, 1 removed"),
            "{logs}"
        );
        assert!(both.walkman.file("/sd/Old.m3u").is_none());
        assert_eq!(both.on_player("/sd/Theirs.m3u"), "mine");
        assert_eq!(both.on_player("/sd/Mix.m3u8").len(), 3);

        // a source that was not read drops none
        write_playlist_files(&both.wifi, &LibraryPlan::default());
        assert!(both.walkman.file("/sd/Road.m3u").is_some());
    }
}

fn from_navidrome(name: &str, tracks: &[&str]) -> LibraryPlan {
    LibraryPlan {
        remote_playlists: Some(vec![RemotePlaylist {
            name: name.into(),
            id: "1".into(),
            file_name: format!("{name}.m3u8"),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
        }]),
        ..LibraryPlan::default()
    }
}

#[test]
fn a_playlist_of_somebody_else_stays() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    both.walkman.put("/sd/Late.m3u", b"mine");
    confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    let logs = write_playlist_files(&both.wifi, &from_navidrome("Late", &["A/1.flac"]));
    assert!(
        logs.join("\n").contains("another playlist of that name"),
        "{logs:?}"
    );
    assert_eq!(both.on_player("/sd/Late.m3u"), "mine");
    let none = LibraryPlan {
        remote_playlists: Some(vec![]),
        ..LibraryPlan::default()
    };
    write_playlist_files(&both.wifi, &none);
    assert_eq!(both.on_player("/sd/Late.m3u"), "mine");
}

/// A stock Walkman gets the same playlist files by cable.
#[test]
fn playlists_from_one_way_are_known_to_the_other() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let profile = both.cable.settings.active_profile_mut();
    profile.wifi_serial = both.walkman.serial.clone();
    profile.wifi_address = both.walkman.address.clone();
    let player = both.dir.path().join("player");
    write_playlist_files(&both.cable, &from_navidrome("Late", &["A/1.flac"]));
    let record = ".walkman-sync-playlists.json";
    for file in ["Late.m3u", record] {
        let path = format!("/sd/{file}");
        both.walkman
            .put(&path, &fs::read(player.join(file)).unwrap());
    }
    confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    write_playlist_files(&both.wifi, &from_navidrome("Late", &["B/2.flac"]));
    assert_eq!(both.on_player("/sd/Late.m3u"), "#EXTM3U\nB/2.flac\n");
    write_playlist_files(&both.wifi, &from_navidrome("Early", &["B/2.flac"]));
    assert!(both.walkman.file("/sd/Late.m3u").is_none());

    fs::remove_file(player.join("Late.m3u")).unwrap();
    both.plug_in();
    write_playlist_files(&both.cable, &from_navidrome("Other", &["B/2.flac"]));
    assert!(!player.join("Early.m3u").exists());
    assert!(player.join("Other.m3u").exists());
}

/// A song that has another name in the library now is moved on the player.
#[test]
fn a_renamed_song_is_moved_and_not_sent() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let config = &mut both.wifi;
    confirmed::scan(config, &mut |_, _, _| {});
    let sd = config.dest_drive();
    let job = CopyJob {
        src: "/nowhere/1.flac".into(),
        dst: storage::join(&sd, &["Kept/Album/01.flac"]),
        rel_path: "Kept/Album/01.flac".into(),
        transfer_bytes: 9,
        content_key: "k".into(),
        adopt_from: storage::join(&sd, &["Gone/Album/1.flac"]),
        op: CopyOp::Adopt,
        ..CopyJob::default()
    };
    let moved = execute_copies(config, &[job], &mut |_, _, _| {});
    assert_eq!((moved.copied, moved.failed), (1, 0), "{:?}", moved.logs);
    assert_eq!(
        both.walkman.file("/sd/Kept/Album/01.flac"),
        Some(vec![1; 9])
    );
    assert!(both.walkman.file("/sd/Gone/Album/1.flac").is_none());
    let record = both.on_player("/sd/.sony-sync-manifest.tsv");
    assert!(record.contains("Kept/Album/01.flac\t9"), "{record}");
}

#[test]
fn a_long_copy_is_told_before_it_starts() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let big = both.dir.path().join("library/New/Album/2.flac");
    write(&big, b"");
    // the free space of the stand-in, 1 GB, is too little for an hour
    let logs = |config: &mut AppConfig| confirmed::preview(config, 0, &mut |_, _, _| {}).logs;
    assert!(!logs(&mut both.wifi)
        .join("\n")
        .contains("over Wi-Fi that takes"));
    let _ = both.wifi.refresh_drives();
    let report = confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    let job = CopyJob {
        transfer_bytes: 20_000_000_000,
        ..CopyJob::default()
    };
    let said = preview_sync(&both.wifi, &report, &[job], None, &mut |_, _, _| {});
    let said = said.logs.join("\n");
    assert!(said.contains("about 2 hours"), "{said}");
}

#[test]
fn plugged_in_the_cable_is_used() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let _ = both.wifi.refresh_drives();
    assert!(both.wifi.sd_drive().starts_with("musicos://"));
    let player = both.cable.internal_drive();
    both.wifi.settings.active_profile_mut().internal_drive = player.clone();
    let _ = both.wifi.refresh_drives();
    assert_eq!(both.wifi.settings.over_wifi, OverWifi::Unasked);
    assert_eq!(both.wifi.internal_drive(), player);
}

#[test]
fn one_that_is_away_is_said_so_and_its_address_is_never_saved() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let _ = both.wifi.refresh_drives();
    let file = both.dir.path().join("sync.json");
    both.wifi.settings.save_to(&file).unwrap();
    assert!(!fs::read_to_string(&file).unwrap().contains("musicos://"));

    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = nobody.local_addr().unwrap().to_string();
    drop(nobody);
    let profile = both.wifi.settings.active_profile_mut();
    profile.wifi_serial = "nobody-has-this".into();
    profile.wifi_address = address;
    let field = walkman_field("nobody-has-this");
    let file = both.dir.path().join("credentials.json");
    both.wifi.credentials.store_in(&file, &field, "t").unwrap();
    let _ = both.wifi.refresh_drives();
    let why = both.wifi.target_refusal().unwrap();
    assert!(why.contains("not reached over Wi-Fi"), "{why}");
    assert!(both.wifi.settings.notices[0].contains("Wi-Fi"));
}

#[test]
fn a_full_walkman_with_a_full_trash_says_so() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    // larger than the stand-in's free space, and nothing on the disk
    let big = both.dir.path().join("library/New/Album/2.flac");
    write(&big, b"");
    let file = fs::File::options().write(true).open(&big).unwrap();
    file.set_len((1 << 30) + 1).unwrap();
    let profile = both.wifi.settings.active_profile_mut();
    profile.sd_max_gb = 3.0;
    let preview = confirmed::preview(&mut both.wifi, 0, &mut |_, _, _| {});
    let logs = preview.logs.join("\n");
    assert!(logs.contains("trash holds 2.00 GB now"), "{logs}");
    assert!(!logs.contains("+ New/Album/2.flac"), "{logs}");
    // what is on it already needs no room
    assert!(!logs.contains("- Same/Album/1.flac"), "{logs}");
}

/// What a sync takes off stays in the trash, so it makes no room.
#[test]
fn removed_songs_make_no_room_over_wifi() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let sparse = |path: &Path, size: u64| {
        write(path, b"");
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_len(size).unwrap();
    };
    // 1 GB is free, half of which is kept so
    let library = both.dir.path().join("library");
    sparse(&library.join("New/Album/2.flac"), 400 << 20);
    sparse(&library.join("Newer/Album/1.flac"), 400 << 20);
    // an older copy of a song that cannot be replaced now
    sparse(&library.join("Changed/Album/1.flac"), 700 << 20);
    both.wifi.settings.active_profile_mut().sd_max_gb = 0.0;
    let preview = confirmed::preview(&mut both.wifi, 0, &mut |_, _, _| {});
    let (copies, removed) = changes(&both.wifi, &preview.report);
    let new = |song: &str| copies.iter().any(|c| c.contains(song));
    assert!(new("New/Album/2.flac") && !new("Newer"), "{copies:?}");
    assert!(!new("Changed"), "{copies:?}");
    assert!(
        !removed.iter().any(|r| r.contains("Changed")),
        "{removed:?}"
    );
    let plan = preview.report.plan.as_ref().unwrap();
    assert_eq!(plan.no_room, 1100 << 20);
    let logs = preview.logs.join("\n");
    assert!(logs.contains("1.07 GB left out"), "{logs}");
}

#[test]
fn another_card_is_said_and_kept_apart_in_the_catalog() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    // the usual card, by cable: none of its songs are on the one in now
    let card = both.dir.path().join("card");
    for n in 0..4 {
        write(&card.join(format!("Usual/Album/{n}.flac")), b"song");
    }
    let serial = format!("usual-{}", both.walkman.serial);
    write(&card.join(".sony-sync-serial"), serial.as_bytes());
    let card = card.to_string_lossy().into_owned();
    let profile = both.cable.settings.active_profile_mut();
    profile.sd_drive.clone_from(&card);
    profile.dest = "sd".into();
    confirmed::scan(&mut both.cable, &mut |_, _, _| {});
    let kind = crate::catalog::KIND_SD;
    let songs = || {
        let cat = crate::catalog::Catalog::open(None).unwrap();
        cat.files_for(kind, Some(&card)).len()
    };
    assert_eq!(songs(), 4);

    both.wifi.settings.active_profile_mut().sd_serial = storage::serial(&card);
    let preview = confirmed::preview(&mut both.wifi, 0, &mut |_, _, _| {});
    let logs = preview.logs.join("\n");
    assert!(logs.contains("Another SD card"), "{logs}");
    assert_eq!(songs(), 4, "the usual card's songs are still known");
}

/// In USB storage mode it answers over Wi-Fi, but has no storage.
#[test]
fn plugged_in_after_pairing_it_is_found_by_its_cable() {
    let mut both = Both::new(Fault::NoStorage, PlayerKind::Stock);
    let config = &mut both.wifi;
    assert!(!config.look_on_wifi(false));
    assert!(config.settings.wifi_route().is_none());
    assert_eq!(config.settings.notices.len(), 1);
    // with a player on USB, that one is what matters
    let player = both.cable.internal_drive();
    let device = DetectedDevice::new(&player, "", PlayerKind::Stock);
    config.detected = vec![device];
    config.settings.notices.clear();
    assert!(!config.look_on_wifi(false));
    assert!(config.settings.notices.is_empty());
}

#[test]
fn chosen_under_devices_the_cable_is_used_at_once() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let config = &mut both.wifi;
    let _ = config.refresh_drives();
    assert!(config.settings.wifi_route().is_some());
    let player = both.cable.internal_drive();
    let device = DetectedDevice::new(&player, "", PlayerKind::Stock);
    let profile = config.settings.active_profile_mut();
    profile.internal_serial.clone_from(&device.internal_serial);
    profile.dest = "auto".into();
    config.select_device(&device);
    assert!(config.settings.wifi_route().is_none());
    assert_eq!(config.dest_drive(), player);
}

/// What the player keeps open for a while would keep the next sync out.
#[test]
fn what_a_cut_off_sync_left_open_is_closed_by_the_next() {
    let mut both = Both::new(Fault::LeavesMidway, PlayerKind::Stock);
    // removals are changes too: it goes in the first song
    cut_off(&mut both.wifi);
    assert!(both.walkman.session_open() && both.walkman.upload_open());
    both.walkman.now(Fault::None);
    player::expect(&both.walkman.serial);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert!(!both.walkman.session_open() && !both.walkman.upload_open());
    nothing_to_do(&mut both.wifi);
}

#[test]
fn a_full_card_is_said_once() {
    let mut both = Both::new(Fault::FullCard, PlayerKind::Stock);
    let before = both.walkman.files();
    let logs = cut_off(&mut both.wifi);
    assert!(logs.contains("Empty its trash"), "{logs}");
    assert!(!logs.contains("507"), "{logs}");
    let asked = both.walkman.asked();
    let tried = asked
        .iter()
        .filter(|a| a.starts_with("DELETE /api/v1/files"));
    assert_eq!(tried.count(), 1);
    assert_eq!(both.walkman.files(), before);

    let config = &mut both.wifi;
    let report = confirmed::scan(config, &mut |_, _, _| {});
    let shown = report.stale_files.iter().map(|r| storage::fold_rel(r));
    let shown = shown.collect();
    let Ok(cleaned) = confirmed::cleanup(config, &shown, &mut |_, _, _| {}) else {
        panic!("not as shown");
    };
    assert!(cleaned.stopped);
}

/// By cable macOS writes "R.E.M." with a stand-in for the last dot.
#[cfg(not(windows))]
#[test]
fn songs_whose_names_a_card_cannot_hold_stay_and_arrive() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    both.song("R.E.M./Out/1.flac", 30);
    both.song("Who?/A: B/2.flac", 31);
    both.walkman.put("/sd/R.E.M\u{f029}/Out/1.flac", &[3; 30]);
    both.list("Dots.m3u8", &["R.E.M./Out/1.flac"]);
    let logs = synced(&mut both.wifi);
    let old = "/sd/R.E.M\u{f029}/Out/1.flac";
    assert!(both.walkman.file(old).is_some(), "{logs}");
    assert!(!both.walkman.trashed().contains(&old.to_string()));
    let new = "/sd/Who\u{f025}/A\u{f022} B/2.flac";
    assert_eq!(both.walkman.file(new), Some(vec![3; 31]), "{logs}");
    let list = both.on_player("/sd/Dots.m3u");
    assert_eq!(list, "#EXTM3U\nR.E.M\u{f029}/Out/1.flac\n");
    nothing_to_do(&mut both.wifi);
}

/// The card takes both names for one folder.
#[test]
fn a_song_whose_accented_capital_changed_stays() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    both.song("\u{e9}mile/\u{e9}t\u{e9}/1.flac", 30);
    both.song("\u{e9}mile/\u{e9}t\u{e9}/2.flac", 31);
    both.walkman
        .put("/sd/\u{c9}mile/\u{c9}t\u{e9}/1.flac", &[3; 30]);
    both.walkman
        .put("/sd/\u{c9}mile/\u{c9}t\u{e9}/2.flac", &[4; 9]);
    let logs = synced(&mut both.wifi);
    for (song, size) in [("1", 30), ("2", 31)] {
        let path = format!("/sd/\u{e9}mile/\u{e9}t\u{e9}/{song}.flac");
        assert_eq!(both.walkman.file(&path), Some(vec![3; size]), "{logs}");
    }
    let trashed = both.walkman.trashed();
    assert!(!trashed.iter().any(|p| p.contains("mile")), "{trashed:?}");
    nothing_to_do(&mut both.wifi);
}

/// A move whose song could then not be sent either.
#[test]
fn the_old_file_of_a_failed_move_stays() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let config = &mut both.wifi;
    let report = confirmed::scan(config, &mut |_, _, _| {});
    let sd = config.dest_drive();
    let job = CopyJob {
        src: "/nowhere/1.flac".into(),
        // a file is where its folder should be
        dst: storage::join(&sd, &["Mix.m3u8\\..", "1.flac"]),
        rel_path: "Mix.m3u8/../1.flac".into(),
        adopt_from: storage::join(&sd, &["Gone/Album/1.flac"]),
        op: CopyOp::Adopt,
        ..CopyJob::default()
    };
    let plan = LibraryPlan::default();
    let stale = vec!["Gone/Album/1.flac".to_string()];
    let done = super::sync_files(
        config,
        &report,
        &plan,
        &[job],
        &stale,
        vec![],
        &mut |_, _, _| {},
    );
    assert_eq!(done.failed, 1, "{:?}", done.logs);
    assert!(both.walkman.file("/sd/Gone/Album/1.flac").is_some());
    assert!(both.walkman.trashed().is_empty());
}

/// The service cannot reach a name with the accent apart: that is said.
#[test]
fn an_old_file_that_cannot_be_removed_is_told() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    both.walkman.put("/sd/Cafe\u{301}/1.flac", b"song");
    let config = &mut both.wifi;
    confirmed::scan(config, &mut |_, _, _| {});
    let sd = config.dest_drive();
    assert!(storage::exists(&storage::join(&sd, &["Caf\u{e9}/1.flac"])));
    let stale = ["Caf\u{e9}/1.flac".to_string()];
    let done = super::copy::cleanup_stale_files(config, &stale, false, false, &mut |_, _, _| {});
    assert!(done.logs.join("\n").contains("by cable"), "{:?}", done.logs);
}

#[test]
fn a_playlist_has_the_name_it_has_by_cable() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    let mut plan = LibraryPlan {
        library_playlists_read: true,
        ..LibraryPlan::default()
    };
    let tracks = vec!["A/1.flac".to_string()];
    plan.playlist.insert("What now?.m3u8".into(), tracks);
    write_playlist_files(&both.wifi, &plan);
    write_playlist_files(&both.cable, &plan);
    let name = "What now_.m3u";
    let by_cable = fs::read_to_string(both.dir.path().join("player").join(name)).unwrap();
    assert_eq!(both.on_player(&format!("/sd/{name}")), by_cable);
}

/// The record a sync by cable keeps still has it, and must not decide.
#[test]
fn a_list_of_the_user_that_took_a_dropped_name_stays_by_cable() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let profile = both.cable.settings.active_profile_mut();
    profile.wifi_serial = both.walkman.serial.clone();
    let player = both.dir.path().join("player");
    write_playlist_files(&both.cable, &from_navidrome("Road", &["A/1.flac"]));
    for file in ["Road.m3u", ".walkman-sync-playlists.json"] {
        let path = format!("/sd/{file}");
        let text = fs::read(player.join(file)).unwrap();
        both.walkman.put(&path, &text);
    }
    confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    write_playlist_files(&both.wifi, &from_navidrome("Other", &["A/1.flac"]));
    assert!(both.walkman.file("/sd/Road.m3u").is_none());
    both.walkman.put("/sd/Road.m3u", b"mine");
    both.plug_in();
    write_playlist_files(&both.cable, &from_navidrome("Third", &["A/1.flac"]));
    let kept = fs::read_to_string(player.join("Road.m3u")).unwrap();
    assert_eq!(kept, "mine");
    assert!(!player.join("Other.m3u").exists());
    // from then on both records say the same
    let record = fs::read_to_string(player.join(".walkman-sync-playlists.json")).unwrap();
    assert!(
        !record.contains("dropped") && !record.contains("Road"),
        "{record}"
    );
}

const LARGE: usize = 900_000;

/// With three large songs to copy.
fn with_large_songs(fault: Fault) -> Both {
    let both = Both::new(fault, PlayerKind::Stock);
    for n in 0..3 {
        both.song(&format!("Large/Album/{n}.flac"), LARGE + n);
    }
    both
}

fn assert_large_songs(both: &Both) {
    for n in 0..3 {
        let song = both.walkman.file(&format!("/sd/Large/Album/{n}.flac"));
        assert!(song == Some(vec![3; LARGE + n]), "{n}");
    }
}

/// Bytes that came twice: all that came, less the large songs. What else is
/// sent is small.
fn sent_again(both: &Both) -> usize {
    both.walkman.received().saturating_sub(3 * LARGE)
}

const PIECE: usize = 256 * 1024;

/// The Wi-Fi is gone for a moment, the player restarts, or it gets another
/// address, each in the middle of a song.
#[test]
fn a_sync_goes_on_when_the_player_is_back() {
    for fault in [Fault::Blinks, Fault::Restarts, Fault::Moves] {
        let mut both = with_large_songs(fault);
        let logs = synced(&mut both.wifi);
        assert!(!logs.contains("failed"), "{fault:?}: {logs}");
        assert!(!logs.contains("not copied"), "{fault:?}: {logs}");
        assert_large_songs(&both);
        let again = sent_again(&both);
        if fault == Fault::Restarts {
            assert!(again > PIECE, "it had forgotten the song: {again}");
        } else {
            assert!(again < PIECE, "{fault:?}: {again} bytes sent twice");
        }
        assert!(!both.walkman.session_open() && !both.walkman.upload_open());
        nothing_to_do(&mut both.wifi);
        if fault == Fault::Moves {
            // and that is where it is looked for first the next time
            let _ = both.wifi.refresh_drives();
            let saved = both.wifi.settings.active_profile().unwrap();
            assert_eq!(saved.wifi_address, both.walkman.next);
        }
    }
}

/// Each change is made, and the app does not hear of it.
#[test]
fn a_lost_answer_does_no_harm() {
    let mut both = with_large_songs(Fault::LosesAnswers);
    both.song("\u{e9}mile/1.flac", 30);
    both.walkman.put("/sd/\u{c9}mile/1.flac", &[3; 30]);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert!(!logs.contains("not copied"), "{logs}");
    assert_large_songs(&both);
    assert!(sent_again(&both) < PIECE, "{}", sent_again(&both));
    assert!(both.walkman.file("/sd/\u{e9}mile/1.flac").is_some());
    let files = both.walkman.files();
    assert!(!files.iter().any(|f| f.contains("renaming")), "{files:?}");
    assert!(!both.walkman.session_open() && !both.walkman.upload_open());
    assert_eq!(both.walkman.trashed().len(), 3);
    nothing_to_do(&mut both.wifi);
}

/// The player waits for a file whose address the app never got: only that one
/// has to wait for the next sync.
#[test]
fn a_file_whose_announcement_was_lost_fails_alone() {
    let mut both = with_large_songs(Fault::LosesUpload);
    let logs = synced(&mut both.wifi);
    let failed: Vec<&str> = logs.lines().filter(|l| l.contains("failed")).collect();
    assert_eq!(failed.len(), 1, "{logs}");
    assert!(failed[0].contains("Sync again in 10 minutes"), "{logs}");
}

#[test]
fn the_next_sync_goes_on_with_a_cut_off_song() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    let logs = cut_off(&mut both.wifi);
    assert!(logs.contains("was not back after"), "{logs}");
    assert!(both.walkman.upload_open());
    both.walkman.now(Fault::None);
    player::expect(&both.walkman.serial);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_large_songs(&both);
    assert!(sent_again(&both) < PIECE, "{}", sent_again(&both));
    nothing_to_do(&mut both.wifi);
}

/// It was changed in between: what the player has of the old one is no use.
#[test]
fn a_cut_off_song_that_changed_is_sent_anew() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    cut_off(&mut both.wifi);
    for n in 0..3 {
        let song = both
            .dir
            .path()
            .join(format!("library/Large/Album/{n}.flac"));
        write(&song, &vec![4; LARGE + n]);
    }
    both.walkman.now(Fault::None);
    player::expect(&both.walkman.serial);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    for n in 0..3 {
        let song = both.walkman.file(&format!("/sd/Large/Album/{n}.flac"));
        assert!(song == Some(vec![4; LARGE + n]), "{n}");
    }
}

/// USB storage switched on, or another card in when the player is back: what
/// was planned does not hold for that.
#[test]
fn a_sync_stops_at_once_when_the_storage_is_another() {
    for (fault, why) in [
        (Fault::UsbOn, "in use by USB"),
        (Fault::OtherCard, "changed since it was looked at"),
    ] {
        let mut both = with_large_songs(fault);
        let logs = cut_off(&mut both.wifi);
        assert!(logs.contains(why), "{fault:?}: {logs}");
        assert_eq!(logs.matches("Stopped: ").count(), 1, "{logs}");
        let all = 3 * LARGE;
        assert!(both.walkman.received() < all, "{fault:?}: it went on");
    }
}

#[test]
fn the_screen_can_tell_that_a_sync_waits() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    let serial = both.walkman.serial.clone();
    let folder = format!("musicos://{serial}/sd");
    assert!(!player::is_waited_for(&serial));
    let sync = std::thread::spawn(move || {
        cut_off(&mut both.wifi);
        both
    });
    let mut waited = false;
    while !sync.is_finished() {
        if player::is_waited_for(&serial) {
            waited = true;
            // the space is asked for meanwhile, and does not end the sync
            let space = storage::disk_usage(&folder);
            // or it has ended by now
            let waits = player::is_waited_for(&serial);
            assert!(space.is_some() || !waits);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    sync.join().unwrap();
    assert!(waited);
    assert!(!player::is_waited_for(&serial));
}

/// Another device has its old address, and says 404 to every question.
#[test]
fn what_a_printer_says_is_not_taken_for_the_players_word() {
    let mut both = with_large_songs(Fault::GivesWay);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_eq!(both.walkman.trashed().len(), 3, "{logs}");
    assert_large_songs(&both);
    nothing_to_do(&mut both.wifi);
}

#[test]
fn a_session_that_could_not_be_ended_keeps_no_sync_out() {
    let mut both = with_large_songs(Fault::LeavesAtEnd);
    cut_off(&mut both.wifi);
    assert_large_songs(&both);
    assert!(both.walkman.session_open());
    again(&both);
    synced(&mut both.wifi);
    assert!(!both.walkman.session_open());
}

/// It answers again, and the app looks for it at once.
fn again(both: &Both) {
    both.walkman.now(Fault::None);
    player::expect(&both.walkman.serial);
}

#[test]
fn the_record_is_saved_though_an_answer_was_lost() {
    let mut both = with_large_songs(Fault::LosesRecord);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("could not be saved"), "{logs}");
    let record = both.on_player(&format!("/sd/{RECORD}"));
    assert!(!record.contains("Gone"), "{record}");
    assert_eq!(record.matches("Large").count(), 3, "{record}");
    let files = both.walkman.files();
    assert!(!files.iter().any(|f| f.contains(".new")), "{files:?}");
}

#[test]
fn a_cut_off_song_that_is_not_wanted_any_more_is_dropped() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    cut_off(&mut both.wifi);
    fs::remove_dir_all(both.dir.path().join("library/Large")).unwrap();
    again(&both);
    synced(&mut both.wifi);
    assert!(!both.walkman.upload_open());
}

/// The player takes two files at a time: one was kept, and somebody has the other.
#[test]
fn a_kept_song_makes_room_for_another() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    cut_off(&mut both.wifi);
    both.walkman.hold("/sd/Other/1.flac");
    again(&both);
    both.song("Another/Album/1.flac", 40);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_large_songs(&both);
    assert!(both.walkman.file("/sd/Another/Album/1.flac").is_some());
}

#[test]
fn a_song_the_player_forgot_halfway_starts_again() {
    let mut both = with_large_songs(Fault::Forgets);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_large_songs(&both);
    assert!(sent_again(&both) > PIECE);
    nothing_to_do(&mut both.wifi);
}

/// What was begun with the old token cannot be gone on with, nor dropped.
#[test]
fn a_song_from_before_pairing_anew_does_not_stop_the_sync() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    cut_off(&mut both.wifi);
    both.walkman.pair_anew();
    again(&both);
    let logs = synced(&mut both.wifi);
    let failed: Vec<&str> = logs.lines().filter(|l| l.contains("failed")).collect();
    assert_eq!(failed.len(), 1, "{logs}");
    assert!(failed[0].contains("Sync again in 10 minutes"), "{logs}");
}

#[test]
fn two_lost_answers_do_not_keep_the_app_out_by_its_own_session() {
    let mut both = with_large_songs(Fault::LosesBegin);
    synced(&mut both.wifi);
    assert_large_songs(&both);
    assert!(!both.walkman.session_open());
}

/// The player lets nobody remove or move what is being replaced.
#[test]
fn a_song_that_was_being_replaced_can_be_removed() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    for n in 0..3 {
        let old = format!("/sd/Large/Album/{n}.flac");
        both.walkman.put(&old, &[1; 50]);
    }
    cut_off(&mut both.wifi);
    assert!(both.walkman.upload_open());
    fs::remove_dir_all(both.dir.path().join("library/Large")).unwrap();
    again(&both);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("not removed"), "{logs}");
    let files = both.walkman.files();
    assert!(!files.iter().any(|f| f.contains("Large")), "{files:?}");
}

#[test]
fn a_cut_off_song_whose_capitals_changed_is_sent_anew() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    cut_off(&mut both.wifi);
    let library = both.dir.path().join("library");
    fs::rename(library.join("Large"), library.join("between")).unwrap();
    fs::rename(library.join("between"), library.join("LARGE")).unwrap();
    again(&both);
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    let there = both.walkman.files();
    let there = there.iter().filter(|f| f.starts_with("/sd/LARGE/"));
    assert_eq!(there.count(), 3, "{logs}");
}

/// On the real one the playlists were asked for after that, and waited for too.
#[test]
fn a_player_that_stays_away_is_waited_for_once() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    both.list("Waits.m3u8", &["Large/Album/0.flac"]);
    cut_off(&mut both.wifi);
    let waits = player::WAITS.lock().unwrap();
    let ours = waits.iter().filter(|s| **s == both.walkman.serial);
    assert_eq!(ours.count(), 1);
}

/// The song that was replaced before the player went away, and those removed.
#[test]
fn the_next_sync_adds_what_the_record_lacks() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    let record = format!("/sd/{RECORD}");
    let old = both.on_player(&record);
    both.walkman.put("/sd/A/Album/1.flac", &[1; 50]);
    let line = "A/Album/1.flac\t50\t1.0\t50\t\n";
    both.walkman.put(&record, format!("{old}{line}").as_bytes());
    both.song("A/Album/1.flac", 40);
    cut_off(&mut both.wifi);
    assert_eq!(both.walkman.file("/sd/A/Album/1.flac"), Some(vec![3; 40]));
    assert!(both.on_player(&record).contains("A/Album/1.flac\t50\t"));
    again(&both);
    synced(&mut both.wifi);
    let now = both.on_player(&record);
    let line = now.lines().find(|l| l.starts_with("A/Album/1.flac"));
    let fields: Vec<&str> = line.expect(&now).split('\t').collect();
    assert_eq!((fields[1], fields[3]), ("40", "40"), "{now}");
    // and nothing is left to add
    let before = both.walkman.asked().len();
    synced(&mut both.wifi);
    let asked = both.walkman.asked().split_off(before);
    assert!(!asked.iter().any(|a| a.contains("uploads")), "{asked:?}");
}

/// All songs were sent, and only the record was not: there is nothing to copy.
#[test]
fn a_record_that_was_not_saved_at_all_is_sent_by_itself() {
    let mut both = Both::new(Fault::LeavesInRecord, PlayerKind::Stock);
    let record = format!("/sd/{RECORD}");
    cut_off(&mut both.wifi);
    assert!(!both.on_player(&record).contains("New/Album/1.flac"));
    again(&both);
    nothing_to_do(&mut both.wifi);
    synced(&mut both.wifi);
    let now = both.on_player(&record);
    assert!(now.contains("New/Album/1.flac\t6"), "{now}");
}

#[test]
fn a_preview_outlasts_a_moment_without_wifi() {
    let mut both = Both::new(Fault::BlinksInList, PlayerKind::Stock);
    let report = confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    let (copies, removed) = changes(&both.wifi, &report);
    assert_eq!((copies.len(), removed.len()), (3, 3));
    assert!(both.walkman.changed_nothing(), "{:?}", both.walkman.asked());
}

#[test]
fn a_preview_says_so_when_the_player_stays_away() {
    let mut both = Both::new(Fault::LeavesInList, PlayerKind::Stock);
    let began = std::time::Instant::now();
    let report = confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    assert!(report.plan.is_none());
    assert!(!report.blocked.is_empty());
    assert!(began.elapsed().as_secs() < 10);
}

// ── likes ──────────────────────────────────────────────────────

const LIKED: &str = "/sd/Liked Songs.m3u";

fn liked(title: &str) -> (String, TrackMeta) {
    let meta = TrackMeta {
        artist: "Band".into(),
        title: title.into(),
        when: 0,
    };
    (track_key("Band", title), meta)
}

impl Both {
    /// The app's likes, with a memory of their own. The songs are named by their
    /// folder, and all by one band.
    fn likes(&self, config: &AppConfig) -> Session {
        let mut session = Session::with_loves(config, None);
        session.listenbrainz = None;
        session.config.listenbrainz_enabled = false;
        session.config.musicbee_export_playlist = false;
        session.state = State::load(&self.dir.path().join("likes.json"));
        let songs = IN_LIBRARY.iter().filter(|(rel, _)| rel.ends_with(".flac"));
        // a folder on Windows has the stand-in for the question mark
        let what_now = crate::musicos::names::in_library("What now\u{f025}/Album/1.flac");
        let songs = songs
            .map(|(rel, _)| *rel)
            .chain([what_now.as_str(), "Émile/Album/1.flac"]);
        let entries = songs.map(|rel| Entry {
            rel_path: rel.into(),
            artist: "Band".into(),
            title: rel.split('/').next().unwrap().replace('\u{f025}', "?"),
            album: String::new(),
            track_no: 1,
            folder: 0,
        });
        session.index = Some(LibraryIndex::from_entries(entries.collect()).into());
        session
    }

    fn likes_are(&self, titles: &[&str]) {
        let mut state = State::load(&self.dir.path().join("likes.json"));
        state.liked = titles.iter().map(|t| liked(t)).collect();
        state.save().unwrap();
    }

    fn liked_now(&self) -> Vec<String> {
        let state = State::load(&self.dir.path().join("likes.json"));
        state.liked.into_values().map(|m| m.title).collect()
    }

    /// Reads and applies the likes, as the Likes screen does.
    fn apply(&self, config: &mut AppConfig) -> String {
        let _ = config.refresh_drives();
        let mut session = self.likes(config);
        session.refresh(&mut |_| {});
        let (applied, more) = apply_likes(config, &mut session, &mut |_, _, _| {});
        [applied.logs, more].concat().join("\n")
    }
}

#[test]
fn likes_are_a_playlist_that_is_read_back() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let walkman = &both.walkman;
    walkman.put("/sd/What now\u{f025}/Album/1.flac", &[1; 5]);
    let mut wifi = both.wifi.clone();
    // one of them is not on the player
    both.likes_are(&["Same", "Changed", "What now?", "New"]);
    let logs = both.apply(&mut wifi);
    assert!(logs.contains("Liked Songs.m3u — 3 track(s)"), "{logs}");
    assert_eq!(
        both.on_player(LIKED),
        "#EXTM3U\nChanged/Album/1.flac\nSame/Album/1.flac\nWhat now\u{f025}/Album/1.flac\n"
    );
    assert!(!walkman.session_open() && !walkman.upload_open());

    // nothing new: nothing is sent
    let before = walkman.asked().len();
    both.apply(&mut wifi);
    let asked = walkman.asked().split_off(before);
    assert!(!asked.iter().any(|a| a.contains("uploads")), "{asked:?}");
    assert_eq!(both.liked_now().len(), 4);

    // one was taken off the list on the Walkman, and one song was removed
    walkman.put(LIKED, b"#EXTM3U\nWhat now\xef\x80\xa5/Album/1.flac\n");
    walkman.remove("/sd/Changed/Album/1.flac");
    player::forget(&walkman.serial);
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Changed", "New", "What now?"]);
}

/// Each way knows what the other wrote and read.
#[test]
fn likes_by_cable_and_over_wifi_are_one_list() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut both.wifi.clone());
    both.apply(&mut both.wifi.clone());
    // the card's files, now by cable
    let card = both.dir.path().join("card");
    for path in both.walkman.files() {
        let file = both.walkman.file(&path).unwrap();
        write(&card.join("MUSIC").join(&path[4..]), &file);
    }
    let by_cable = || {
        let mut session = both.likes(&both.wifi);
        // not from the settings on disk, which other tests write
        session.config.device_kind = Some(PlayerKind::Stock);
        session.config.device_import = false;
        session.config.device_id = both.wifi.settings.active_device.clone();
        (session.config.internal_root, session.config.dest) = (String::new(), "sd".into());
        session.config.sd_root = card.to_string_lossy().into_owned();
        let plan = session.refresh(&mut |_| {});
        (session, plan)
    };
    let (_, plan) = by_cable();
    assert_eq!(plan.views["device"].note, "playlist matches last write");
    assert_eq!(plan.desired.len(), 2);
    // a like that was taken off it by cable is one less
    write(
        &card.join("MUSIC/Liked Songs.m3u"),
        b"#EXTM3U\nSame/Album/1.flac\n",
    );
    let (mut session, _) = by_cable();
    session.apply(false, &mut |_| {});
    assert_eq!(both.liked_now(), ["Same"]);
}

/// What Cinder's own list of likes said is not held against this one.
#[test]
fn a_walkman_with_other_software_by_cable_is_remembered_apart() {
    let both = Both::new(Fault::None, PlayerKind::Cinder);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    let session = both.likes(&wifi);
    let key = session.config.device_snapshot_key();
    assert!(key.ends_with(":wifi"), "{key}");
    assert!(!session.config.device_import);
    assert!(both.walkman.file("/sd/Mix.m3u8").is_some());
}

/// The list may have been changed on the Walkman, so it is not written over.
#[test]
fn a_list_of_likes_that_cannot_be_read_is_left() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    both.walkman.put(LIKED, b"#EXTM3U\nSame/Album/1.flac\n");
    let _ = wifi.refresh_drives();
    both.walkman.now(Fault::FileCut);
    let mut session = both.likes(&wifi);
    let plan = session.refresh(&mut |_| {});
    assert!(plan.views["device"].unread);
    let applied = session.apply(false, &mut |_| {});
    let logs = applied.logs.join("\n");
    assert!(logs.contains("left as they are"), "{logs}");
    assert_eq!(both.on_player(LIKED), "#EXTM3U\nSame/Album/1.flac\n");
    assert_eq!(both.liked_now().len(), 2);

    // when it can be, the change made there counts
    both.walkman.now(Fault::None);
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Same"]);
}

/// A list that did not get there is not taken for the one that was written.
#[test]
fn likes_that_could_not_be_written_are_said_and_kept() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    let _ = wifi.refresh_drives();
    let mut session = both.likes(&wifi);
    session.refresh(&mut |_| {});
    both.walkman.hold(LIKED);
    let (applied, _) = apply_likes(&wifi, &mut session, &mut |_, _, _| {});
    let logs = applied.logs.join("\n");
    assert!(logs.contains("Liked Songs.m3u not written"), "{logs}");
    assert!(session.state.stock_playlist_paths.is_empty());
    assert_eq!(both.liked_now().len(), 2);
}

/// Another card has a list of its own, which says nothing about the usual one.
#[test]
fn another_cards_list_unlikes_nothing() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let folder = wifi.dest_drive();
    let usual = (0..9).map(|n| format!("Other/{n}.flac")).collect();
    player::compare_card(&folder, &usual);
    assert!(storage::has_other_card(&folder));
    both.walkman.put(LIKED, b"#EXTM3U\nSame/Album/1.flac\n");
    both.apply(&mut wifi);
    assert_eq!(both.liked_now().len(), 2);
    let state = State::load(&both.dir.path().join("likes.json"));
    let lists: Vec<_> = state.stock_playlist_paths.keys().collect();
    assert_eq!(lists.len(), 2, "{lists:?}");
}

/// A sync writes them in its own session, before the player looks for songs.
#[test]
fn a_sync_writes_the_likes_in_its_session() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "New"]);
    let report = confirmed::scan(&mut wifi, &mut |_, _, _| {});
    let mut likes = |result: &mut SyncResult| {
        let mut session = both.likes(&wifi);
        let applied = session.apply(false, &mut |_| {});
        for line in applied.logs {
            result.log(line);
        }
    };
    let done = sync_library_with(&wifi, &report, false, &mut likes, &mut |_, _, _| {});
    assert!(!done.stopped, "{:?}", done.logs);
    // the song that this sync brought is on it
    assert_eq!(
        both.on_player(LIKED),
        "#EXTM3U\nNew/Album/1.flac\nSame/Album/1.flac\n"
    );
    let asked = both.walkman.asked();
    assert_eq!(asked.iter().filter(|a| a.contains("sync/begin")).count(), 1);
    let last = |what: &str| asked.iter().rposition(|a| a.contains(what)).expect(what);
    assert!(last("/api/v1/uploads") < last("/commit"), "{asked:#?}");
}

/// The Likes screen's session goes on when the Walkman comes or is plugged in,
/// and saving its rule saves nothing of this player.
#[test]
fn a_likes_session_follows_the_walkman() {
    let both = Both::new(Fault::None, PlayerKind::Cinder);
    let mut wifi = both.wifi.clone();
    let mut session = both.likes(&wifi);
    assert!(!session.config.sd_root.starts_with("musicos://"));
    let _ = wifi.refresh_drives();
    session.follow(&wifi);
    assert!(session.config.sd_root.starts_with("musicos://"));
    session.refresh(&mut |_| {});
    session.config.save_conflict();
    let saved = crate::paths::data_root().join("likesync.json");
    let saved = fs::read_to_string(saved).unwrap();
    assert!(
        saved.contains("conflict") && !saved.contains("musicos"),
        "{saved}"
    );
    wifi.settings.over_wifi = OverWifi::Unasked;
    session.follow(&wifi);
    assert!(!session.config.sd_root.starts_with("musicos://"));
    assert!(session.plan.is_none());
}

/// The Walkman can be used while the Likes screen is open.
#[test]
fn a_list_that_was_changed_after_it_was_read_is_left() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    both.likes_are(&["Same", "Changed", "Recorded"]);
    let mut session = both.likes(&wifi);
    session.refresh(&mut |_| {});
    let edited = "#EXTM3U\nSame/Album/1.flac\n";
    both.walkman.put(LIKED, edited.as_bytes());
    let (applied, _) = apply_likes(&wifi, &mut session, &mut |_, _, _| {});
    let logs = applied.logs.join("\n");
    assert!(logs.contains("was changed on the Walkman"), "{logs}");
    assert_eq!(both.on_player(LIKED), edited);
    // and the change counts the next time
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Recorded", "Same"]);
}

/// Put back as it was last written, while the app holds an older reading.
#[test]
fn a_like_put_back_while_the_likes_are_open_is_a_new_like() {
    for held in [false, true] {
        let both = Both::new(Fault::None, PlayerKind::Stock);
        let mut wifi = both.wifi.clone();
        both.likes_are(&["Same", "Changed"]);
        both.apply(&mut wifi);
        both.apply(&mut wifi);
        let written = both.on_player(LIKED);
        both.walkman.put(LIKED, b"#EXTM3U\nSame/Album/1.flac\n");
        let mut session = both.likes(&wifi);
        session.refresh(&mut |_| {});
        if held {
            // it is put back only after the app failed to write
            both.likes_are(&["Same", "Changed", "Recorded"]);
            session = both.likes(&wifi);
            session.refresh(&mut |_| {});
            both.walkman.hold(LIKED);
        } else {
            both.walkman.put(LIKED, written.as_bytes());
        }
        let (applied, _) = apply_likes(&wifi, &mut session, &mut |_, _, _| {});
        let logs = applied.logs.join("\n");
        let why = if held {
            "not written"
        } else {
            "was changed on"
        };
        assert!(logs.contains(why), "{logs}");
        if held {
            both.walkman.put(LIKED, written.as_bytes());
        }
        // read only: on the list, so liked
        let mut session = both.likes(&wifi);
        let plan = session.refresh(&mut |_| {});
        let (changed, _) = liked("Changed");
        assert!(plan.desired.contains_key(&changed), "{held}");
    }
}

/// So is a list that is made again after the app removed it.
#[test]
fn a_list_made_again_after_it_was_removed_is_read() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let written = both.on_player(LIKED);
    // unliked elsewhere; the one that is left is not on the player
    both.likes_are(&["New"]);
    both.apply(&mut wifi);
    assert!(both.walkman.file(LIKED).is_none());
    both.walkman.put(LIKED, written.as_bytes());
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["New", "Same"]);
}

/// Both are called WALKMAN, so the second is mounted where the first one was.
#[test]
fn likes_never_go_to_another_walkman_in_the_same_folder() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    // as the first one's settings are after a sync by cable
    let volume = both.dir.path().join("WALKMAN");
    let music = volume.join("MUSIC");
    let list = music.join("Liked Songs.m3u");
    let theirs = b"#EXTM3U\nSame/Album/1.flac\n";
    write(&list, theirs);
    write(&music.join("Same/Album/1.flac"), &[1; 10]);
    write(&music.join("Changed/Album/1.flac"), &[1; 7]);
    let marker = volume.join(".sony-sync-serial");
    write(&marker, b"the-first");
    let mut config = both.wifi.clone();
    config.settings.auto_detect_drives = true;
    let profile = config.settings.active_profile_mut();
    profile.internal_drive = music.to_string_lossy().into_owned();
    profile.internal_serial = "the-first".into();
    profile.sd_serial.clear();
    profile.dest = "internal".into();
    let active = config.settings.active_device.clone();
    both.likes_are(&["Same", "Changed"]);

    let mut session = both.likes(&config);
    assert!(!session.config.internal_root.is_empty());
    // the first one has nothing to offer on Wi-Fi, and the second one is plugged in
    write(&marker, b"the-second");
    both.walkman.now(Fault::NoStorage);
    let drive = music.to_string_lossy();
    let second = DetectedDevice::new(&drive, "", PlayerKind::Stock);
    config::PLUGGED_IN.set(Some(vec![second]));
    let _ = config.refresh_active();
    config::PLUGGED_IN.set(None);
    assert_eq!(config.settings.active_device, active);
    assert!(config.settings.wifi_route().is_none());
    session.follow(&config);
    session.config.listenbrainz_enabled = false;
    session.config.musicbee_export_playlist = false;
    let (applied, _) = apply_likes(&config, &mut session, &mut |_, _, _| {});
    assert_eq!(fs::read(&list).unwrap(), theirs, "{:?}", applied.logs);
    assert_eq!(both.liked_now().len(), 2);

    // the first one again: its likes are written by cable
    write(&marker, b"the-first");
    let mut session = both.likes(&config);
    apply_likes(&config, &mut session, &mut |_, _, _| {});
    let now = fs::read_to_string(&list).unwrap();
    assert!(now.contains("Changed/Album/1.flac"), "{now}");
}

/// Another computer, or the Walkman's web page, may write the list at any time.
#[test]
fn a_list_that_is_newer_than_the_list_of_files_is_read() {
    for name in [LIKED, "/sd/liked songs.m3u"] {
        let both = Both::new(Fault::None, PlayerKind::Stock);
        let mut wifi = both.wifi.clone();
        both.likes_are(&["Same"]);
        confirmed::scan(&mut wifi, &mut |_, _, _| {});
        both.walkman.put(name, b"#EXTM3U\nChanged/Album/1.flac\n");
        both.apply(&mut wifi);
        assert_eq!(both.liked_now(), ["Changed", "Same"], "{name}");
        let lists = both.walkman.files();
        let lists = lists.iter().filter(|f| f.to_lowercase().contains("liked"));
        assert_eq!(lists.collect::<Vec<_>>(), [name]);
    }
}

/// Listing a full card takes a Walkman 20 seconds or more.
#[test]
fn the_likes_are_read_again_without_listing_the_card() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    let walkman = &both.walkman;
    let lists = || {
        let asked = walkman.asked();
        asked.iter().filter(|a| a.ends_with("/plan")).count()
    };
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    let first = lists();
    assert!(first > 0);
    // also after the app wrote there
    let read = |wifi: &mut AppConfig| {
        let _ = wifi.refresh_drives();
        both.likes(wifi).refresh(&mut |_| {})
    };
    assert!(read(&mut wifi).views["device"].available);
    both.apply(&mut wifi);
    assert_eq!(lists(), first);

    // a list with another name, and an edit of the same length
    let list = both.on_player(LIKED);
    let edited = list.replace("Changed/Album/1.flac", "#hanged/Album/1.flac");
    walkman.remove(LIKED);
    walkman.put("/sd/liked songs.m3u", edited.as_bytes());
    let plan = read(&mut wifi);
    assert_eq!(plan.desired.len(), 1, "{:?}", plan.desired);
    assert_eq!(lists(), first);

    // something new is there
    walkman.put("/sd/Other/Album/1.flac", &[1; 3]);
    read(&mut wifi);
    assert!(lists() > first);
}

/// A file in the trash takes its space still, so nothing else shows that it is
/// gone. The song on it was not unliked.
#[test]
fn a_song_in_the_trash_is_not_unliked() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let list = both.on_player(LIKED);
    let edited = list.replace("Changed/Album/1.flac", "#hanged/Album/1.flac");
    both.walkman.put(LIKED, edited.as_bytes());
    both.walkman.trash("/sd/Changed/Album/1.flac");
    // its folder is there still
    both.walkman.put("/sd/Changed/Album/empty.txt", b"");
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Changed", "Same"]);
}

/// A long sync does not list the files again before it reads the likes.
#[test]
fn a_list_that_was_made_during_a_sync_is_read() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same"]);
    let report = confirmed::scan(&mut wifi, &mut |_, _, _| {});
    let mut likes = |_: &mut SyncResult| {
        both.walkman.put(LIKED, b"#EXTM3U\nChanged/Album/1.flac\n");
        both.likes(&wifi).apply(false, &mut |_| {});
    };
    sync_library_with(&wifi, &report, false, &mut likes, &mut |_, _, _| {});
    assert_eq!(both.liked_now(), ["Changed", "Same"]);
}

/// At the start of the app the catalog is enough, and no card is compared.
#[test]
fn the_likes_see_another_card_by_themselves() {
    let mut both = Both::new(Fault::None, PlayerKind::Stock);
    let card = both.dir.path().join("card");
    for n in 0..4 {
        write(&card.join(format!("Usual/Album/{n}.flac")), b"song");
    }
    let serial = format!("usual-{}", both.walkman.serial);
    write(&card.join(".sony-sync-serial"), serial.as_bytes());
    let card = card.to_string_lossy().into_owned();
    let profile = both.cable.settings.active_profile_mut();
    profile.sd_drive.clone_from(&card);
    profile.dest = "sd".into();
    confirmed::scan(&mut both.cable, &mut |_, _, _| {});

    let mut wifi = both.wifi.clone();
    wifi.settings.active_profile_mut().sd_serial = storage::serial(&card);
    both.likes_are(&["Same"]);
    both.apply(&mut wifi);
    let state = State::load(&both.dir.path().join("likes.json"));
    let kept: Vec<_> = state.snapshots.keys().collect();
    assert!(
        !kept.is_empty() && kept.iter().all(|k| k.ends_with(":other-card")),
        "{kept:?}"
    );
}

#[test]
fn an_accented_capital_unlikes_nothing() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.walkman.put("/sd/émile/Album/1.flac", &[1; 7]);
    both.likes_are(&["Same", "Changed", "Émile"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let list = both.on_player(LIKED);
    assert!(list.contains("émile/Album"), "{list}");
    let edited = list.replace("Changed/Album/1.flac\n", "");
    both.walkman.put(LIKED, edited.as_bytes());
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Same", "Émile"]);
}

/// Also one that came after the first syncs, and after one sync only.
#[test]
fn a_later_like_can_be_taken_off_on_the_walkman() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let before = both.on_player(LIKED);
    for syncs in [1, 3] {
        both.likes_are(&["Same", "Changed", "Recorded"]);
        for _ in 0..syncs {
            both.apply(&mut wifi);
        }
        assert!(both.on_player(LIKED).contains("Recorded"));
        both.walkman.put(LIKED, before.as_bytes());
        both.apply(&mut wifi);
        assert_eq!(both.liked_now(), ["Changed", "Same"], "{syncs}");
    }
    // unliked elsewhere, and liked again on the Walkman
    both.likes_are(&["Same"]);
    both.apply(&mut wifi);
    assert!(!both.on_player(LIKED).contains("Changed"));
    both.walkman.put(LIKED, before.as_bytes());
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Changed", "Same"]);
}

/// musicOS's own service puts the Walkman's folder in front of each song.
#[test]
fn a_list_that_musicos_saved_is_read() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let save = |tracks: &[&str]| {
        let url = format!(
            "http://{}/api/v1/playlists/Liked%20Songs",
            both.walkman.address
        );
        let token = format!("Bearer {}", StandIn::token().secret());
        let asked = ureq::put(&url).set("Authorization", &token);
        asked
            .send_json(serde_json::json!({ "tracks": tracks }))
            .unwrap();
        assert!(both.on_player(LIKED).contains("/contents_ext/MUSIC/"));
    };
    // the same songs, then one off and one on
    save(&["/sd/Same/Album/1.flac", "/sd/Changed/Album/1.flac"]);
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Changed", "Same"]);
    save(&["/sd/Same/Album/1.flac", "/sd/Recorded/Album/1 & 2%.flac"]);
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Recorded", "Same"]);
}

/// Such a folder can be another one some day: then nothing is known to be off.
#[test]
fn a_list_with_unknown_folders_unlikes_nothing() {
    let both = Both::new(Fault::None, PlayerKind::Stock);
    let mut wifi = both.wifi.clone();
    both.likes_are(&["Same", "Changed"]);
    both.apply(&mut wifi);
    both.apply(&mut wifi);
    let list = b"#EXTM3U\n/elsewhere/Same/Album/1.flac\nRecorded/Album/1 & 2%.flac\n";
    both.walkman.put(LIKED, list);
    both.apply(&mut wifi);
    assert_eq!(both.liked_now(), ["Changed", "Recorded", "Same"]);
}

/// Syncs, and calls `during` in the middle of the second large song.
fn sync_with(both: &mut Both, during: &mut dyn FnMut()) -> confirmed::Outcome {
    let config = &mut both.wifi;
    let preview = confirmed::preview(config, 0, &mut |_, _, _| {});
    let removed = preview.report.stale_files.iter();
    let shown = removed.map(|r| storage::fold_rel(r)).collect();
    let (mut began, mut told) = (None, false);
    let progress = &mut |line: &str, done: u64, _: u64| {
        if line.contains("Large/Album/1.flac") {
            let began = *began.get_or_insert(done);
            if done > began && !told {
                told = true;
                during();
            }
        }
    };
    confirmed::sync(config, &shown, None, 0, &mut |_| {}, progress)
}

#[test]
fn a_sync_that_the_user_ends_leaves_nothing_open() {
    let mut both = with_large_songs(Fault::None);
    let serial = both.walkman.serial.clone();
    assert!(!player::stop(&serial), "none runs yet");
    let mut stop = || assert!(player::stop(&serial));
    let confirmed::Outcome::CutOff(logs) = sync_with(&mut both, &mut stop) else {
        panic!("it was ended");
    };
    let logs = logs.join("\n");
    assert!(
        logs.contains("Stopped, as you asked. What was done"),
        "{logs}"
    );
    assert!(logs.contains("not copied: you stopped it"), "{logs}");
    assert!(!logs.contains("could not be saved"), "{logs}");
    assert!(!both.walkman.session_open() && !both.walkman.upload_open());
    let song = |n| both.walkman.file(&format!("/sd/Large/Album/{n}.flac"));
    assert!(song(0).is_some() && song(1).is_none() && song(2).is_none());
    // the record has what was done, and only that
    let record = both.on_player(&format!("/sd/{RECORD}"));
    assert_eq!(record.matches("Large").count(), 1, "{record}");
    assert!(!record.contains("Gone"), "{record}");
    // and it was told to look for the songs
    assert!(logs.contains("looks for the new songs by itself"), "{logs}");
    // but not that the sync is finished
    let asked = both.walkman.asked();
    let cancels = "DELETE /api/v1/sync/";
    assert!(asked.iter().any(|a| a.starts_with(cancels)), "{asked:?}");
    assert!(!asked.iter().any(|a| a.ends_with("/commit")), "{asked:?}");
    assert!(!player::stop(&serial), "it has ended");

    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_large_songs(&both);
    nothing_to_do(&mut both.wifi);
}

/// The user does not wait for a player that is gone.
#[test]
fn a_sync_that_waits_for_the_player_can_be_ended() {
    let mut both = with_large_songs(Fault::LeavesInLarge);
    let serial = both.walkman.serial.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if player::is_waited_for(&serial) {
                    player::stop(&serial);
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        let logs = cut_off(&mut both.wifi);
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!logs.contains("was not back after"), "{logs}");
    });
    again(&both);
    synced(&mut both.wifi);
    assert_large_songs(&both);
}

/// The app is gone in the middle of a song.
fn crashed() -> Both {
    let mut both = with_large_songs(Fault::None);
    let serial = both.walkman.serial.clone();
    let sync = std::panic::AssertUnwindSafe(|| {
        sync_with(&mut both, &mut || std::panic::resume_unwind(Box::new(())));
    });
    assert!(std::panic::catch_unwind(sync).is_err());
    player::crash(&serial);
    assert!(both.walkman.session_open() && both.walkman.upload_open());
    both
}

#[test]
fn what_a_crash_left_open_is_ended_when_the_player_is_found() {
    let mut both = crashed();
    let _ = both.wifi.refresh_drives();
    assert!(!both.walkman.session_open(), "before any sync");
    let logs = synced(&mut both.wifi);
    assert!(!logs.contains("failed"), "{logs}");
    assert_large_songs(&both);
    assert!(sent_again(&both) < PIECE, "it goes on with the song");
    assert!(!both.walkman.session_open() && !both.walkman.upload_open());
    nothing_to_do(&mut both.wifi);
}

/// Another copy of the app syncs: its session is none of ours to end.
#[test]
fn a_sync_of_another_copy_of_the_app_goes_on() {
    let mut both = crashed();
    let other = player::held_elsewhere(&both.walkman.serial);
    let _ = both.wifi.refresh_drives();
    assert!(both.wifi.settings.wifi_route().is_some());
    assert!(both.walkman.session_open());
    drop(other);
}

/// The player shows how far a sync is by what it was told at the start.
#[test]
fn the_player_is_told_how_much_will_come() {
    let mut both = with_large_songs(Fault::None);
    // enough for the record to be saved in between
    for n in 0..25 {
        both.song(&format!("Many/Album/{n}.flac"), 1000 + n);
    }
    // one is only given another name
    both.song("Moved/Album/1.flac", 5000);
    both.walkman.put("/sd/Old/Name/1.flac", &[3; 5000]);
    synced(&mut both.wifi);
    let begun = both.walkman.begun();
    assert_eq!(begun.len(), 1);
    let (files, bytes) = both.walkman.counted();
    assert_eq!(begun[0]["total_files"], files, "{:?}", begun[0]);
    let said = begun[0]["total_bytes"].as_u64().unwrap();
    assert!(said.abs_diff(bytes) * 100 < bytes, "{said} for {bytes}");

    // a cleanup sends nothing but the record
    both.walkman.put("/sd/Extra/1.flac", b"song");
    let report = confirmed::scan(&mut both.wifi, &mut |_, _, _| {});
    cleanup_stale(&both.wifi, &report, false, &mut |_, _, _| {});
    let begun = both.walkman.begun();
    assert_eq!(begun.len(), 2);
    let said = begun[1].as_object().unwrap();
    assert!(!said.keys().any(|k| k.starts_with("total")), "{said:?}");
}
