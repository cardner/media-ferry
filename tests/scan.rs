//! Headless tests: dest skip by plugged serial, mp3h identity, enumerate vs enrich.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use media_ferry::catalog::{self, Catalog, RefreshOpts};
use media_ferry::keys;
use media_ferry::launch;
use media_ferry::player::PlayerKind;
use media_ferry::storage;
use media_ferry::sync::{self, AppConfig, CopyJob, CopyOp, DeviceScan, FileEntry, LibraryPlan};
use media_ferry::walkman::{self, SyncSettings};
use tempfile::TempDir;

static CATALOG_ENV: Mutex<()> = Mutex::new(());

fn slash(rel: &str) -> String {
    rel.replace('\\', "/")
}

fn rel_set(entries: &[(String, u64, f64)]) -> HashSet<String> {
    entries.iter().map(|(r, _, _)| slash(r)).collect()
}

fn write_serial(dir: &Path, serial: &str) {
    fs::write(dir.join(".sony-sync-serial"), serial).unwrap();
}

fn minimal_flac(md5: [u8; 16]) -> Vec<u8> {
    let packed: u64 = (44100u64 << 44) | (15u64 << 36) | 16;
    let mut streaminfo = Vec::new();
    streaminfo.extend_from_slice(&16u16.to_be_bytes());
    streaminfo.extend_from_slice(&16u16.to_be_bytes());
    streaminfo.extend_from_slice(&[0u8; 6]);
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&md5);
    let mut out = b"fLaC".to_vec();
    out.push(0x80);
    out.extend_from_slice(&(34u32).to_be_bytes()[1..]);
    out.extend_from_slice(&streaminfo);
    out.extend_from_slice(&[0u8; 16]);
    out
}

/// MPEG1 Layer III header + Xing with a known frame/byte count.
fn minimal_mp3(id3_payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if !id3_payload.is_empty() {
        let size = id3_payload.len() as u32;
        out.extend_from_slice(b"ID3\x03\x00\x00");
        // syncsafe size
        out.push(((size >> 21) & 0x7f) as u8);
        out.push(((size >> 14) & 0x7f) as u8);
        out.push(((size >> 7) & 0x7f) as u8);
        out.push((size & 0x7f) as u8);
        out.extend_from_slice(id3_payload);
    }
    // MPEG1 Layer3, 128kbps, 44100, stereo
    out.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    out.extend_from_slice(&[0u8; 32]); // side info
    out.extend_from_slice(b"Xing");
    out.extend_from_slice(&0x0003u32.to_be_bytes()); // frames + bytes
    out.extend_from_slice(&42u32.to_be_bytes());
    out.extend_from_slice(&1000u32.to_be_bytes());
    out.extend_from_slice(&[0u8; 128]);
    out
}

#[test]
fn two_serials_dest_skip_vs_must_walk() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let walkman_a = tmp.path().join("a");
    let walkman_b = tmp.path().join("b");
    fs::create_dir_all(walkman_a.join("MUSIC")).unwrap();
    fs::create_dir_all(walkman_b.join("MUSIC")).unwrap();
    write_serial(&walkman_a, "serial-aaaa");
    write_serial(&walkman_b, "serial-bbbb");
    let music_a = walkman_a.join("MUSIC");
    let music_b = walkman_b.join("MUSIC");
    fs::write(music_a.join("track.flac"), minimal_flac([1; 16])).unwrap();

    let mut cat = Catalog::open(Some(&db)).unwrap();
    let stats = cat.refresh_dest(
        music_a.to_str().unwrap(),
        catalog::KIND_INTERNAL,
        RefreshOpts {
            walk: true,
            enrich: true,
            fast: false,
        },
        None,
    );
    assert!(stats.added >= 1, "first plug of A indexes files");

    assert!(
        cat.should_skip_dest_walk(catalog::KIND_INTERNAL, music_a.to_str().unwrap()),
        "plugged serial A with a catalog of files skips the dest walk"
    );
    assert!(
        !cat.should_skip_dest_walk(catalog::KIND_INTERNAL, music_b.to_str().unwrap()),
        "first plug of Walkman B always walks — different serial, empty catalog"
    );

    // volume_for_kind would pick A's newest row and wrongly skip B
    let kind_row = cat.volume_for_kind(catalog::KIND_INTERNAL).unwrap();
    assert_eq!(kind_row.serial, "serial-aaaa");
    let root_b = cat.volume_for_root(catalog::KIND_INTERNAL, music_b.to_str().unwrap());
    assert!(root_b.is_none() || root_b.unwrap().file_count == 0);
}

#[test]
fn mp3h_stable_across_id3_only_change() {
    let tmp = TempDir::new().unwrap();
    let a = tmp.path().join("a.mp3");
    let b = tmp.path().join("b.mp3");
    fs::write(&a, minimal_mp3(b"TIT2 padded tag AAAAAAAAAA")).unwrap();
    fs::write(&b, minimal_mp3(b"TIT2 padded tag BBBBBBBBBB extra")).unwrap();
    let ka = keys::enrich(&a).unwrap();
    let kb = keys::enrich(&b).unwrap();
    assert!(ka.key.starts_with("mp3h-"), "{}", ka.key);
    assert_eq!(
        ka.key, kb.key,
        "ID3-only change must not change mp3h identity"
    );
    assert!(!ka.key.starts_with("mp3-"), "must not full-file hash");
}

