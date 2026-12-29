//! How every screen looks, with made-up players and music
//! (`crate::ui::snapshot`). Choose music and Podcasts have theirs beside
//! their own code.

use super::confirm::ConfirmAction;
use super::*;
use crate::settings::{Account, Choice, Info, PromptKind, SettingId};
use std::collections::{BTreeMap, HashMap};

use super::preview::{shrink_note, PreviewRow};
use super::task::{ProgressUnit, TaskKind};
use crate::credentials::Credentials;
use crate::likes::{self, SinkPlan, SourceView};
use crate::player::PlayerKind;
use crate::selection::{Mode, Rule, Selection};
use crate::song_key::TrackMeta;
use crate::sync::{
    AlbumChange, Changes, DeviceScan, FileEntry, LibraryPlan, NewFile, PlanDiff, RemovedFile,
};
use crate::ui::snapshot::{check, LARGE, SMALL};
use crate::util::clock;
use crate::walkman::DetectedDevice;
use crate::walkman::{DeviceProfile, SyncSettings};

const INTERNAL: &str = "/Volumes/WALKMAN/MUSIC";
const CARD: &str = "/Volumes/CARD/MUSIC";
const GB: u64 = 1 << 30;

fn both(name: &str, app: &App) {
    for size in [SMALL, LARGE] {
        check(name, size, |f| draw(f, app));
    }
}

fn small(name: &str, app: &App) {
    check(name, SMALL, |f| draw(f, app));
}

/// A Walkman with a card is plugged in; a WM1A and an iPod are saved.
fn app() -> App {
    let mut app = App::new();
    app.config.credentials = Credentials::default();
    app.config.settings = SyncSettings {
        source_dir: "/Volumes/MEDIA/Music".into(),
        playlist_dir: "/Volumes/MEDIA/Playlists".into(),
        excluded_albums: "Spoken Word".into(),
        active_device: "demo0001".into(),
        ..SyncSettings::default()
    };
    for (name, kind, model) in [
        ("Night Walkman", PlayerKind::Cinder, "NW-ZX300"),
        ("Desk WM1A", PlayerKind::Stock, "NW-WM1A"),
        ("Old iPod", PlayerKind::Ipod, ""),
    ] {
        let devices = &mut app.config.settings.devices;
        let serial = format!("demo000{}", devices.len() + 1);
        let profile = DeviceProfile {
            name: name.into(),
            device_kind: kind,
            model: model.into(),
            internal_serial: serial.clone(),
            ..DeviceProfile::default()
        };
        devices.insert(serial, profile);
    }
    app.config.set_internal_drive(INTERNAL);
    app.config.set_sd_drive(CARD);
    app.config.detected = Vec::new();
    app.updates = Default::default();
    app.toast.clear();
    app.drives.pretend(
        &app.config,
        true,
        &[(INTERNAL, 64 * GB, 14 * GB), (CARD, 128 * GB, 5 * GB)],
    );
    app
}

fn album(name: &str, add: u32, change: u32, rm: u32) -> AlbumChange {
    let new = |i| NewFile {
        music: true,
        rel: format!("{name}/{i}.flac"),
        bytes: 30 << 20,
    };
    AlbumChange {
        name: name.into(),
        added: (1..=add).map(new).collect(),
        replaced: (1..=change).map(new).collect(),
        removed: (1..=rm)
            .map(|i| RemovedFile {
                rel: format!("{name}/old {i}.flac"),
                bytes: 30 << 20,
                music: true,
                in_library: true,
            })
            .collect(),
        ..AlbumChange::default()
    }
}

