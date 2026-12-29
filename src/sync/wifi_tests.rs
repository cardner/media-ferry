//! The Preview of a Walkman on Wi-Fi, against the one of the same files by
//! cable. The player is a stand-in on this computer.

use std::fs;
use std::path::Path;

use super::confirmed;
use super::tests::{planned, test_config};
use super::*;
use crate::credentials::walkman_field;
use crate::musicos::stand_in::{Fault, StandIn};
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
        assert!(
            logs.contains("A sync would stop here: Syncing over Wi-Fi"),
            "{logs}"
        );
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

#[test]
fn no_step_of_a_sync_changes_the_player() {
    let mut both = Both::new(Fault::None, PlayerKind::Cinder);
    let config = &mut both.wifi;
    let _ = config.refresh_drives();
    let (report, lists) = planned(config);
    assert!(lists.iter().all(|l| !l.is_empty()));
    assert!(config.target_refusal().unwrap().contains("cable"));
    let synced = sync_library(config, &report, false, &mut |_, _, _| {});
    assert_eq!(synced.failed, 1, "{:?}", synced.logs);
    cleanup_stale(config, &report, false, &mut |_, _, _| {});
    index_walkman(config, &mut |_, _, _| {});
    let shown = report.stale_files.iter().map(|r| storage::fold_rel(r));
    let shown = shown.collect();
    let done = confirmed::sync(config, &shown, None, 0, &mut |_| {}, &mut |_, _, _| {});
    assert!(matches!(done, confirmed::Outcome::Stopped(why) if why.contains("cable")));
    assert!(both.walkman.changed_nothing(), "{:?}", both.walkman.asked());
    for (rel, _) in ON_PLAYER {
        assert!(both.walkman.file(&format!("/sd/{rel}")).is_some());
    }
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