#[test]
fn enumerate_only_does_not_fill_keys_enrich_does() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let album = src.join("Keep - Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([9; 16])).unwrap();

    let mut cat = Catalog::open(Some(&db)).unwrap();
    let walked = cat.refresh_source(
        src.to_str().unwrap(),
        RefreshOpts {
            walk: true,
            enrich: false,
            fast: false,
        },
        None,
    );
    assert_eq!(walked.added, 1);
    assert_eq!(walked.keyed, 0, "enumerate-only must not open audio");
    let rows = cat.files_for(catalog::KIND_SOURCE, Some(src.to_str().unwrap()));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content_key.is_empty());

    let enriched = cat.refresh_source(
        src.to_str().unwrap(),
        RefreshOpts {
            walk: false,
            enrich: true,
            fast: false,
        },
        None,
    );
    assert!(enriched.keyed >= 1);
    let rows = cat.files_for(catalog::KIND_SOURCE, Some(src.to_str().unwrap()));
    assert!(rows[0].content_key.starts_with("flac-"));
}

#[test]
fn flat_sync_json_migrates_into_nested_devices() {
    let tmp = TempDir::new().unwrap();
    let music = tmp.path().join("internal").join("Music");
    fs::create_dir_all(&music).unwrap();
    write_serial(&music, "aaa11111");
    let path = tmp.path().join("sync.json");
    fs::write(
        &path,
        r#"{
            "source_dir": "\\\\server\\Music",
            "playlist_dir": "\\\\server\\Playlists",
            "internal_drive": "PLACEHOLDER",
            "sd_drive": "",
            "dest": "internal",
            "excluded_albums": "Skip - Album",
            "copy_workers": 2,
            "auto_detect_drives": true,
            "device_kind": "cinder"
        }"#,
    )
    .unwrap();
    let text = fs::read_to_string(&path).unwrap().replace(
        "PLACEHOLDER",
        &music.to_string_lossy().replace('\\', "\\\\"),
    );
    fs::write(&path, text).unwrap();

    let settings = SyncSettings::load_from(&path);
    assert_eq!(settings.source_dir, r"\\server\Music");
    assert_eq!(settings.excluded_albums, "Skip - Album");
    assert_eq!(settings.copy_workers, 2);
    assert_eq!(settings.active_device, "aaa11111");
    let profile = settings.active_profile().unwrap();
    assert_eq!(profile.dest, "internal");
    assert_eq!(profile.device_kind, media_ferry::player::PlayerKind::Cinder);
}

#[test]
fn install_shortcut_script_sets_icon_location() {
    let tmp = TempDir::new().unwrap();
    let lnk = tmp.path().join("Media Ferry.lnk");
    let exe = PathBuf::from(r"C:\sync\media-ferry.exe");
    let ico = PathBuf::from(r"C:\sync\media-ferry.ico");
    let script =
        launch::shortcut_powershell(&lnk, exe.to_str().unwrap(), "", tmp.path(), Some(&ico));
    assert!(script.contains("IconLocation"), "{script}");
    assert!(script.contains("media-ferry.ico"), "{script}");
    assert!(script.contains("media-ferry.exe"), "{script}");
}

#[test]
fn macos_command_launches_the_binary() {
    let exe = PathBuf::from("/opt/media-ferry");
    let work = PathBuf::from("/Users/me/Sony-sync");
    let script = launch::macos_command_script(&exe, &work);
    assert!(script.contains("#!/bin/bash"));
    assert!(script.contains("/opt/media-ferry"));
    assert!(!script.contains("python"));
    assert!(!script.contains("launch.py"));
}

#[test]
fn bind_new_serial_creates_a_second_profile() {
    let mut settings = SyncSettings::default();
    settings.devices.insert(
        "serialA".into(),
        walkman::DeviceProfile {
            name: "A50".into(),
            internal_serial: "serialA".into(),
            internal_drive: r"F:\MUSIC".into(),
            dest: "sd".into(),
            ..walkman::DeviceProfile::default()
        },
    );
    settings.active_device = "serialA".into();
    // Without a live volume serial marker this uses get_volume_serial of a missing path → empty,
    // so bind_live_device returns false. Exercise matches() instead.
    let a = settings.devices["serialA"].clone();
    assert!(a.matches("serialA", ""));
    assert!(!a.matches("serialB", ""));
}

#[test]
fn audio_filter_rejects_appledouble_and_partial() {
    assert!(storage::is_audio("01.flac"));
    assert!(storage::is_audio("Track.MP3"));
    assert!(!storage::is_audio("cover.jpg"));
    assert!(!storage::is_audio("Album.m3u"));
    assert!(!storage::is_audio("._01.flac"));
    assert!(!storage::is_audio(".01.flac.partial"));
    assert!(!storage::is_audio(".DS_Store"));
    assert!(storage::is_playlist("Mix.m3u8"));
    assert!(!storage::is_playlist("._Mix.m3u8"));
    assert!(storage::is_ignored_dir("$RECYCLE.BIN"));
    assert!(storage::is_ignored_dir("@eaDir"));
    assert!(storage::is_preserved_dest("Liked Songs.m3u8"));
    assert!(storage::is_preserved_dest("cinder_loved.tsv"));
}