/// The same app after a preview: some albums go on, some change, some come off.
fn previewed() -> App {
    let mut app = app();
    app.config.settings.active_profile_mut().selection = Selection {
        mode: Mode::Chosen,
        include: vec![
            Rule::Artist {
                artist: "Aurora Vale".into(),
            },
            Rule::Album {
                album: "Gone/Away".into(),
            },
        ],
        exclude: vec![Rule::Album {
            album: "Neon Orchard/Fruit Machine".into(),
        }],
        ..Selection::default()
    };
    let song = |rel: &str| FileEntry {
        rel_path: rel.into(),
        size: 30 << 20,
        ..FileEntry::default()
    };
    let mut plan = LibraryPlan {
        assignments: HashMap::from([("Aurora Vale".into(), "internal".into())]),
        source_files: HashMap::from([(
            "Aurora Vale".into(),
            (0..400).map(|i| song(&format!("{i}"))).collect(),
        )]),
        source_artists: ["Aurora Vale".into(), "夜の港".into()].into(),
        playlist: HashMap::from([("Late".into(), vec!["a".into()])]),
        ..LibraryPlan::default()
    };
    for i in 1..=12 {
        plan.why.insert(
            format!("aurora vale/night ferry/{i}.flac"),
            "artist Aurora Vale".into(),
        );
    }
    plan.why.insert(
        "夜の港/波止場にて/1.flac".into(),
        "library playlist “Late”".into(),
    );
    let report = ScanReport {
        plan: Some(plan),
        source_total_bytes: 212 * GB,
        device_scans: HashMap::from([(
            INTERNAL.into(),
            DeviceScan {
                root: INTERNAL.into(),
                files: (0..1840)
                    .map(|i| (format!("{i}.flac"), (20 << 20, 0.0)))
                    .collect(),
                ..DeviceScan::default()
            },
        )]),
        ..ScanReport::default()
    };
    let changes = Changes {
        diff: PlanDiff {
            added: vec![
                album("Aurora Vale/Night Ferry", 12, 0, 0),
                album("夜の港/波止場にて", 1, 0, 0),
            ],
            modified: vec![album("The Copper Quartet/Blue Hours", 0, 1, 1)],
            removed: vec![
                album("Neon Orchard/Fruit Machine", 0, 0, 30),
                album("Static Gardens/Overgrown", 0, 0, 11),
            ],
            unchanged: 1799,
            unchanged_bytes: 1799 * (20 << 20),
            ..PlanDiff::default()
        },
        add: 390 << 20,
        remove: 1260 << 20,
    };
    app.set_report(Some((report, changes)));
    app.plan_shown = true;
    app.podcast_note = Some(PodcastNote {
        followed: 2,
        on: 1,
        fresh: 3,
        chosen: 4,
        add: vec![PreviewRow {
            sign: "+",
            name: "The Harbour at Night · Copper & Reed".into(),
            count: "48 MB".into(),
            why: "newest".into(),
        }],
        remove: Vec::new(),
        add_bytes: 48 << 20,
        synced: true,
    });
    app.preview = app.preview_page();
    app
}

fn likes_plan() -> likes::Plan {
    let tracks = |n: usize| -> BTreeMap<String, TrackMeta> {
        let song = |i: usize| TrackMeta {
            artist: "Aurora Vale".into(),
            title: format!("Song {i}"),
            when: 0,
        };
        (0..n).map(|i| (format!("{i}"), song(i))).collect()
    };
    let view = |available, n, note: &str| SourceView {
        available,
        tracks: tracks(n),
        note: note.into(),
        ..SourceView::default()
    };
    let sink = |add: &[&str], remove: &[&str], enabled, note: &str| SinkPlan {
        add: add.iter().map(|s| s.to_string()).collect(),
        remove: remove.iter().map(|s| s.to_string()).collect(),
        enabled,
        note: note.into(),
    };
    likes::Plan {
        desired: tracks(12),
        views: BTreeMap::from([
            ("device".into(), view(true, 9, "Night Walkman")),
            ("listenbrainz".into(), view(true, 12, "demo")),
            ("musicbee".into(), view(false, 0, "not set up")),
        ]),
        sinks: BTreeMap::from([
            ("device".into(), sink(&["1", "2", "3"], &["4"], true, "")),
            ("listenbrainz".into(), sink(&[], &[], true, "")),
            ("musicbee".into(), sink(&[], &[], false, "not set up")),
        ]),
        playlist: BTreeMap::from([("Likes".into(), vec!["a".into(), "b".into()])]),
        notes: vec!["1 like is not in the library".into()],
        ..likes::Plan::default()
    }
}

