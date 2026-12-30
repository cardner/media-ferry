//! A whole sync of a pretend Cinder Walkman with likes switched on, through the
//! call the app makes. Everything is in a temp folder, and there is no account
//! to reach. One test, as where the app keeps its files is one setting for the
//! whole program.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use media_ferry::sync::confirmed::{self, Outcome};
use media_ferry::sync::AppConfig;
use serde_json::json;

/// Silent MPEG audio: 128 kbit/s, 44.1 kHz.
fn mp3(frames: usize) -> Vec<u8> {
    let mut one = vec![0xff, 0xfb, 0x90, 0x00];
    one.resize(417, 0);
    one.repeat(frames)
}

/// Says yes to a sync that removes `removals`, and gives its log.
fn sync(removals: &[&str]) -> Vec<String> {
    let mut config = AppConfig::load_without_detect();
    let shown: HashSet<String> = removals.iter().map(|r| r.to_lowercase()).collect();
    match confirmed::sync(&mut config, &shown, None, 0, &mut |_| {}, &mut |_, _, _| {}) {
        Outcome::Done(logs) => logs,
        Outcome::CutOff(logs) => panic!("{logs:#?}"),
        Outcome::Stopped(why) => panic!("{why}"),
        Outcome::NotAsShown(new) => panic!("{:#?}", new.preview.logs),
    }
}

fn liked(root: &Path) -> Vec<String> {
    let text = fs::read_to_string(root.join(".likesync/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let songs = state["liked"].as_object().unwrap().values();
    songs
        .map(|m| m["title"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_walkman_sync_brings_its_likes_along() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let at = |rel: &str| root.join(rel);
    std::env::set_var("SONY_SYNC_ROOT", &root);
    std::env::set_var("SONY_SYNC_CATALOG", at("catalog.sqlite"));
    std::env::set_var("SONY_SYNC_PODCASTS", at("podcasts.json"));
    std::env::set_var("SONY_SYNC_CREDENTIALS", at("credentials.json"));
    for dir in ["library/Queen/Opera", "playlists", "player/MUSIC"] {
        fs::create_dir_all(at(dir)).unwrap();
    }
    for (n, title) in ["Day", "Gone", "Night"].iter().enumerate() {
        fs::write(at(&format!("library/Queen/Opera/{title}.mp3")), mp3(4 + n)).unwrap();
    }
    fs::write(at("player/.sony-sync-serial"), "walkman-likes").unwrap();
    let settings = json!({
        "source_dir": at("library"),
        "playlist_dir": at("playlists"),
        "auto_detect_drives": false,
        "active_device": "walkman-likes",
        "sync_steps": { "navidrome": false, "podcast_feeds": false },
        "devices": { "walkman-likes": {
            "name": "Walkman",
            "device_kind": "cinder",
            "internal_serial": "walkman-likes",
            "internal_drive": at("player/MUSIC"),
            "dest": "internal",
            "internal_max_gb": 1.0,
            "allow_same_volume": true,
        } },
    });
    fs::write(at("sync.json"), settings.to_string()).unwrap();

    // hearts given on the Walkman: two for songs this sync brings, one for a
    // song that is nowhere in the library
    let hearts = "Queen\tNight\nQueen\tGone\nQueen\tElsewhere\n";
    fs::write(at("player/cinder_loved.tsv"), hearts).unwrap();
    let logs = sync(&[]);
    assert!(logs.contains(&"Likes:".to_string()), "{logs:#?}");
    let all = ["Elsewhere", "Gone", "Night"];
    assert_eq!(liked(&root), all, "{logs:#?}");
    let list = || fs::read_to_string(at("player/MUSIC/Liked Songs.m3u8")).unwrap();
    assert_eq!(
        list(),
        "#EXTM3U\nQueen/Opera/Gone.mp3\nQueen/Opera/Night.mp3\n",
        "{logs:#?}"
    );
    assert_eq!(
        fs::read_to_string(at("playlists/Liked Songs.m3u8"))
            .unwrap()
            .lines()
            .count(),
        3
    );

    // Gone leaves the library, so the sync takes it off. Cinder then lists what
    // it can play. Neither unlikes a song.
    fs::remove_file(at("library/Queen/Opera/Gone.mp3")).unwrap();
    sync(&["Queen/Opera/Gone.mp3"]);
    assert!(!at("player/MUSIC/Queen/Opera/Gone.mp3").exists());
    assert_eq!(list(), "#EXTM3U\nQueen/Opera/Night.mp3\n");
    fs::write(at("player/cinder_loved.tsv"), "Queen\tNight\n").unwrap();
    let _ = fs::remove_file(at("player/cinder_liked_import.tsv"));
    sync(&[]);
    assert_eq!(liked(&root), all);

    // the heart taken off a song that is there
    fs::write(at("player/cinder_loved.tsv"), "").unwrap();
    let _ = fs::remove_file(at("player/cinder_liked_import.tsv"));
    sync(&[]);
    assert_eq!(liked(&root), ["Elsewhere", "Gone"]);
    assert!(!at("player/MUSIC/Liked Songs.m3u8").exists());

    // switched off, the likes are left alone
    let mut off = settings;
    off["sync_steps"]["likes"] = json!(false);
    fs::write(at("sync.json"), off.to_string()).unwrap();
    fs::write(at("player/cinder_loved.tsv"), "Queen\tDay\n").unwrap();
    let logs = sync(&[]);
    assert!(logs.contains(&"Likes: switched off in Settings".to_string()));
    assert_eq!(liked(&root), ["Elsewhere", "Gone"]);
}