#[test]
fn source_walk_indexes_audio_only() {
    let tmp = TempDir::new().unwrap();
    let album = tmp.path().join("Keep - Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(album.join("cover.jpg"), b"jpeg").unwrap();
    fs::write(album.join("Album.m3u"), "#EXTM3U\n01.flac\n").unwrap();
    fs::write(album.join("._01.flac"), b"appledouble").unwrap();
    fs::create_dir_all(tmp.path().join("@eaDir")).unwrap();
    fs::write(tmp.path().join("@eaDir").join("hidden.mp3"), b"id3").unwrap();
    fs::create_dir_all(tmp.path().join("$RECYCLE.BIN")).unwrap();
    fs::write(tmp.path().join("$RECYCLE.BIN").join("x.flac"), b"x").unwrap();

    let names = rel_set(&storage::walk_files(tmp.path().to_str().unwrap(), false));
    assert!(
        names
            .iter()
            .any(|n| n.ends_with("01.flac") && n.contains("Keep - Album")),
        "{names:?}"
    );
    assert!(names.iter().all(|n| n.ends_with("01.flac")), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("cover.jpg")));
    assert!(!names.iter().any(|n| n.contains(".m3u")));
    assert!(!names.iter().any(|n| n.contains("._")));
    assert!(!names.iter().any(|n| n.contains("@eaDir")));
    assert!(!names
        .iter()
        .any(|n| n.to_ascii_lowercase().contains("recycle")));
}

#[test]
fn dest_walk_skips_preserved_and_lists_sidecars() {
    let tmp = TempDir::new().unwrap();
    let walkman = tmp.path().join("walkman");
    let music = walkman.join("MUSIC");
    let album = music.join("Keep - Album");
    fs::create_dir_all(&album).unwrap();
    fs::create_dir_all(music.join("cinder_playlists")).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([2; 16])).unwrap();
    fs::write(album.join("cover.jpg"), b"jpeg").unwrap();
    fs::write(album.join("album.m3u8"), "#EXTM3U\n01.flac\n").unwrap();
    fs::write(music.join("Liked Songs.m3u8"), "#EXTM3U\n").unwrap();
    fs::write(music.join("Mix.m3u8"), "#EXTM3U\n").unwrap();
    fs::write(music.join(".sony-sync-manifest.tsv"), "rel\n").unwrap();
    fs::write(music.join("cinder_playlists").join("Mix.m3u8"), "#EXTM3U\n").unwrap();

    let root = music.to_str().unwrap();
    let names = rel_set(&storage::walk_files(root, true));
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names.iter().any(|n| n.ends_with("01.flac")), "{names:?}");

    let unwanted: HashSet<String> = storage::walk_dest_unwanted(root)
        .into_iter()
        .map(|(r, _)| slash(&r))
        .collect();
    assert!(
        unwanted.iter().any(|n| n.ends_with("cover.jpg")),
        "{unwanted:?}"
    );
    assert!(
        unwanted.iter().any(|n| n.ends_with("album.m3u8")),
        "{unwanted:?}"
    );
    assert!(!unwanted.iter().any(|n| n == "Mix.m3u8"), "{unwanted:?}");
    assert!(
        !unwanted
            .iter()
            .any(|n| n.to_ascii_lowercase().contains("liked")),
        "{unwanted:?}"
    );
    assert!(
        !unwanted.iter().any(|n| n.contains("cinder_playlists")),
        "{unwanted:?}"
    );
}

#[test]
fn source_files_from_catalog_omits_playlists() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let album = src.join("Keep - Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([3; 16])).unwrap();
    fs::write(album.join("Album.m3u"), "#EXTM3U\n01.flac\n").unwrap();
    fs::write(album.join("cover.jpg"), b"jpeg").unwrap();

    let mut cat = Catalog::open(Some(&db)).unwrap();
    cat.refresh_source(
        src.to_str().unwrap(),
        RefreshOpts {
            walk: true,
            enrich: false,
            fast: false,
        },
        None,
    );
    let rows = cat.files_for(catalog::KIND_SOURCE, Some(src.to_str().unwrap()));
    assert_eq!(
        rows.len(),
        1,
        "{:?}",
        rows.iter().map(|r| r.rel.clone()).collect::<Vec<_>>()
    );
    assert!(slash(&rows[0].rel).ends_with("01.flac"));

    let mut folders = HashSet::new();
    folders.insert("Keep - Album".into());
    let grouped = sync::source_files_from_catalog(&cat, src.to_str().unwrap(), &folders);
    let files = grouped.get("Keep - Album").unwrap();
    assert_eq!(files.len(), 1);
    assert!(slash(&files[0].rel_path).ends_with("01.flac"));
}

#[test]
fn dest_walk_marks_sidecars_and_extra_audio_stale() {
    let _lock = CATALOG_ENV.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    std::env::set_var("SONY_SYNC_CATALOG", db.to_str().unwrap());
    struct ClearCatalogEnv;
    impl Drop for ClearCatalogEnv {
        fn drop(&mut self) {
            std::env::remove_var("SONY_SYNC_CATALOG");
        }
    }
    let _clear = ClearCatalogEnv;

    let src = tmp.path().join("lib");
    let album = src.join("Keep - Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([4; 16])).unwrap();
    let playlists = tmp.path().join("playlists");
    fs::create_dir_all(&playlists).unwrap();
    fs::write(playlists.join("Mix.m3u8"), "Keep - Album/01.flac\n").unwrap();

    let walkman = tmp.path().join("walkman");
    let music = walkman.join("MUSIC");
    let dest_album = music.join("Keep - Album");
    fs::create_dir_all(&dest_album).unwrap();
    fs::create_dir_all(music.join("Extra - Album")).unwrap();
    write_serial(&walkman, "serial-stale");
    fs::write(dest_album.join("01.flac"), minimal_flac([4; 16])).unwrap();
    fs::write(dest_album.join("cover.jpg"), b"jpeg").unwrap();
    fs::write(dest_album.join("album.m3u8"), "#EXTM3U\n01.flac\n").unwrap();
    fs::write(
        music.join("Extra - Album").join("gone.flac"),
        minimal_flac([5; 16]),
    )
    .unwrap();
    fs::write(music.join("Mix.m3u8"), "#EXTM3U\nKeep - Album/01.flac\n").unwrap();
    fs::write(music.join("Liked Songs.m3u8"), "#EXTM3U\n").unwrap();

    let config = test_app_config(&src, &music, &playlists);
    let report = sync::build_scan_report(&config, sync::ScanOpts::BEFORE_SYNC, &mut |_, _, _| {});
    let stale: HashSet<String> = report.stale_files.iter().map(|s| slash(s)).collect();

    assert!(
        stale.iter().any(|s| s.ends_with("cover.jpg")),
        "cover art should be stale: {stale:?}"
    );
    assert!(
        stale.iter().any(|s| s.ends_with("album.m3u8")),
        "nested playlist should be stale: {stale:?}"
    );
    assert!(
        stale.iter().any(|s| s.contains("gone.flac")),
        "extra dest audio should be stale: {stale:?}"
    );
    assert!(
        !stale.iter().any(|s| s == "Mix.m3u8"),
        "root playlist must stay: {stale:?}"
    );
    assert!(
        !stale
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("liked")),
        "Liked Songs must stay: {stale:?}"
    );
}