#[test]
fn screens_look_dashboard() {
    let _clock = clock::stop();
    let mut app = previewed();
    app.likes.plan = Some(likes_plan());
    app.scrobble_note = "42 plays to send".into();
    app.scrobble_pending = 42;
    app.config.credentials.listenbrainz_token = "x".into();
    app.config.credentials.listenbrainz_user = "demo".into();
    app.menu = 3;
    both("dashboard", &app);

    // more is chosen than fits
    app.config.settings.active_profile_mut().internal_max_gb = 5.0;
    app.toast = "Settings saved".into();
    check("dashboard-overflow", LARGE, |f| draw(f, &app));
}

#[test]
fn screens_look_dashboard_first_time() {
    let _clock = clock::stop();
    let mut app = app();
    app.config.settings = SyncSettings::default();
    app.config.set_device_kind(PlayerKind::Ipod);
    app.drives.pretend(&app.config, false, &[]);
    small("dashboard-new", &app);
    app.usual_folder = Some("/Users/demo/Music".into());
    app.screen = Screen::Welcome;
    app.welcome_idx = 1;
    small("welcome", &app);
}

#[test]
fn screens_look_preview() {
    let _clock = clock::stop();
    let mut app = previewed();
    app.screen = Screen::Preview;
    both("preview", &app);
    app.ask(
        "Remove 412 of 3400 songs (13% of the player's music)?",
        ConfirmAction::SyncLarge,
    );
    app.confirm.note = shrink_note(true);
    app.confirm.typed = "ye".into();
    both("confirm-large-removal", &app);
}

#[test]
fn screens_look_settings() {
    let _clock = clock::stop();
    let mut app = app();
    app.open_settings();
    app.load_settings();
    // what this computer says of itself
    let loaded = app.page.loaded.as_mut().unwrap();
    for (id, value) in [
        (SettingId::Info(Info::Version), "0.0.0 · installed"),
        (SettingId::Info(Info::DataFolder), "/Users/demo/Media Ferry"),
        (
            SettingId::Info(Info::CredentialsFile),
            "/Users/demo/Media Ferry/credentials.json",
        ),
        (
            SettingId::Typed(PromptKind::MusicFolder),
            "/Volumes/MEDIA/Music",
        ),
        (
            SettingId::Typed(PromptKind::PlaylistFolder),
            "/Volumes/MEDIA/Playlists",
        ),
    ] {
        loaded.values.insert(id, value.into());
    }
    // whatever is plugged in, and whichever files are in the home folder
    loaded.facts.old_credentials = false;
    loaded.status[0].text = "folder not connected".into();
    loaded.status[0].amber = true;
    loaded.status[1].text = "Night Walkman, unplugged".into();
    loaded.status[4].text = "version 0.0.0".into();
    both("settings", &app);
    app.toast = "Saved".into();
    for (section, name) in [('2', "settings-player"), ('3', "settings-accounts")] {
        app.page.key(
            KeyCode::Char(section),
            &app.page.loaded.as_ref().unwrap().facts.clone(),
        );
        both(name, &app);
    }
    let row = settings::ROWS
        .iter()
        .find(|r| r.id == SettingId::Choice(Choice::Destination))
        .unwrap();
    app.page.choose(row, "sd");
    small("settings-list", &app);
}

#[test]
fn screens_look_text_and_likes() {
    let _clock = clock::stop();
    let mut app = app();
    app.show_text(
        "Sync — dry run",
        [
            "Plan: 13 to copy, 41 to remove",
            "",
            "+ Aurora Vale/Night Ferry/01 Slipway.flac",
            "~ The Copper Quartet/Blue Hours/02 Lantern.flac",
            "- Neon Orchard/Fruit Machine/03 Cherry.flac",
            "+ 夜の港/波止場にて/01 霧笛.flac",
            "A line too long for a small window, so that the rest of it has to go on another line below this one.",
        ]
        .map(String::from)
        .to_vec(),
    );
    both("text", &app);
    app.likes.plan = Some(likes_plan());
    app.screen = Screen::Likes;
    both("likes", &app);
}