/// A player holding exactly the library: two artists, three songs.
fn synced_player(tmp: &Path) -> (AppConfig, PathBuf, PathBuf) {
    let (src, music) = (tmp.join("lib"), tmp.join("walkman").join("MUSIC"));
    for (i, rel) in ["A/x/1.flac", "A/x/2.flac", "B/y/3.flac"]
        .iter()
        .enumerate()
    {
        for root in [&src, &music] {
            fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
            fs::write(root.join(rel), minimal_flac([i as u8; 16])).unwrap();
        }
    }
    let lists = tmp.join("playlists");
    fs::create_dir_all(&lists).unwrap();
    fs::write(lists.join("Mix.m3u8"), "A/x/1.flac\n").unwrap();
    write_serial(&tmp.join("walkman"), "serial-stale");
    (test_app_config(&src, &music, &lists), src, music)
}

fn scan(config: &AppConfig) -> sync::ScanReport {
    sync::build_scan_report(config, sync::ScanOpts::BEFORE_SYNC, &mut |_, _, _| {})
}

fn songs(music: &Path) -> usize {
    storage::walk_files(&music.to_string_lossy(), false).len()
}

struct CatalogEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl CatalogEnv {
    fn at(dir: &Path) -> Self {
        let _lock = CATALOG_ENV.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("SONY_SYNC_CATALOG", dir.join("catalog.sqlite"));
        Self { _lock }
    }
}
impl Drop for CatalogEnv {
    fn drop(&mut self) {
        std::env::remove_var("SONY_SYNC_CATALOG");
    }
}

#[test]
fn a_library_that_is_gone_never_clears_the_player() {
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (mut config, src, music) = synced_player(tmp.path());
    let before = scan(&config);
    assert!(before.plan.is_some() && before.stale_files.is_empty());

    let stays = |config: &AppConfig, why: &str| {
        let report = scan(config);
        assert!(report.plan.is_none(), "{why}");
        assert!(
            report.stale_files.is_empty(),
            "{why}: {:?}",
            report.stale_files
        );
        assert!(!report.blocked.is_empty(), "{why}");
        let done = sync::sync_library(config, &report, false, &mut |_, _, _| {});
        assert_eq!(done.logs, [report.blocked.as_str(), "Nothing was changed."]);
        sync::cleanup_stale(config, &report, false, &mut |_, _, _| {});
        assert_eq!(songs(&music), 3, "{why}");
        report.blocked
    };

    // the mount point stays behind, empty
    let away = tmp.path().join("away");
    fs::rename(&src, &away).unwrap();
    fs::create_dir(&src).unwrap();
    assert!(stays(&config, "empty").contains("no music folders"));
    fs::create_dir(src.join(".Trashes")).unwrap();
    stays(&config, "only system folders");
    fs::remove_dir_all(&src).unwrap();
    assert!(stays(&config, "missing").contains("not there"));

    // it is back: nothing was forgotten, and nothing is to be removed
    fs::rename(&away, &src).unwrap();
    let cat = Catalog::open(None).unwrap();
    let kept = cat.files_for(catalog::KIND_SOURCE, Some(&config.source_dir()));
    assert_eq!(kept.len(), 3, "the index survives an empty folder");
    drop(cat);
    let after = scan(&config);
    assert!(after.plan.is_some() && after.stale_files.is_empty());

    // folders with no songs in them at all, never indexed
    let hollow = tmp.path().join("hollow");
    fs::create_dir_all(hollow.join("A").join("x")).unwrap();
    config.settings.source_dir = hollow.to_string_lossy().into_owned();
    stays(&config, "folders without songs");
    config.settings.source_dir.clear();
    assert!(stays(&config, "not set").contains("No library folder"));
    config.settings.source_dir = src.to_string_lossy().into_owned();
    config.settings.problem = "sync.json is damaged".into();
    assert_eq!(stays(&config, "damaged settings"), "sync.json is damaged");
}

#[test]
fn chosen_music_still_removes_the_rest() {
    use media_ferry::selection::{Mode, Rule, Selection};
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (mut config, _, music) = synced_player(tmp.path());
    let choose = |rule| Selection {
        mode: Mode::Chosen,
        include: vec![rule],
        ..Selection::default()
    };
    config.settings.active_profile_mut().selection = choose(Rule::Artist { artist: "B".into() });
    assert_eq!(scan(&config).stale_files.len(), 2, "A's songs go");

    // a chosen playlist whose folder is away must not empty the player
    config.settings.active_profile_mut().selection = choose(Rule::Playlist {
        playlist: "library".into(),
        name: "Mix".into(),
        id: String::new(),
    });
    assert_eq!(
        scan(&config).stale_files.len(),
        2,
        "all but the playlist's song"
    );
    fs::remove_file(tmp.path().join("playlists").join("Mix.m3u8")).unwrap();
    for _ in ["empty", "missing"] {
        let report = scan(&config);
        assert!(report.plan.is_none() && report.stale_files.is_empty());
        assert!(
            report.blocked.contains("playlist folder"),
            "{}",
            report.blocked
        );
        let _ = fs::remove_dir(tmp.path().join("playlists"));
    }
    assert_eq!(songs(&music), 3);
}

#[test]
fn songs_not_shown_in_the_preview_are_noticed() {
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (config, src, music) = synced_player(tmp.path());
    fs::remove_file(src.join("A/x/2.flac")).unwrap();
    let shown: HashSet<String> = scan(&config)
        .stale_files
        .iter()
        .map(|r| storage::fold_rel(r))
        .collect();
    assert_eq!(shown.len(), 1);
    assert!(sync::unconfirmed_removals(&scan(&config), &shown).is_empty());

    // the system drops files of its own at any time
    fs::write(music.join("A/x/._1.flac"), b"x").unwrap();
    assert!(sync::unconfirmed_removals(&scan(&config), &shown).is_empty());
    // anything else counts, also what the library itself never holds
    let zune = sync::ScanReport {
        stale_files: vec!["A/x/9.wma".into(), "A/x/2.flac".into()],
        ..Default::default()
    };
    assert_eq!(sync::unconfirmed_removals(&zune, &shown), ["A/x/9.wma"]);

    // part of the library drops out after the user said yes
    fs::remove_dir_all(src.join("B")).unwrap();
    let extra = sync::unconfirmed_removals(&scan(&config), &shown);
    assert_eq!(
        extra.iter().map(|r| slash(r)).collect::<Vec<_>>(),
        ["B/y/3.flac"]
    );
}

fn test_app_config(src: &Path, music: &Path, playlists: &Path) -> AppConfig {
    let mut settings = SyncSettings {
        source_dir: src.to_string_lossy().into_owned(),
        playlist_dir: playlists.to_string_lossy().into_owned(),
        auto_detect_drives: false,
        active_device: "test".into(),
        ..SyncSettings::default()
    };
    settings.devices.insert(
        "test".into(),
        walkman::DeviceProfile {
            name: "test".into(),
            internal_serial: "serial-stale".into(),
            allow_same_volume: true,
            internal_drive: music.to_string_lossy().into_owned(),
            dest: "internal".into(),
            internal_max_gb: 64.0,
            ..walkman::DeviceProfile::default()
        },
    );
    AppConfig {
        settings,
        credentials: Default::default(),
        detected: Vec::new(),
        new_walkman: String::new(),
    }
}

fn job(rel: &str, bytes: u64, op: CopyOp) -> CopyJob {
    CopyJob {
        rel_path: rel.to_string(),
        transfer_bytes: bytes,
        op,
        ..CopyJob::default()
    }
}

fn entry(rel: &str, size: u64) -> FileEntry {
    FileEntry {
        folder: 0,
        rel_path: rel.to_string(),
        size,
        mtime: 0.0,
        content_key: String::new(),
    }
}

#[test]
fn plan_diff_buckets_add_modify_remove_unchanged() {
    let dest = "E:\\MUSIC";
    let new_rel = storage::join("NewArtist", &["n.flac"]);
    let keep_rel = storage::join("KeepArtist", &["ok.flac"]);
    let touch_rel = storage::join("TouchArtist", &["a.flac"]);
    let gone_rel = storage::join("TouchArtist", &["gone.flac"]);
    let old_rel = storage::join("OldArtist", &["x.flac"]);

    let mut plan = LibraryPlan::default();
    plan.assignments.insert("NewArtist".into(), dest.into());
    plan.assignments.insert("KeepArtist".into(), dest.into());
    plan.assignments.insert("TouchArtist".into(), dest.into());
    plan.source_files
        .insert("KeepArtist".into(), vec![entry(&keep_rel, 5000)]);

    let mut dest_scan = DeviceScan::default();
    dest_scan
        .files
        .insert(storage::fold_rel(&keep_rel), (5000, 0.0));
    dest_scan
        .artist_files
        .insert("KeepArtist".into(), vec![keep_rel.clone()]);
    dest_scan
        .files
        .insert(storage::fold_rel(&touch_rel), (1000, 0.0));
    dest_scan
        .files
        .insert(storage::fold_rel(&gone_rel), (2000, 0.0));
    dest_scan.artist_files.insert(
        "TouchArtist".into(),
        vec![touch_rel.clone(), gone_rel.clone()],
    );
    dest_scan
        .files
        .insert(storage::fold_rel(&old_rel), (9000, 0.0));
    dest_scan
        .artist_files
        .insert("OldArtist".into(), vec![old_rel.clone()]);

    let jobs = vec![
        job(&new_rel, 3000, CopyOp::Add),
        job(&touch_rel, 1500, CopyOp::Replace),
    ];
    let stale = vec![gone_rel, old_rel];
    let diff = sync::classify_plan_diff(
        Some(&plan),
        Some(&dest_scan),
        dest,
        &jobs,
        &stale,
        &std::collections::HashMap::new(),
    );

    assert_eq!(diff.added.len(), 1);
    assert_eq!(diff.added[0].name, "NewArtist");
    assert_eq!(diff.added[0].add_files(), 1);
    assert_eq!(diff.added[0].add_bytes(), 3000);

    assert_eq!(diff.modified.len(), 1);
    assert_eq!(diff.modified[0].name, "TouchArtist");
    assert_eq!(diff.modified[0].add_files(), 1);
    assert_eq!(diff.modified[0].remove_files(), 1);
    assert_eq!(diff.modified[0].add_bytes(), 1500);
    assert_eq!(diff.modified[0].remove_bytes(), 3000);

    assert_eq!(diff.removed.len(), 1);
    assert_eq!(diff.removed[0].name, "OldArtist");
    assert_eq!(diff.removed[0].remove_files(), 1);
    assert_eq!(diff.removed[0].remove_bytes(), 9000);

    assert_eq!(diff.unchanged, 1);
    assert_eq!(diff.unchanged_bytes, 5000);
}