#[test]
fn screens_look_devices() {
    let _clock = clock::stop();
    let mut app = app();
    app.config.detected = vec![
        DetectedDevice {
            internal: INTERNAL.into(),
            sd: CARD.into(),
            kind: PlayerKind::Cinder,
            label: "WALKMAN".into(),
            internal_serial: "demo0001".into(),
            total: 64 * GB,
            free: 14 * GB,
            model: "NW-ZX300".into(),
            evident_kind: Some(PlayerKind::Cinder),
            ..DetectedDevice::default()
        },
        DetectedDevice {
            internal: "/Volumes/IPOD/Music".into(),
            kind: PlayerKind::Ipod,
            label: "A PLAYER WITH A VERY LONG NAME".into(),
            internal_serial: "demo0009".into(),
            total: 160 * GB,
            free: 90 * GB,
            ..DetectedDevice::default()
        },
    ];
    app.config
        .settings
        .devices
        .get_mut("demo0002")
        .unwrap()
        .selection = Selection {
        mode: Mode::Chosen,
        include: vec![Rule::Artist {
            artist: "Aurora Vale".into(),
        }],
        ..Selection::default()
    };
    app.screen = Screen::Devices;
    app.devices_idx = 1;
    app.toast = "Copied".into();
    both("devices", &app);
}

#[test]
fn screens_look_questions() {
    let _clock = clock::stop();
    let mut app = app();
    app.screen = Screen::Prompt;
    app.prompt.label = "Music library folder".into();
    app.prompt.kind = PromptKind::MusicFolder;
    app.prompt.typed = "/Volumes/MEDIA/音楽/Library".into();
    app.prompt.cursor = 15;
    small("prompt", &app);
    // longer than the field: the end, where the caret is, stays in view
    app.prompt.typed =
        "/Volumes/MEDIA/Music/Lossless/Bought on Bandcamp/2026/Aurora Vale/Night Ferry".into();
    app.prompt.cursor = app.prompt.typed.chars().count();
    small("prompt-long", &app);
    app.prompt.typed = "/Volumes/MEDIA/音楽/Library".into();
    app.prompt.kind = PromptKind::Account(Account::ListenBrainzToken);
    app.prompt.cursor = app.prompt.typed.chars().count();
    small("prompt-secret", &app);
    app.screen = Screen::Dashboard;
    app.ask("Eject Night Walkman now?", ConfirmAction::Eject);
    small("confirm", &app);
    app.confirm.note = "The podcasts it plays are marked first. Do not unplug it before the message that it is safe, or the last files may be lost.".into();
    both("confirm-note", &app);
}

#[test]
fn screens_look_progress() {
    let clock = clock::stop();
    let mut app = app();
    app.busy = true;
    app.screen = Screen::Loading;
    let ago = |secs: u64| Some(clock.now - Duration::from_secs(secs));
    let started = Progress {
        kind: TaskKind::Other("Scanning"),
        message: "Detecting Walkman...".into(),
        started: ago(3),
        ..Progress::default()
    };
    *app.progress.lock().unwrap() = started.clone();
    small("progress-loading", &app);

    // a copy with the space it takes on the player
    let copying = Progress {
        kind: TaskKind::Sync,
        message: "Copying playlists".into(),
        lines: vec![
            "Plan: 13 to copy, 41 to remove".into(),
            "- Neon Orchard/Fruit Machine/03 Cherry.flac".into(),
            "+ Aurora Vale/Night Ferry/01 Slipway.flac".into(),
            "~ 夜の港/波止場にて/01 霧笛.flac".into(),
        ],
        unit: ProgressUnit::Bytes,
        done: 92 << 20,
        total: 150 << 20,
        ticks: 12,
        started: ago(38),
        bps: Some(6.6 * 1024.0 * 1024.0),
        eta_secs: Some(9.0),
        eta_at: ago(0),
        dest_total: 64 * GB,
        dest_projected: 58 * GB,
        probe_used: 50 * GB,
        step_at: ago(1),
        ..Progress::default()
    };
    *app.progress.lock().unwrap() = copying.clone();
    both("progress-copying", &app);
    *app.progress.lock().unwrap() = Progress {
        dest_projected: 70 * GB,
        ..copying
    };
    small("progress-overflow", &app);

    *app.progress.lock().unwrap() = Progress {
        kind: TaskKind::IndexLibrary,
        message: "library: Aurora Vale/Night Ferry".into(),
        done: 12,
        total: 400,
        ..started
    };
    check("progress-indexing", LARGE, |f| draw(f, &app));
}