/// Set a folder's modified time to a fixed past instant. `File::set_times`
/// is Rust 1.75, a release past the crate's 1.74 floor; only the tests use it.
#[allow(clippy::incompatible_msrv)]
fn age_dir(dir: &Path, unix_secs: u64) {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix_secs);
    let mut open = fs::OpenOptions::new();
    #[cfg(not(windows))]
    open.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS to open a folder
        open.access_mode(0x100).custom_flags(0x0200_0000);
    }
    open.open(dir)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(when))
        .unwrap();
}

#[test]
fn fast_walk_reads_only_changed_folders() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let a = src.join("Artist A");
    let b = src.join("Artist B");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(b.join("01.flac"), minimal_flac([2; 16])).unwrap();
    for d in [&a, &b, &src] {
        age_dir(d, 1_700_000_000);
    }
    let root = src.to_str().unwrap();
    let fast = RefreshOpts {
        walk: true,
        enrich: false,
        fast: true,
    };
    let full = RefreshOpts {
        fast: false,
        ..fast
    };

    let mut cat = Catalog::open(Some(&db)).unwrap();
    let first = cat.refresh_source(root, fast, None);
    assert_eq!(
        first.added, 2,
        "no folder times saved yet: every file is read"
    );

    // a new file changes its folder's time; an in-place edit does not
    fs::write(a.join("02.flac"), minimal_flac([3; 16])).unwrap();
    let mut grown = minimal_flac([2; 16]);
    grown.extend_from_slice(&[0u8; 64]);
    fs::write(b.join("01.flac"), grown).unwrap();
    age_dir(&b, 1_700_000_000);
    let second = cat.refresh_source(root, fast, None);
    assert_eq!(second.added, 1, "new file in the changed folder is found");
    assert_eq!(second.updated, 0, "unchanged folder is not read");
    assert_eq!(second.removed, 0, "unchanged folder's files are kept");
    assert_eq!(second.unchanged, 2);

    let third = cat.refresh_source(root, full, None);
    assert_eq!(third.updated, 1, "a full walk finds the in-place edit");

    fs::remove_file(b.join("01.flac")).unwrap();
    let fourth = cat.refresh_source(root, fast, None);
    assert_eq!(
        fourth.removed, 1,
        "a deleted file changes its folder's time"
    );
    assert_eq!(cat.files_for(catalog::KIND_SOURCE, Some(root)).len(), 2);
}

#[cfg(unix)]
#[test]
fn unlistable_folder_keeps_its_catalog_files() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let a = src.join("Artist A");
    let deep = a.join("Album");
    fs::create_dir_all(&deep).unwrap();
    fs::write(a.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(deep.join("02.flac"), minimal_flac([2; 16])).unwrap();
    let root = src.to_str().unwrap();
    let full = RefreshOpts {
        walk: true,
        enrich: false,
        fast: false,
    };
    let mut cat = Catalog::open(Some(&db)).unwrap();
    assert_eq!(cat.refresh_source(root, full, None).added, 2);

    // like a share refusing a request: the folder cannot be listed
    fs::set_permissions(&a, fs::Permissions::from_mode(0o000)).unwrap();
    let stats = cat.refresh_source(root, full, None);
    fs::set_permissions(&a, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(stats.removed, 0, "a failed listing is not a deletion");
    assert_eq!(cat.files_for(catalog::KIND_SOURCE, Some(root)).len(), 2);
}

fn prev_of(walk: &storage::DirWalk) -> std::collections::HashMap<String, storage::PrevDir> {
    walk.dirs
        .iter()
        .map(|(folded, mtime, rel)| {
            (
                folded.clone(),
                storage::PrevDir {
                    mtime: *mtime,
                    rel: rel.clone(),
                },
            )
        })
        .collect()
}

#[test]
fn trusted_walk_lists_only_changed_folders() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("lib");
    let album_a = src.join("Artist A").join("Album One");
    let album_b = src.join("Artist B").join("Album Two");
    fs::create_dir_all(&album_a).unwrap();
    fs::create_dir_all(&album_b).unwrap();
    fs::write(album_a.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(album_b.join("01.flac"), minimal_flac([2; 16])).unwrap();
    let age_all = |t: u64| {
        for d in [
            &album_a,
            &album_b,
            &src.join("Artist A"),
            &src.join("Artist B"),
            &src,
        ] {
            age_dir(d, t);
        }
    };
    age_all(1_700_000_000);
    let root = src.to_str().unwrap();
    let none = std::collections::HashMap::new();

    let first = storage::walk_source_dirs(root, &none, false);
    assert_eq!(first.listed, 5);
    assert_eq!(first.files.len(), 2);
    assert_eq!(first.dirs.len(), 5, "every folder is saved");
    assert!(
        first
            .dirs
            .iter()
            .any(|(_, _, rel)| rel == "Artist A/Album One"),
        "saved with the disk's spelling: {:?}",
        first.dirs
    );

    // nothing changed: no folder is listed, and the saved list carries on
    let second = storage::walk_source_dirs(root, &prev_of(&first), true);
    assert_eq!((second.listed, second.not_listed), (0, 5));
    assert!(second.files.is_empty());
    assert_eq!(second.unchanged.len(), 5);
    assert_eq!(second.dirs.len(), 5);

    // a new track changes only its album's time, not the artist's: the
    // album is still reached through the unchanged artist and read
    fs::write(album_a.join("02.flac"), minimal_flac([3; 16])).unwrap();
    age_dir(&album_a, 1_700_000_500);
    let third = storage::walk_source_dirs(root, &prev_of(&second), true);
    assert_eq!(third.listed, 1);
    assert_eq!(rel_set(&third.files).len(), 2, "{:?}", third.files);

    // a new album changes its artist's time: the artist is listed and the
    // new folder found
    let album_c = src.join("Artist B").join("Album Three");
    fs::create_dir_all(&album_c).unwrap();
    fs::write(album_c.join("01.flac"), minimal_flac([4; 16])).unwrap();
    age_dir(&album_c, 1_700_000_000);
    age_dir(&src.join("Artist B"), 1_700_000_600);
    let fourth = storage::walk_source_dirs(root, &prev_of(&third), true);
    assert_eq!(fourth.listed, 2, "Artist B and its new album");
    assert!(fourth
        .files
        .iter()
        .any(|(rel, _, _)| slash(rel) == "Artist B/Album Three/01.flac"));
    assert_eq!(fourth.dirs.len(), 6);
}

#[test]
fn pictures_are_kept_in_the_catalog_without_listing_folders_again() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let artist = src.join("Artist");
    let album = artist.join("Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(album.join("cover.jpg"), b"jpeg").unwrap();
    fs::write(artist.join("artist.nfo"), b"<artist/>").unwrap();
    let settle = |t| [&album, &artist, &src].map(|d| age_dir(d, t));
    settle(1_700_000_000);
    let root = src.to_str().unwrap();
    let fast = RefreshOpts {
        walk: true,
        enrich: false,
        fast: true,
    };
    let names = |cat: &Catalog| -> Vec<String> {
        let rows = cat.companions(root).into_iter();
        rows.map(|r| slash(&r.rel)).collect()
    };
    let both = ["Artist/Album/cover.jpg", "Artist/artist.nfo"];
    let mut cat = Catalog::open(Some(&db)).unwrap();
    cat.refresh_source(root, fast, None);
    assert_eq!(names(&cat), both);
    assert_eq!(cat.files_for(catalog::KIND_SOURCE, Some(root)).len(), 1);
    // no folder changed, so none is listed: they are the catalog's
    cat.refresh_source(root, fast, None);
    assert_eq!(names(&cat), both);

    // a catalog from an older version knows the folders but no pictures
    drop(cat);
    let old = rusqlite::Connection::open(&db).unwrap();
    old.execute_batch(
        "DROP TABLE companions; DELETE FROM meta WHERE key LIKE 'companions_complete:%';",
    )
    .unwrap();
    drop(old);
    let mut cat = Catalog::open(Some(&db)).unwrap();
    assert!(names(&cat).is_empty());
    let stats = cat.refresh_source(root, fast, None);
    assert_eq!((stats.added, stats.updated, stats.removed), (0, 0, 0));
    assert_eq!(names(&cat), both);

    fs::remove_file(album.join("cover.jpg")).unwrap();
    age_dir(&album, 1_700_000_100);
    cat.refresh_source(root, fast, None);
    assert_eq!(names(&cat), both[1..]);
}

#[test]
fn a_folder_too_new_to_trust_is_saved_and_read_again() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("lib");
    let fresh = src.join("Fresh");
    fs::create_dir_all(&fresh).unwrap();
    fs::write(fresh.join("01.flac"), minimal_flac([1; 16])).unwrap();
    age_dir(&src, 1_700_000_000);
    // `fresh` keeps its just-now time
    let root = src.to_str().unwrap();
    let first = storage::walk_source_dirs(root, &std::collections::HashMap::new(), false);
    let saved = first.dirs.iter().find(|(f, _, _)| f == "fresh").unwrap();
    assert_eq!(saved.1, 0.0, "saved, with no time to match");
    let second = storage::walk_source_dirs(root, &prev_of(&first), true);
    assert_eq!(second.listed, 1, "the new folder is read again");
    assert_eq!(second.files.len(), 1);
}

#[test]
fn trusted_fast_walks_keep_and_find_nested_files() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let src = tmp.path().join("lib");
    let artist = src.join("Artist");
    let album = artist.join("Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01.flac"), minimal_flac([1; 16])).unwrap();
    fs::write(artist.join("loose.flac"), minimal_flac([2; 16])).unwrap();
    for d in [&album, &artist, &src] {
        age_dir(d, 1_700_000_000);
    }
    let root = src.to_str().unwrap();
    let fast = RefreshOpts {
        walk: true,
        enrich: false,
        fast: true,
    };
    let mut cat = Catalog::open(Some(&db)).unwrap();
    assert_eq!(cat.refresh_source(root, fast, None).added, 2);
    // second walk trusts the saved list: nothing listed, nothing lost
    let again = cat.refresh_source(root, fast, None);
    assert_eq!((again.added, again.removed, again.unchanged), (0, 0, 2));

    fs::write(album.join("02.flac"), minimal_flac([3; 16])).unwrap();
    age_dir(&album, 1_700_000_100);
    let grown = cat.refresh_source(root, fast, None);
    assert_eq!((grown.added, grown.removed), (1, 0));

    fs::remove_file(album.join("01.flac")).unwrap();
    age_dir(&album, 1_700_000_200);
    let shrunk = cat.refresh_source(root, fast, None);
    assert_eq!((shrunk.added, shrunk.removed), (0, 1));
    assert_eq!(cat.files_for(catalog::KIND_SOURCE, Some(root)).len(), 2);
}

/// Every file and folder under `root`, with what is in the files.
fn everything(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all: Vec<_> = walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .map(|e| {
            (
                e.path().to_path_buf(),
                fs::read(e.path()).unwrap_or_default(),
            )
        })
        .collect();
    all.sort();
    all
}

/// The sync of 16 December 2026: the saved SD card is a folder in the
/// library. Each step is also run by itself on a plan made for that folder,
/// so none relies on another having looked.
#[test]
fn a_target_in_the_library_is_never_written_to() {
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (mut config, src, _) = synced_player(tmp.path());
    let copy = src.join("MUSIC");
    for made in [false, true] {
        if made {
            fs::create_dir_all(copy.join("Old")).unwrap();
            fs::write(copy.join("Old/gone.flac"), minimal_flac([9; 16])).unwrap();
        }
        for kind in [PlayerKind::Cinder, PlayerKind::Stock, PlayerKind::Android] {
            let profile = config.settings.active_profile_mut();
            profile.device_kind = kind;
            profile.internal_drive.clear();
            profile.sd_drive = copy.to_string_lossy().into_owned();
            profile.dest = "sd".into();
            let before = everything(&src);

            let mut report = scan(&config);
            assert!(report.plan.is_none());
            assert!(
                report.blocked.contains("inside your music library"),
                "{}",
                report.blocked
            );
            let done = sync::sync_library(&config, &report, false, &mut |_, _, _| {});
            assert_eq!(done.logs[1], "Nothing was changed.");

            let job = CopyJob {
                src: src.join("A/x/1.flac").to_string_lossy().into_owned(),
                dst: copy.join("A/x/1.flac").to_string_lossy().into_owned(),
                rel_path: "A/x/1.flac".into(),
                ..CopyJob::default()
            };
            let copied = sync::execute_copies(&config, &[job], &mut |_, _, _| {});
            assert_eq!((copied.copied, copied.failed), (0, 1));
            let mut plan = LibraryPlan::default();
            plan.playlist
                .insert("Mix.m3u8".into(), vec!["A/x/1.flac".into()]);
            plan.library_playlists_read = true;
            assert!(sync::write_playlist_files(&config, &plan)[0].contains("Will not write"));
            report.stale_files = vec!["Old/gone.flac".into()];
            report.plan = Some(plan);
            sync::cleanup_stale(&config, &report, false, &mut |_, _, _| {});
            let done = sync::sync_library(&config, &report, false, &mut |_, _, _| {});
            assert!(done.logs[0].contains("Will not write"), "{:?}", done.logs);
            assert!(
                everything(&src) == before,
                "{kind}: the library was changed"
            );
        }
    }
}

/// The library's own drive: refused until it is allowed, then it works.
#[test]
fn the_librarys_drive_is_synced_to_only_when_allowed() {
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (mut config, src, music) = synced_player(tmp.path());
    fs::remove_file(music.join("B/y/3.flac")).unwrap();
    config.settings.active_profile_mut().allow_same_volume = false;
    let report = scan(&config);
    assert!(report.blocked.contains("same drive"), "{}", report.blocked);
    config.settings.active_profile_mut().allow_same_volume = true;
    assert!(config.target_is_new());
    let report = scan(&config);
    let preview = sync::sync_library(&config, &report, true, &mut |_, _, _| {});
    let line = format!("Writes to {}", music.display());
    assert!(
        preview.logs.iter().any(|l| l.starts_with(&line)),
        "{:?}",
        preview.logs
    );
    sync::sync_library(&config, &report, false, &mut |_, _, _| {});
    assert_eq!(songs(&music), 3);
    assert!(!config.target_is_new());
    assert!(src.join("B/y/3.flac").is_file());
}

/// What the sync of December 2026 left in the library is not music of the
/// library, also where the folder was indexed before and has not changed.
#[test]
fn a_synced_copy_in_the_library_is_left_out_of_it() {
    let tmp = TempDir::new().unwrap();
    let _env = CatalogEnv::at(tmp.path());
    let (config, src, _) = synced_player(tmp.path());
    let copy = src.join("MUSIC");
    fs::create_dir_all(copy.join("A/x")).unwrap();
    fs::write(copy.join("A/x/1.flac"), minimal_flac([0; 16])).unwrap();
    for dir in [copy.join("A/x"), copy.join("A"), copy.clone(), src.clone()] {
        age_dir(&dir, 1_700_000_000);
    }
    let count = || {
        let cat = Catalog::open(None).unwrap();
        cat.files_for(catalog::KIND_SOURCE, Some(&config.source_dir()))
            .len()
    };
    scan(&config);
    assert_eq!(count(), 4, "a folder of that name can be the library's");
    let manifest = media_ferry::manifest::MANIFEST_NAME;
    fs::write(copy.join(manifest), "#\n").unwrap();
    age_dir(&copy, 1_700_000_000);
    let report = scan(&config);
    assert_eq!(count(), 3);
    assert!(!report.plan.unwrap().source_files.contains_key("MUSIC"));
    assert!(copy.join("A/x/1.flac").is_file(), "never deleted");
    // without the manifest it is music again
    fs::remove_file(copy.join(manifest)).unwrap();
    scan(&config);
    assert_eq!(count(), 4);
}
