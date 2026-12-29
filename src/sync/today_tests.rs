//! What a sync does to each kind of player, written down whole: every removal,
//! move and copy it plans, and what is on the player afterwards.
//!
//! These are here to stay the same while the sync code is moved and split. If
//! one of them has to change, so does what a sync does to somebody's player:
//! that is never part of moving code.
//!
//! Settings are given as `sync.json` text, as that must not change either.
//! Every player starts empty and gets one library twice, with changes between
//! ([`Trial::first_library`], [`Trial::change_everything`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::confirmed::{self, Outcome};
use super::jobs::dest_relative;
use super::zune::zune_work;
use super::*;
use crate::catalog::{self, Catalog, FileRow, ZuneObject};
use crate::credentials::Credentials;
use crate::ipod::tests::{db_track_ids, fixture_ipod};
use crate::walkman::{DetectedDevice, SyncSettings};
use crate::zune::objects::fake::Fake;
use crate::zune::objects::{Track, Writer};

/// An MP3 with tags. Its content key is made from `frames`, its size is not.
fn song(rel: &str, frames: u32) -> Vec<u8> {
    let parts: Vec<&str> = rel.split('/').collect();
    let title = format!("{} {}", parts[0], parts[2].trim_end_matches(".mp3"));
    let mut tags = Vec::new();
    for (id, text) in [("TPE1", parts[0]), ("TALB", parts[1]), ("TIT2", &title)] {
        tags.extend(id.bytes());
        tags.extend((text.len() as u32 + 1).to_be_bytes());
        tags.extend([0, 0, 0]);
        tags.extend(text.bytes());
    }
    let mut out = b"ID3\x03\x00\x00\x00\x00".to_vec();
    out.extend([(tags.len() >> 7) as u8, (tags.len() & 0x7f) as u8]);
    out.extend(tags);
    // MPEG1 Layer III, 128 kbps, 44.1 kHz, stereo: 417 bytes a frame
    let mut first = vec![0xff, 0xfb, 0x90, 0x00];
    first.extend([0; 32]);
    first.extend(b"Xing");
    first.extend(3u32.to_be_bytes());
    first.extend(frames.to_be_bytes());
    first.extend((frames * 417).to_be_bytes());
    first.resize(417, 0);
    out.extend(first);
    for _ in 0..3 {
        let mut frame = vec![0xff, 0xfb, 0x90, 0x00];
        frame.resize(417, 0);
        out.extend(frame);
    }
    out
}

fn slashes(rel: &str) -> String {
    rel.replace('\\', "/")
}

/// Every file under `root` with what is in it, by its path with `/`.
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let rel = e.path().strip_prefix(root).unwrap().to_string_lossy();
            (slashes(&rel), fs::read(e.path()).unwrap())
        })
        .collect()
}

/// What stays the same when a file is moved, and not when it is copied.
#[cfg(unix)]
fn file_id(path: &str) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap())
}

/// Windows gives none without opening the file: only looked at on a Mac.
#[cfg(not(unix))]
fn file_id(_: &str) -> u64 {
    0
}

/// A library, a playlist folder and a player, all made up.
struct Trial {
    tmp: tempfile::TempDir,
    config: AppConfig,
}

impl Trial {
    /// `music` is the player's music folder under its root, and `profile` what
    /// `sync.json` says of the player besides its folders.
    fn new(name: &str, music: &str, profile: Value) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let at = |rel: &str| tmp.path().join(rel).to_string_lossy().into_owned();
        for dir in ["library", "playlists", "player"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        fs::create_dir_all(tmp.path().join("player").join(music)).unwrap();
        // the tests share a catalog, which knows players by their serials
        fs::write(tmp.path().join("player/.sony-sync-serial"), name).unwrap();
        let mut player = json!({
            "name": "player",
            "internal_serial": name,
            "internal_drive": at(&format!("player/{music}")),
            "dest": "internal",
            "internal_max_gb": 1.0,
            "allow_same_volume": true,
        });
        let more = profile.as_object().unwrap().clone();
        player.as_object_mut().unwrap().extend(more);
        let text = json!({
            "source_dir": at("library"),
            "playlist_dir": at("playlists"),
            "auto_detect_drives": false,
            "active_device": name,
            "sync_steps": {
                "likes": false, "navidrome": false, "audiomuse": false,
                "artist_pictures": false, "podcast_feeds": false,
            },
            "devices": { name: player },
        });
        let settings = tmp.path().join("sync.json");
        fs::write(&settings, text.to_string()).unwrap();
        let settings = SyncSettings::load_from(&settings);
        assert_eq!(settings.problem, "");
        let config = AppConfig {
            settings,
            credentials: Credentials::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        };
        Self { tmp, config }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    /// A file that is there is replaced, not written into: indexing the library
    /// looks only in folders whose time changed (or was new a moment ago, so
    /// that a slow machine would see less).
    fn put(&self, rel: &str, body: impl AsRef<[u8]>) {
        let path = self.at(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&path);
        fs::write(path, body).unwrap();
    }

    fn put_song(&self, rel: &str, frames: u32) {
        self.put(&format!("library/{rel}"), song(rel, frames));
    }

    fn playlist(&self, name: &str, songs: &[&str]) {
        self.put(
            &format!("playlists/{name}"),
            format!("#EXTM3U\n{}\n", songs.join("\n")),
        );
    }

    fn first_library(&self) {
        for (i, rel) in [
            "Keep/Album/1.mp3",
            "Keep/Album/2.mp3",
            "Keep/Album/3.mp3",
            "Moves/Old Name/1.mp3",
            "Gone/Album/1.mp3",
        ]
        .iter()
        .enumerate()
        {
            self.put_song(rel, 100 + i as u32);
        }
        self.playlist("Mix.m3u8", &["Keep/Album/1.mp3", "Gone/Album/1.mp3"]);
        self.playlist("Dropped.m3u8", &["Gone/Album/1.mp3"]);
    }

    /// One of everything that can happen to a library between two syncs.
    fn change_everything(&self) {
        // a new recording of the same size, and one that grew
        self.put_song("Keep/Album/2.mp3", 201);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(600);
        fs::File::options()
            .write(true)
            .open(self.at("library/Keep/Album/2.mp3"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        let mut longer = song("Keep/Album/3.mp3", 202);
        longer.extend([0; 5000]);
        self.put("library/Keep/Album/3.mp3", longer);
        fs::rename(
            self.at("library/Moves/Old Name"),
            self.at("library/Moves/New Name"),
        )
        .unwrap();
        fs::remove_dir_all(self.at("library/Gone")).unwrap();
        self.put_song("New/Album/1.mp3", 300);
        self.playlist("Mix.m3u8", &["Keep/Album/1.mp3", "New/Album/1.mp3"]);
    }

    fn index(&self) {
        let done = index_library(&self.config, false, &mut |_, _, _| {});
        let indexed = |l: &String| l.starts_with("Library index");
        assert!(done.logs.iter().any(indexed), "{:?}", done.logs);
    }

    fn scan(&self) -> ScanReport {
        build_scan_report(&self.config, ScanOpts::BEFORE_SYNC, &mut |_, _, _| {})
    }

    /// The whole plan as text, in the order it is carried out.
    fn preview(&mut self) -> String {
        let preview = self.look();
        plan_text(&self.config, &preview.report)
    }

    fn look(&mut self) -> confirmed::Preview {
        confirmed::preview(&mut self.config, 0, &mut |_, _, _| {})
    }

    /// Previews, says yes, and syncs, as the app does.
    fn confirm(&mut self) -> Outcome {
        let preview = self.look();
        self.say_yes(preview)
    }

    fn say_yes(&mut self, preview: confirmed::Preview) -> Outcome {
        let stale = preview.report.stale_files.iter();
        let shown: HashSet<String> = stale.map(|r| storage::fold_rel(r)).collect();
        let (config, lists) = (&mut self.config, preview.playlists);
        confirmed::sync(config, &shown, lists, 0, &mut |_| {}, &mut |_, _, _| {})
    }

    /// The songs that the next sync moves: which file it is, and where to.
    fn moves(&self) -> Vec<(u64, String)> {
        let report = self.scan();
        let plan = report.plan.as_ref().unwrap();
        build_copy_jobs(&self.config, plan, &report.device_scans)
            .into_iter()
            .filter(|j| j.op == CopyOp::Adopt)
            .map(|j| (file_id(&j.adopt_from), j.dst))
            .collect()
    }

    /// [`Self::confirm`], for a sync that runs. Checks what holds for every
    /// one: nothing in the library changes, a move is a move, every song
    /// planned is on the player as it is in the library, and the next sync has
    /// nothing to do.
    fn sync(&mut self) {
        let library = (files(&self.at("library")), files(&self.at("playlists")));
        let moves = self.moves();
        let Outcome::Done(logs) = self.confirm() else {
            panic!("the sync did not run")
        };
        for (file, to) in moves {
            assert!(file == file_id(&to), "{to} was copied again, not moved");
        }
        assert!(
            !logs.iter().any(|l| l.contains("fail")),
            "something failed: {logs:#?}"
        );
        let after = (files(&self.at("library")), files(&self.at("playlists")));
        assert!(library == after, "the library was changed");

        let report = self.scan();
        let plan = report.plan.as_ref().unwrap();
        let music = PathBuf::from(self.config.dest_drive());
        for rel in &plan.desired_files {
            assert!(
                fs::read(music.join(plan.device_rel(rel))).ok().as_ref()
                    == library.0.get(&slashes(rel)),
                "{rel} is not on the player as it is in the library"
            );
        }
        let again = plan_text(&self.config, &report);
        assert!(
            again.lines().all(|l| l.starts_with("playlist ")),
            "a second sync would do more:\n{again}"
        );
    }

    /// The paths on the player, without the app's own records.
    fn on_player(&self) -> String {
        let own = [".sony-sync", ".walkman-sync/"];
        let mut out = String::new();
        for path in files(&self.at("player")).keys() {
            if !own.iter().any(|o| path.contains(o)) {
                out += path;
                out.push('\n');
            }
        }
        out
    }

    fn read(&self, rel: &str) -> String {
        let text = fs::read_to_string(self.at(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        text.replace("\r\n", "\n")
    }
}

fn plan_text(config: &AppConfig, report: &ScanReport) -> String {
    let Some(plan) = &report.plan else {
        return format!("no plan: {}\n", report.blocked);
    };
    let dest = config.dest_drive();
    let mut removals: Vec<String> = report.stale_files.iter().map(|r| slashes(r)).collect();
    removals.sort();
    let mut out: Vec<String> = removals.iter().map(|r| format!("remove {r}")).collect();
    let jobs = build_copy_jobs(config, plan, &report.device_scans);
    let order = [CopyOp::Adopt, CopyOp::Replace, CopyOp::Add];
    let turns = jobs.iter().map(|j| order.iter().position(|op| *op == j.op));
    assert!(
        turns.is_sorted(),
        "moves, then replacements, then new files"
    );
    for op in order {
        let mut lines: Vec<String> = Vec::new();
        for job in jobs.iter().filter(|j| j.op == op) {
            let to = dest_relative(&job.dst, &dest).expect("a copy goes to the player");
            assert_eq!(storage::fold_rel(&to), storage::fold_rel(&job.rel_path));
            let to = match job.rel_path == job.library_rel() {
                true => slashes(&job.rel_path),
                false => slashes(&format!("{} as {}", job.library_rel(), job.rel_path)),
            };
            lines.push(match op {
                CopyOp::Adopt => {
                    // `dest_relative` is in lower case on Windows: only its
                    // length counts here
                    let from = match dest_relative(&job.adopt_from, &dest) {
                        Some(rel) => &job.adopt_from[job.adopt_from.len() - rel.len()..],
                        None => "the other drive",
                    };
                    format!("move {} to {to}", slashes(from))
                }
                CopyOp::Replace => format!("replace {to}"),
                CopyOp::Add => format!("add {to}"),
            });
        }
        lines.sort();
        out.extend(lines);
    }
    let lists: BTreeMap<_, _> = plan.playlist.iter().collect();
    for (name, songs) in lists {
        out.push(format!("playlist {name}: {}", slashes(&songs.join(", "))));
    }
    out.iter().map(|l| format!("{l}\n")).collect()
}

/// What is on a player that a sync did not put there: an album, cover art,
/// one of the hidden files a Mac leaves, a playlist, and a photo.
fn clutter(t: &Trial, music: &str) {
    // on an iPod's Apple side, as Finder names a song
    let theirs = match music.contains("iPod_Control") {
        true => "F00/ABCD.mp3",
        false => "Theirs/Album/9.mp3",
    };
    let body = song("Theirs/Album/9.mp3", 900);
    t.put(&format!("player/{music}/{theirs}"), body);
    t.put(&format!("player/{music}/Keep/Album/cover.jpg"), "art");
    t.put(&format!("player/{music}/Keep/Album/._1.mp3"), "hidden");
    t.put(&format!("player/{music}/Theirs.m3u8"), "#EXTM3U\n");
    t.put("player/DCIM/photo.jpg", "photo");
}

/// The settings of a player of this kind that gets the whole library and two
/// playlists. A playlist goes on a player only when it is chosen.
fn with_playlists(kind: &str) -> Value {
    let list = |name: &str| json!({ "playlist": "library", "name": name });
    json!({
        "device_kind": kind,
        "selection": { "include": [list("Mix"), list("Dropped")] },
    })
}

/// The first sync, then everything changes and there is clutter.
fn synced_then_changed(t: &mut Trial, music: &str) {
    t.first_library();
    t.index();
    t.sync();
    clutter(t, music);
    t.change_everything();
    t.index();
}

/// The first plan of a player that keeps the library's names.
const FIRST: &str = "\
add Gone/Album/1.mp3
add Keep/Album/1.mp3
add Keep/Album/2.mp3
add Keep/Album/3.mp3
add Moves/Old Name/1.mp3
playlist Dropped.m3u8: Gone/Album/1.mp3
playlist Mix.m3u8: Keep/Album/1.mp3, Gone/Album/1.mp3
";

/// And its second. The renamed song is under both `remove` and `move`: it is
/// moved first, so that nothing is left there to remove.
const SECOND: &str = "\
remove Gone/Album/1.mp3
remove Keep/Album/._1.mp3
remove Keep/Album/cover.jpg
remove Moves/Old Name/1.mp3
remove Theirs/Album/9.mp3
move moves/old name/1.mp3 to Moves/New Name/1.mp3
replace Keep/Album/2.mp3
replace Keep/Album/3.mp3
add New/Album/1.mp3
playlist Mix.m3u8: Keep/Album/1.mp3, New/Album/1.mp3
";

#[test]
fn a_walkman() {
    let mut t = Trial::new("today-cinder", "MUSIC", with_playlists("cinder"));
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST);
    assert_eq!(t.on_player(), "", "a preview writes nothing");
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
MUSIC/Dropped.m3u8
MUSIC/Gone/Album/1.mp3
MUSIC/Keep/Album/1.mp3
MUSIC/Keep/Album/2.mp3
MUSIC/Keep/Album/3.mp3
MUSIC/Mix.m3u8
MUSIC/Moves/Old Name/1.mp3
cinder_playlists/Dropped.m3u8
cinder_playlists/Mix.m3u8
"
    );
    clutter(&t, "MUSIC");
    t.change_everything();
    t.index();
    assert_eq!(t.preview(), SECOND);
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
MUSIC/Keep/Album/1.mp3
MUSIC/Keep/Album/2.mp3
MUSIC/Keep/Album/3.mp3
MUSIC/Mix.m3u8
MUSIC/Moves/New Name/1.mp3
MUSIC/New/Album/1.mp3
MUSIC/Theirs.m3u8
cinder_playlists/Mix.m3u8
"
    );
    assert_eq!(
        t.read("player/MUSIC/Mix.m3u8"),
        "#EXTM3U\nKeep/Album/1.mp3\nNew/Album/1.mp3\n"
    );
    assert_eq!(
        t.read("player/cinder_playlists/Mix.m3u8"),
        "#EXTM3U\n/MUSIC/Keep/Album/1.mp3\n/MUSIC/New/Album/1.mp3\n"
    );
}

/// Pictures, `artist.nfo` and `album.nfo` files go on a Walkman with the songs of their
/// folder and of the folders in it, and come off when the library loses them.
#[test]
fn a_walkman_gets_the_pictures_and_artist_info() {
    for kind in ["cinder", "stock", "android-walkman"] {
        let name = format!("today-pictures-{kind}");
        let mut t = Trial::new(&name, "MUSIC", json!({ "device_kind": kind }));
        t.put_song("Keep/Album/CD1/1.mp3", 100);
        t.put_song("Left Out/Album/1.mp3", 101);
        for rel in [
            "Keep/artist.nfo",
            "Keep/folder.jpg",
            "Keep/Fanart1.PNG",
            "Keep/Album/cover.jpg",
            "Keep/Album/album.nfo",
            "Keep/Album/CD1/disc.webp",
            // not these
            "Keep/._folder.jpg",
            "Keep/Album/movie.nfo",
            "Keep/Album/rip.log",
            "Keep/Album/Scans/page.jpg",
            "Left Out/artist.nfo",
            "Left Out/Album/cover.jpg",
            "folder.jpg",
        ] {
            t.put(&format!("library/{rel}"), rel);
        }
        t.config.settings.excluded_albums = "Left Out".into();
        t.index();
        let first = "\
add Keep/Album/CD1/1.mp3
add Keep/Album/CD1/disc.webp
add Keep/Album/album.nfo
add Keep/Album/cover.jpg
add Keep/Fanart1.PNG
add Keep/artist.nfo
add Keep/folder.jpg
";
        assert_eq!(t.preview(), first, "{kind}");
        t.sync();
        let on_it = first.replace("add ", "MUSIC/");
        assert_eq!(t.on_player(), on_it, "{kind}");
        assert_eq!(t.read("player/MUSIC/Keep/artist.nfo"), "Keep/artist.nfo");

        // a cleanup right after takes none of them off
        let none = HashSet::new();
        let cleaned = confirmed::cleanup(&mut t.config, &none, &mut |_, _, _| {});
        assert!(cleaned.is_ok_and(|logs| logs.is_empty()), "{kind}");
        assert_eq!(t.on_player(), on_it, "{kind}");

        // from the catalog alone, as at launch, there is nothing to do either
        let report = build_scan_report(&t.config, ScanOpts::CATALOG, &mut |_, _, _| {});
        assert_eq!(plan_text(&t.config, &report), "", "{kind}");

        t.put("library/Keep/artist.nfo", "a longer text about them");
        fs::remove_file(t.at("library/Keep/Album/cover.jpg")).unwrap();
        t.index();
        assert_eq!(
            t.preview(),
            "remove Keep/Album/cover.jpg\nreplace Keep/artist.nfo\n",
            "{kind}"
        );
        t.sync();
        assert_eq!(
            t.on_player(),
            on_it.replace("MUSIC/Keep/Album/cover.jpg\n", ""),
            "{kind}"
        );
        assert_eq!(
            t.read("player/MUSIC/Keep/artist.nfo"),
            "a longer text about them"
        );
    }
}

/// The songs have the room first, and what is on the player already counts as
/// room, so that a full player does not lose its pictures every other sync.
#[test]
fn pictures_take_only_the_room_the_music_leaves() {
    let mut t = Trial::new("today-room", "MUSIC", json!({ "device_kind": "cinder" }));
    t.put_song("Keep/Album/1.mp3", 100);
    let size = fs::metadata(t.at("library/Keep/Album/1.mp3"))
        .unwrap()
        .len();
    t.put("library/Keep/a.jpg", vec![0; 600]);
    t.put("library/Keep/b.jpg", vec![0; 600]);
    let gb = (size + 1000) as f64 / f64::from(1 << 30);
    t.config.settings.active_profile_mut().internal_max_gb = gb;
    t.index();
    assert_eq!(t.preview(), "add Keep/Album/1.mp3\nadd Keep/a.jpg\n");
    t.sync();
    let report = t.scan();
    let scan = &report.device_scans[&t.config.dest_drive()];
    assert_eq!(scan.total_size(), size + 600);
}

/// On a player without room for more, a new picture stays off: it does not take
/// the place of one that is there. An `.nfo` does, as it is small.
#[test]
fn a_new_picture_does_not_push_out_a_synced_one() {
    let mut t = Trial::new("today-push", "MUSIC", json!({ "device_kind": "cinder" }));
    t.put_song("Keep/Album/1.mp3", 100);
    let size = fs::metadata(t.at("library/Keep/Album/1.mp3"))
        .unwrap()
        .len();
    t.put("library/Keep/b.jpg", vec![0; 600]);
    let gb = (size + 1000) as f64 / f64::from(1 << 30);
    t.config.settings.active_profile_mut().internal_max_gb = gb;
    t.index();
    t.sync();
    t.put("library/Keep/a.jpg", vec![0; 600]);
    t.put("library/Keep/artist.nfo", vec![0; 100]);
    t.index();
    assert_eq!(t.preview(), "add Keep/artist.nfo\n");
}

/// A catalog from before pictures were indexed does not have the library's. A
/// scan that reads the player and not the library lists none as left over.
#[test]
fn pictures_are_not_left_over_before_the_library_is_read_for_them() {
    let mut t = Trial::new("today-unread", "MUSIC", json!({ "device_kind": "cinder" }));
    t.put_song("Keep/Album/1.mp3", 100);
    t.put("library/Keep/artist.nfo", "nfo");
    t.index();
    t.sync();
    t.put("player/MUSIC/Keep/rip.log", "log");
    let cat = Catalog::open(None).unwrap();
    let source = t.at("library").to_string_lossy().into_owned();
    let id = cat
        .volume_for_root(catalog::KIND_SOURCE, &source)
        .unwrap()
        .id;
    let db = rusqlite::Connection::open(&cat.path).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    db.execute("DELETE FROM companions WHERE volume_id = ?", [id])
        .unwrap();
    let flag = format!("companions_complete:{id}");
    db.execute("DELETE FROM meta WHERE key = ?", [flag])
        .unwrap();
    let player_only = ScanOpts {
        library: false,
        dest: true,
    };
    let report = build_scan_report(&t.config, player_only, &mut |_, _, _| {});
    let stale: Vec<String> = report.stale_files.iter().map(|r| slashes(r)).collect();
    assert_eq!(stale, ["Keep/rip.log"]);
}

/// Only a Walkman gets them: an iPod has covers in its own database.
#[test]
fn an_ipod_gets_no_loose_pictures() {
    let mut t = Trial::new(
        "today-ipod-art",
        "iPod_Control/Music",
        json!({ "device_kind": "ipod" }),
    );
    fixture_ipod(&t.at("player"), GUID);
    t.put_song("Keep/Album/1.mp3", 100);
    t.put("library/Keep/artist.nfo", "nfo");
    t.put("library/Keep/Album/cover.jpg", "art");
    t.index();
    let plan = t.preview();
    assert!(!plan.contains("nfo") && !plan.contains("jpg"), "{plan}");
}

/// A Walkman synced to its own storage is set to its SD card. What the sync
/// had put there is moved over, and the rest stays. (Here both are on one
/// disk. Between two, a move fails and the song is copied from the library.)
#[test]
fn a_walkman_changed_to_its_card() {
    let mut t = Trial::new("today-card", "MUSIC", with_playlists("cinder"));
    t.put("card/.sony-sync-serial", "today-card-sd");
    fs::create_dir_all(t.at("card/MUSIC")).unwrap();
    let card = t.at("card/MUSIC").to_string_lossy().into_owned();
    let profile = t.config.settings.active_profile_mut();
    profile.sd_drive = card;
    profile.sd_max_gb = 1.0;
    t.first_library();
    t.index();
    t.sync();
    clutter(&t, "MUSIC");
    t.config.settings.active_profile_mut().dest = "sd".into();
    assert_eq!(
        t.preview(),
        FIRST.replace("add ", "move the other drive to ")
    );
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
MUSIC/Dropped.m3u8
MUSIC/Keep/Album/._1.mp3
MUSIC/Keep/Album/cover.jpg
MUSIC/Mix.m3u8
MUSIC/Theirs.m3u8
MUSIC/Theirs/Album/9.mp3
cinder_playlists/Dropped.m3u8
cinder_playlists/Mix.m3u8
"
    );
    assert_eq!(
        t.read("card/cinder_playlists/Mix.m3u8"),
        "#EXTM3U\n/WALKMAN_EXT/MUSIC/Keep/Album/1.mp3\n/WALKMAN_EXT/MUSIC/Gone/Album/1.mp3\n"
    );
}

#[test]
fn a_stock_walkman() {
    let mut t = Trial::new("today-stock", "MUSIC", with_playlists("stock"));
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST);
    synced_then_changed(&mut t, "MUSIC");
    assert_eq!(t.preview(), SECOND);
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
MUSIC/Keep/Album/1.mp3
MUSIC/Keep/Album/2.mp3
MUSIC/Keep/Album/3.mp3
MUSIC/Mix.m3u
MUSIC/Moves/New Name/1.mp3
MUSIC/New/Album/1.mp3
MUSIC/Theirs.m3u8
"
    );
    assert_eq!(
        t.read("player/MUSIC/Mix.m3u"),
        "#EXTM3U\nKeep/Album/1.mp3\nNew/Album/1.mp3\n"
    );
}

#[test]
fn an_android_walkman() {
    let profile = with_playlists("android-walkman");
    let mut t = Trial::new("today-android", "Music", profile);
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST);
    synced_then_changed(&mut t, "Music");
    assert_eq!(t.preview(), SECOND);
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
Music/Keep/Album/1.mp3
Music/Keep/Album/2.mp3
Music/Keep/Album/3.mp3
Music/Mix.m3u8
Music/Moves/New Name/1.mp3
Music/New/Album/1.mp3
Music/Theirs.m3u8
"
    );
    assert_eq!(
        t.read("player/Music/Mix.m3u8"),
        "#EXTM3U\nKeep/Album/1.mp3\nNew/Album/1.mp3\n"
    );
}

/// Songs go under short names, and those of other software stay. So does
/// Gone's song, which has left the library: a chosen playlist still names it.
#[test]
fn an_ipod() {
    let mut t = Trial::new("today-ipod", "iPod_Control/Music", with_playlists("ipod"));
    fixture_ipod(&t.at("player"), GUID);
    t.first_library();
    t.index();
    assert_eq!(
        t.preview(),
        "\
add Gone/Album/1.mp3 as F06/DM2TGN.mp3
add Keep/Album/1.mp3 as F07/VRLMYX.mp3
add Keep/Album/2.mp3 as F39/M9WH3I.mp3
add Keep/Album/3.mp3 as F05/PIL3PQ.mp3
add Moves/Old Name/1.mp3 as F12/USBVEF.mp3
playlist Dropped.m3u8: Gone/Album/1.mp3
playlist Mix.m3u8: Keep/Album/1.mp3, Gone/Album/1.mp3
"
    );
    synced_then_changed(&mut t, "iPod_Control/Music");
    assert_eq!(
        t.preview(),
        "\
remove F12/USBVEF.mp3
remove Keep/Album/._1.mp3
remove Keep/Album/cover.jpg
move F12/USBVEF.mp3 to Moves/New Name/1.mp3 as F10/73U21K.mp3
replace Keep/Album/2.mp3 as F39/M9WH3I.mp3
replace Keep/Album/3.mp3 as F05/PIL3PQ.mp3
add New/Album/1.mp3 as F19/Z376YC.mp3
playlist Mix.m3u8: Keep/Album/1.mp3, New/Album/1.mp3
"
    );
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
Playlists/Mix.m3u8
iPod_Control/Artwork/ArtworkDB
iPod_Control/Artwork/ArtworkDB.prev
iPod_Control/Device/SysInfo
iPod_Control/Music/F00/ABCD.mp3
iPod_Control/Music/F05/PIL3PQ.mp3
iPod_Control/Music/F06/DM2TGN.mp3
iPod_Control/Music/F07/VRLMYX.mp3
iPod_Control/Music/F10/73U21K.mp3
iPod_Control/Music/F19/Z376YC.mp3
iPod_Control/Music/F39/M9WH3I.mp3
iPod_Control/Music/Theirs.m3u8
iPod_Control/iTunes/iTunesDB
iPod_Control/iTunes/iTunesDB.bak
iPod_Control/iTunes/iTunesDB.prev
"
    );
    assert_eq!(
        t.read("player/Playlists/Mix.m3u8"),
        "#EXTM3U\n/iPod_Control/Music/F07/VRLMYX.mp3\n/iPod_Control/Music/F19/Z376YC.mp3\n"
    );
    // every song on it, Finder's too
    assert_eq!(
        listed(&t),
        "\
:iPod_Control:Music:F00:ABCD.mp3
:iPod_Control:Music:F05:PIL3PQ.mp3
:iPod_Control:Music:F06:DM2TGN.mp3
:iPod_Control:Music:F07:VRLMYX.mp3
:iPod_Control:Music:F10:73U21K.mp3
:iPod_Control:Music:F19:Z376YC.mp3
:iPod_Control:Music:F39:M9WH3I.mp3
"
    );
}

const GUID: &str = "000A27001234ABCD";

/// Where the songs in the iPod's own database are, sorted.
fn listed(t: &Trial) -> String {
    let mut all: Vec<String> = db_track_ids(&t.at("player"))
        .into_iter()
        .map(|(_, at)| at + "\n")
        .collect();
    all.sort();
    all.concat()
}

/// RockWheel reads the songs' own tags: they keep the library's names in
/// `/Music`, and there is no database to write.
#[test]
fn a_rockwheel_ipod() {
    let mut profile = with_playlists("ipod");
    profile["ipod_firmware"] = json!("rockwheel");
    let mut t = Trial::new("today-rockwheel", "Music", profile);
    fs::create_dir_all(t.at("player/iPod_Control")).unwrap();
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST);
    synced_then_changed(&mut t, "Music");
    // a chosen playlist still names it, as on any iPod
    assert_eq!(t.preview(), SECOND.replace("remove Gone/Album/1.mp3\n", ""));
    t.sync();
    assert_eq!(
        t.on_player(),
        "\
DCIM/photo.jpg
Music/Gone/Album/1.mp3
Music/Keep/Album/1.mp3
Music/Keep/Album/2.mp3
Music/Keep/Album/3.mp3
Music/Moves/New Name/1.mp3
Music/New/Album/1.mp3
Music/Theirs.m3u8
Playlists/Mix.m3u8
"
    );
    assert_eq!(
        t.read("player/Playlists/Mix.m3u8"),
        "#EXTM3U\n/Music/Keep/Album/1.mp3\n/Music/New/Album/1.mp3\n"
    );
}

/// An iPod whose playlist is deleted from the library's folder. The sync removes
/// the playlist before it plans the music, so the preview shows that the song
/// only this playlist named goes too.
#[test]
fn an_ipod_playlist_that_is_deleted() {
    let mut t = Trial::new("today-deleted", "Music", with_playlists("ipod"));
    fs::create_dir_all(t.at("player/iPod_Control")).unwrap();
    t.config.settings.active_profile_mut().ipod_firmware = "rockwheel".into();
    t.first_library();
    t.index();
    t.sync();
    fs::remove_dir_all(t.at("library/Gone")).unwrap();
    fs::remove_file(t.at("playlists/Dropped.m3u8")).unwrap();
    t.playlist("Mix.m3u8", &["Keep/Album/1.mp3"]);
    t.index();
    assert_eq!(
        t.preview(),
        "remove Gone/Album/1.mp3\nplaylist Mix.m3u8: Keep/Album/1.mp3\n"
    );
    assert!(t.at("player/Playlists/Dropped.m3u8").exists(), "only shown");
    t.sync();
    assert!(!t.at("player/Playlists/Dropped.m3u8").exists());
    assert!(!t.at("player/Music/Gone").join("Album/1.mp3").exists());
}

/// A Navidrome on localhost with one playlist, "Radio": the songs in the list
/// given back. Returns its address.
fn navidrome(songs: &[&str]) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let songs = Arc::new(Mutex::new(songs.iter().map(|s| s.to_string()).collect()));
    let served: Arc<Mutex<Vec<String>>> = Arc::clone(&songs);
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut request = String::new();
            let _ = BufReader::new(&conn).read_line(&mut request);
            let answer = if request.contains("getPlaylists") {
                json!({ "playlists": { "playlist": [{ "id": "r", "name": "Radio" }] } })
            } else {
                let songs = served.lock().unwrap();
                let entry: Vec<Value> = songs.iter().map(|s| json!({ "path": s })).collect();
                json!({ "playlist": { "id": "r", "name": "Radio", "entry": entry } })
            };
            let mut body = answer;
            body["status"] = json!("ok");
            let body = json!({ "subsonic-response": body }).to_string();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", body.len());
            let _ = write!(conn, "{head}Connection: close\r\n\r\n{body}");
        }
    });
    (url, songs)
}

/// An iPod that gets only a Navidrome playlist, which has other songs since
/// the last sync. The preview shows what leaves the iPod with it, so one yes is
/// enough.
#[test]
fn an_ipod_playlist_that_changed_on_the_server() {
    let mut t = Trial::new(
        "today-radio",
        "Music",
        json!({
            "device_kind": "ipod",
            "ipod_firmware": "rockwheel",
            "selection": {
                "mode": "chosen",
                "include": [{ "playlist": "navidrome", "name": "Radio", "id": "r" }],
            },
        }),
    );
    let cache = t.at("remote.json");
    crate::playlists::TEST_CACHE.with(|c| *c.borrow_mut() = Some(cache));
    fs::create_dir_all(t.at("player/iPod_Control")).unwrap();
    let (url, songs) = navidrome(&["Keep/Album/1.mp3", "Gone/Album/1.mp3"]);
    t.config.settings.sync_steps.navidrome = true;
    t.config.credentials.navidrome_url = url;
    t.config.credentials.navidrome_user = "me".into();
    t.config.credentials.navidrome_password = "made up".into();
    t.first_library();
    t.index();
    t.sync();
    assert!(t.at("player/Music/Gone/Album/1.mp3").exists());
    assert!(
        !t.at("player/Music/Moves").exists(),
        "nothing else is chosen"
    );

    *songs.lock().unwrap() = vec!["Keep/Album/1.mp3".into(), "Keep/Album/2.mp3".into()];
    t.sync();
    assert!(!t.at("player/Music/Gone/Album/1.mp3").exists());
    assert!(t.at("player/Music/Keep/Album/2.mp3").exists());

    // changed again between the preview and the yes: what was shown is what
    // is done, and the rest waits for the next sync
    let preview = t.look();
    *songs.lock().unwrap() = vec!["Keep/Album/1.mp3".into()];
    assert!(matches!(t.say_yes(preview), Outcome::Done(_)));
    assert!(t.at("player/Music/Keep/Album/2.mp3").exists());
    t.sync();
    assert!(!t.at("player/Music/Keep/Album/2.mp3").exists());
}

/// Music under long names on an iPod's Apple side is moved to short names
/// before a sync changes anything, and the plan follows: what was to be
/// removed is, and a replacement of the same size is made.
#[test]
fn an_ipod_with_long_names() {
    let mut t = Trial::new("today-long", "iPod_Control/Music", with_playlists("ipod"));
    fixture_ipod(&t.at("player"), GUID);
    t.first_library();
    t.index();
    t.sync();
    let theirs = "Theirs/Album/9.mp3";
    t.put(
        &format!("player/iPod_Control/Music/{theirs}"),
        song(theirs, 900),
    );
    t.change_everything();
    t.index();
    let changed = crate::ipod::short_path("Keep/Album/2.mp3");
    let plan = t.preview();
    assert!(plan.contains(&format!("remove {theirs}\n")), "{plan}");
    assert!(
        plan.contains(&format!("replace Keep/Album/2.mp3 as {changed}\n")),
        "{plan}"
    );

    t.sync();
    let music = t.at("player/iPod_Control/Music");
    assert!(!music.join(theirs).exists());
    assert!(!music.join(crate::ipod::short_path(theirs)).exists());
}

/// Songs of the library that are on the iPod under long names. The plan
/// removes those names, but the short ones they move to are where the plan
/// wants a song: those are never removed. `follow_moved_songs` has the cases
/// where the plan knows what is in the files.
#[test]
fn an_ipod_with_the_library_under_long_names() {
    let mut t = Trial::new(
        "today-long-library",
        "iPod_Control/Music",
        with_playlists("ipod"),
    );
    fixture_ipod(&t.at("player"), GUID);
    t.first_library();
    t.index();
    let on_ipod = |rel: &str| format!("player/iPod_Control/Music/{rel}");
    // one as it is in the library, one that is not, one the library lacks
    let (same, other, older) = ("Keep/Album/1.mp3", "Keep/Album/2.mp3", "Older/Album/1.mp3");
    let mut longer = song(other, 901);
    longer.extend([0; 5000]);
    t.put(&on_ipod(same), song(same, 100));
    t.put(&on_ipod(other), longer);
    t.put(&on_ipod(older), song(older, 902));
    let id = |t: &Trial, rel: &str| file_id(&t.at(&on_ipod(rel)).to_string_lossy());
    let before = id(&t, same);
    let plan = t.preview();
    for rel in [same, other, older] {
        assert!(plan.contains(&format!("remove {rel}\n")), "{plan}");
    }

    t.sync();
    let after = id(&t, &crate::ipod::short_path(same));
    assert_eq!(before, after, "copied again, not moved");
    // the five of the library, and nothing else
    let songs = t.on_player().matches(".mp3\n").count();
    assert_eq!(songs, 5, "{}", t.on_player());
}

/// The Zune is in memory, and is given the work that the real one gets.
#[test]
fn a_zune() {
    let mut t = Trial::new("zune-today", "none", with_playlists("zune"));
    t.config.settings.active_profile_mut().internal_drive = "zune://today".into();
    let mut zune = Fake::default();
    let mut table = HashMap::new();
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST);
    send_to_zune(&t, &mut zune, &mut table);
    let songs = |zune: &Fake| -> String {
        let paths = zune.paths().into_iter();
        paths
            .filter(|p| p.ends_with(".mp3"))
            .map(|p| p + "\n")
            .collect()
    };
    assert_eq!(
        songs(&zune),
        "\
Music/Gone/Album/Gone 1.mp3
Music/Keep/Album/Keep 1.mp3
Music/Keep/Album/Keep 2.mp3
Music/Keep/Album/Keep 3.mp3
Music/Moves/Old Name/Moves 1.mp3
"
    );
    // whose song is it: those of other software are no part of the plan
    let theirs = Track {
        title: "9".into(),
        album_artist: "Theirs".into(),
        album: "Album".into(),
        extension: "mp3".into(),
        ..Track::default()
    };
    let mut writer = Writer::new(&mut zune, 1);
    writer.push(&theirs, b"9", None, &mut |_| {}).unwrap();
    t.change_everything();
    t.index();
    // no leftovers: nothing but songs goes on a Zune
    let second = SECOND
        .replace("remove Keep/Album/._1.mp3\n", "")
        .replace("remove Keep/Album/cover.jpg\n", "")
        .replace("remove Theirs/Album/9.mp3\n", "");
    assert_eq!(t.preview(), second);
    let track = |table: &HashMap<u32, ZuneObject>, rel: &str| {
        let found = table.values().find(|o| slashes(&o.rel) == rel);
        found.map(|o| o.handle)
    };
    let moved = track(&table, "Moves/Old Name/1.mp3");
    let playlists = send_to_zune(&t, &mut zune, &mut table);
    assert!(moved.is_some());
    assert_eq!(
        moved,
        track(&table, "Moves/New Name/1.mp3"),
        "not sent again"
    );
    // a renamed file keeps the name it went on with
    assert_eq!(
        songs(&zune),
        "\
Music/Keep/Album/Keep 1.mp3
Music/Keep/Album/Keep 2.mp3
Music/Keep/Album/Keep 3.mp3
Music/Moves/Old Name/Moves 1.mp3
Music/New/Album/New 1.mp3
Music/Theirs/Album/9.mp3
"
    );
    let mix = ["Keep/Album/1.mp3", "New/Album/1.mp3"].map(String::from);
    assert_eq!(playlists.len(), 1);
    assert_eq!(slashes(&playlists["Mix.m3u8"].join(" ")), mix.join(" "));
    assert_eq!(
        t.preview(),
        "playlist Mix.m3u8: Keep/Album/1.mp3, New/Album/1.mp3\n",
        "nothing more to do"
    );
}

/// What `sync_library` does on a Zune between opening it and closing it.
fn send_to_zune(
    t: &Trial,
    zune: &mut Fake,
    table: &mut HashMap<u32, ZuneObject>,
) -> HashMap<String, Vec<String>> {
    let report = t.scan();
    let plan = report.plan.as_ref().unwrap();
    let jobs = build_copy_jobs(&t.config, plan, &report.device_scans);
    let mut work = zune_work("zune://today", &report, &jobs);
    work.library = t.config.library();
    for (old, _) in &work.moves {
        let taken_off = work.removals.iter().any(|r| r.eq_ignore_ascii_case(old));
        assert!(!taken_off, "{old} is moved, not removed");
    }
    let mut cat = Catalog::open(None).unwrap();
    let mut result = SyncResult::default();
    crate::zune::upload::apply(
        "today",
        &mut Writer::new(zune, 1),
        table,
        &work,
        None,
        &mut cat,
        &mut result,
        &mut |_, _, _| {},
    );
    assert_eq!((result.failed, result.skipped), (0, 0), "{:?}", result.logs);
    // and listing it again
    let objects: Vec<ZuneObject> = table.values().cloned().collect();
    let rows: Vec<FileRow> = objects
        .iter()
        .map(|o| FileRow {
            rel: o.rel.clone(),
            size: o.size,
            content_key: o.content_key.clone(),
            ..FileRow::default()
        })
        .collect();
    cat.set_zune_objects("today", &objects).unwrap();
    cat.replace_dest_rows(catalog::KIND_INTERNAL, "zune://today", &rows)
        .unwrap();
    plan.zune_playlists().0
}

/// Without a choice the whole library goes on, artist by artist while there
/// is room, without the folders left out in Settings, and no playlists.
#[test]
fn a_player_nothing_was_chosen_for() {
    let mut t = Trial::new("today-all", "MUSIC", json!({ "device_kind": "cinder" }));
    t.first_library();
    t.index();
    assert_eq!(t.preview(), FIRST.split("playlist ").next().unwrap());
    t.sync();
    t.config.settings.excluded_albums = "Moves; Unknown".into();
    assert_eq!(t.preview(), "remove Moves/Old Name/1.mp3\n");
    // room for Gone's song and Moves' one, not for the three of Keep
    t.config.settings.excluded_albums.clear();
    let size = song("Gone/Album/1.mp3", 1).len() as f64;
    let profile = t.config.settings.active_profile_mut();
    profile.internal_max_gb = 2.5 * size / 1024f64.powi(3);
    assert_eq!(
        t.preview(),
        "remove Keep/Album/1.mp3\nremove Keep/Album/2.mp3\nremove Keep/Album/3.mp3\n"
    );
}

/// `sample_gb` in its settings: whole albums, the same ones every time, and
/// not used once music is chosen. Here on the card of a Walkman.
#[test]
fn a_walkman_with_a_sample_of_albums_on_its_card() {
    let size = song("Gone/Album/1.mp3", 1).len() as f64;
    let gb = |songs: f64| songs * size / 1024f64.powi(3);
    let profile = json!({
        "device_kind": "cinder", "dest": "sd", "sd_max_gb": 1.0,
        "sample_gb": gb(2.5), "sample_seed": 7,
    });
    let mut t = Trial::new("today-sample", "MUSIC", profile);
    t.put("card/.sony-sync-serial", "today-sample-sd");
    fs::create_dir_all(t.at("card/MUSIC")).unwrap();
    let card = t.at("card/MUSIC").to_string_lossy().into_owned();
    t.config.settings.active_profile_mut().sd_drive = card;
    t.first_library();
    t.index();
    let logged = |t: &mut Trial, line: &str| {
        let logs = t.look().report.result.logs;
        assert!(logs.iter().any(|l| l.contains(line)), "{logs:#?}");
    };
    // the three songs of Keep are too much for it
    assert_eq!(
        t.preview(),
        "add Gone/Album/1.mp3\nadd Moves/Old Name/1.mp3\n"
    );
    logged(&mut t, "Sample: 2 of 3 albums");
    t.sync();
    // the room on the card is a limit too
    t.config.settings.active_profile_mut().sd_max_gb = gb(1.5);
    logged(&mut t, "Sample: 1 of 3 albums");
    t.config.settings.active_profile_mut().sd_max_gb = 1.0;

    t.config.settings.active_profile_mut().selection = serde_json::from_value(json!({
        "mode": "chosen", "include": [{ "artist": "Gone" }],
    }))
    .unwrap();
    assert_eq!(t.preview(), "remove Moves/Old Name/1.mp3\n");
    logged(&mut t, "sample_gb is not used while music is chosen");

    // neither: all of it
    let profile = t.config.settings.active_profile_mut();
    profile.selection = Default::default();
    profile.sample_gb = 0.0;
    assert_eq!(
        t.preview(),
        "add Keep/Album/1.mp3\nadd Keep/Album/2.mp3\nadd Keep/Album/3.mp3\n"
    );
    logged(&mut t, "Keep -> SD Card");
}

/// Set to only add and update: nothing is removed, and a renamed song is
/// copied again instead of moved.
#[test]
fn a_player_that_keeps_what_it_has() {
    let mut profile = with_playlists("cinder");
    profile["keep_existing"] = json!(true);
    let mut t = Trial::new("today-keep", "MUSIC", profile);
    synced_then_changed(&mut t, "MUSIC");
    let before = files(&t.at("player"));
    assert_eq!(
        t.preview(),
        "\
replace Keep/Album/2.mp3
replace Keep/Album/3.mp3
add Moves/New Name/1.mp3
add New/Album/1.mp3
playlist Mix.m3u8: Keep/Album/1.mp3, New/Album/1.mp3
"
    );
    t.sync();
    let after = files(&t.at("player"));
    let gone: Vec<&String> = before.keys().filter(|p| !after.contains_key(*p)).collect();
    // only a playlist of the app's own, which would now be empty
    assert_eq!(
        gone,
        ["MUSIC/Dropped.m3u8", "cinder_playlists/Dropped.m3u8"]
    );
}

/// A library that is away, or with nothing left to sync, plans nothing: that
/// would clear the player.
#[test]
fn without_music_there_is_no_plan() {
    let mut t = Trial::new("today-none", "MUSIC", json!({ "device_kind": "cinder" }));
    t.first_library();
    t.index();
    t.sync();
    let before = files(&t.at("player"));
    t.config.settings.excluded_albums = "Keep; Moves; Gone".into();
    let nothing_left = t.preview();
    assert!(nothing_left.starts_with("no plan: "), "{nothing_left}");
    t.config.settings.excluded_albums.clear();
    fs::rename(t.at("library"), t.at("elsewhere")).unwrap();
    let away = t.preview();
    assert!(away.starts_with("no plan: "), "{away}");
    assert_ne!(away, nothing_left);
    assert!(before == files(&t.at("player")));
}

/// Whatever kind of player it is: a folder in the library is not one. The
/// whole sync stops, also after a preview was said yes to.
#[test]
fn a_target_in_the_library_stops_every_kind_of_sync() {
    for (i, (kind, firmware)) in [
        ("cinder", ""),
        ("stock", ""),
        ("android-walkman", ""),
        ("ipod", ""),
        ("ipod", "rockwheel"),
    ]
    .iter()
    .enumerate()
    {
        let mut t = Trial::new(&format!("today-refused-{i}"), "MUSIC", with_playlists(kind));
        t.first_library();
        t.index();
        t.put_song("iPod_Control/Music/9.mp3", 9);
        fixture_ipod(&t.at("library"), GUID);
        let inside = t.at("library/iPod_Control/Music");
        let profile = t.config.settings.active_profile_mut();
        profile.internal_drive = inside.to_string_lossy().into_owned();
        profile.ipod_firmware = firmware.to_string();
        // plugged in there, or its folder would only be forgotten
        let found = DetectedDevice::new(&profile.internal_drive, "", profile.device_kind);
        t.config.detected = vec![found];
        let before = files(t.tmp.path());
        let plan = t.preview();
        assert!(plan.contains("inside your music library"), "{kind}: {plan}");
        let Outcome::Stopped(why) = t.confirm() else {
            panic!("{kind}: a sync into the library")
        };
        assert!(why.contains("inside your music library"), "{kind}: {why}");
        assert!(
            files(t.tmp.path()) == before,
            "{kind}: something was written"
        );
    }
}

/// A song is moved over from the player's other drive, but not when that is
/// set to a folder in the library: then it is copied.
#[test]
fn nothing_is_moved_out_of_the_library() {
    let mut t = Trial::new("today-other-drive", "MUSIC", with_playlists("cinder"));
    t.put_song("MUSIC/Album/1.mp3", 100);
    let other = t.at("library/MUSIC").to_string_lossy().into_owned();
    t.config.settings.active_profile_mut().sd_drive = other.clone();
    let song = storage::join(&other, &["Album/1.mp3"]);
    let job = CopyJob {
        src: song.clone(),
        dst: storage::join(&t.config.dest_drive(), &["Album/1.mp3"]),
        rel_path: "Album/1.mp3".into(),
        adopt_from: song.clone(),
        op: CopyOp::Adopt,
        ..CopyJob::default()
    };
    let before = files(&t.at("library"));
    let done = execute_copies(&t.config, &[job], &mut |_, _, _| {});
    assert_eq!((done.copied, done.failed), (1, 0), "{:?}", done.logs);
    assert!(files(&t.at("library")) == before);
    assert!(t.at("player/MUSIC/Album/1.mp3").is_file());
}

/// What is at the player's folder can change during a sync. Here the library
/// is there by the time the likes are done: the steps after that ask again.
#[cfg(unix)]
#[test]
fn a_target_that_turns_into_the_library_during_a_sync_is_left_alone() {
    for firmware in ["", "rockwheel"] {
        let mut t = Trial::new(
            &format!("today-swapped-{firmware}"),
            "iPod_Control/Music",
            with_playlists("ipod"),
        );
        t.config.settings.active_profile_mut().ipod_firmware = firmware.into();
        fixture_ipod(&t.at("player"), GUID);
        t.first_library();
        t.index();
        // all that a wrong write would need
        fixture_ipod(&t.at("library"), GUID);
        t.put(
            "library/iPod_Control/Music/._1.mp3",
            [0, 5, 0x16, 7, 0, 2, 0, 0],
        );
        let library = files(&t.at("library"));
        let report = t.scan();
        let mut swap = |_: &mut SyncResult| {
            fs::rename(t.at("player"), t.at("away")).unwrap();
            std::os::unix::fs::symlink(t.at("library"), t.at("player")).unwrap();
        };
        let done = sync_library_with(&t.config, &report, false, &mut swap, &mut |_, _, _| {});
        assert_eq!((done.copied, done.failed), (5, 1), "{:?}", done.logs);
        let said = |l: &String| l.contains("it is inside your music library");
        assert!(done.logs.iter().any(said), "{:?}", done.logs);
        assert!(
            files(&t.at("library")) == library,
            "the library was changed"
        );
    }
}

/// No folder to sync to, as with the music set to go to an SD card that was
/// never found. Paths on the player would be ones in the folder the app was
/// started from. The plan is still made: it shows what is in the library.
#[test]
fn without_a_player_folder_a_sync_stops() {
    for (dest, says) in [("sd", "SD card"), ("internal", "No player")] {
        let mut t = Trial::new("today-nowhere", "MUSIC", with_playlists("cinder"));
        t.first_library();
        t.index();
        let profile = t.config.settings.active_profile_mut();
        profile.dest = dest.into();
        profile.internal_drive.clear();
        assert_eq!(t.config.dest_drive(), "");
        // first, as nothing below may run without it
        let why = t.config.target_refusal().expect("nowhere to write to");
        assert!(why.contains(says), "{why}");

        let report = t.scan();
        assert_eq!(plan_text(&t.config, &report), FIRST);
        let shown = sync_library(&t.config, &report, true, &mut |_, _, _| {}).logs;
        assert_eq!(shown[0], format!("A sync would stop here: {why}"));
        let before = files(t.tmp.path());
        assert!(matches!(t.confirm(), Outcome::Stopped(w) if w == why));
        // and each step by itself
        let done = sync_library(&t.config, &report, false, &mut |_, _, _| {});
        assert_eq!(done.logs, [why.as_str(), "Nothing was changed."]);
        let plan = report.plan.as_ref().unwrap();
        let jobs = build_copy_jobs(&t.config, plan, &report.device_scans);
        let copied = execute_copies(&t.config, &jobs, &mut |_, _, _| {});
        assert_eq!((copied.copied, copied.failed), (0, 5));
        assert_eq!(write_playlist_files(&t.config, plan), [why]);
        assert!(files(t.tmp.path()) == before);
        assert!(!Path::new("Keep/Album/1.mp3").exists());
    }
}

/// The copy a sync once made inside the library: no player gets it again.
#[test]
fn a_synced_folder_in_the_library_goes_on_no_player() {
    let mut t = Trial::new("today-copy", "MUSIC", with_playlists("cinder"));
    t.first_library();
    t.put_song("MUSIC/Album/1.mp3", 700);
    t.put(
        &format!("library/MUSIC/{}", crate::manifest::MANIFEST_NAME),
        "#\n",
    );
    t.index();
    assert_eq!(t.preview(), FIRST);
    t.sync();
    assert!(!t.at("player/MUSIC/MUSIC").exists());
}

/// The likes come after the files on every player that is a drive, so that their
/// list names what was just copied. A Zune's need a real one.
#[test]
fn every_sync_ends_with_the_likes() {
    for kind in ["cinder", "stock", "android-walkman", "ipod"] {
        let music = if kind == "ipod" {
            "iPod_Control/Music"
        } else {
            "MUSIC"
        };
        let mut profile = json!({ "device_kind": kind });
        if kind == "ipod" {
            profile["ipod_guid"] = json!("000A27001234ABCD");
        }
        let t = Trial::new(&format!("today-likes-{kind}"), music, profile);
        if kind == "ipod" {
            fixture_ipod(&t.at("player"), "000A27001234ABCD");
        }
        t.first_library();
        t.index();
        let report = t.scan();
        let mut on_it = Vec::new();
        let mut likes = |result: &mut SyncResult| {
            on_it.push(t.on_player().matches(".mp3").count());
            result.log("Likes: here");
        };
        let done = sync_library_with(&t.config, &report, false, &mut likes, &mut |_, _, _| {});
        let planned = report.plan.as_ref().unwrap().desired_files.len();
        assert_eq!(on_it, [planned], "{kind}: {:#?}", done.logs);
        assert!(done.logs.contains(&"Likes: here".to_string()));
    }
}

/// The iPod's Liked Songs names Gone's song. That alone neither brings it nor
/// keeps it there.
#[test]
fn liked_songs_go_on_an_ipod_only_when_chosen() {
    let artist = |name: &str| json!({ "artist": name });
    let chosen = |names: Vec<Value>| {
        json!({
            "device_kind": "ipod",
            "ipod_firmware": "rockwheel",
            "selection": { "mode": "chosen", "include": names },
        })
    };
    let profile = chosen(vec![artist("Keep"), artist("Gone")]);
    let mut t = Trial::new("today-liked", "Music", profile);
    fs::create_dir_all(t.at("player/iPod_Control")).unwrap();
    t.first_library();
    t.index();
    t.sync();
    let liked = "#EXTM3U\n/Music/Gone/Album/1.mp3\n/Music/Moves/Old Name/1.mp3\n";
    t.put("player/Playlists/Liked Songs.m3u8", liked);
    assert_eq!(t.preview(), "");
    t.config.settings.active_profile_mut().selection =
        serde_json::from_value(json!({ "mode": "chosen", "include": [artist("Keep")] })).unwrap();
    assert_eq!(t.preview(), "remove Gone/Album/1.mp3\n");
}

/// A library of two folders: `library` and `more`.
fn two_folders(name: &str, music: &str, profile: Value) -> Trial {
    let mut t = Trial::new(name, music, profile);
    t.first_library();
    t.put("more/Keep/Second/1.mp3", song("Keep/Second/1.mp3", 401));
    t.put("more/Other/Album/1.mp3", song("Other/Album/1.mp3", 402));
    let more = t.at("more").to_string_lossy().into_owned();
    // by an absolute path in one folder, and one inside the library
    t.playlist(
        "Mix.m3u8",
        &["Gone/Album/1.mp3", &format!("{more}/Other/Album/1.mp3")],
    );
    t.config.settings.extra_source_dirs = vec![more];
    t
}

const BOTH: &str = "\
Gone/Album/1.mp3
Keep/Album/1.mp3
Keep/Album/2.mp3
Keep/Album/3.mp3
Keep/Second/1.mp3
Moves/Old Name/1.mp3
Other/Album/1.mp3
";

fn songs_on(t: &Trial) -> String {
    let mut out = String::new();
    for line in t.on_player().lines().filter(|l| l.ends_with(".mp3")) {
        out += line.trim_start_matches("MUSIC/");
        out.push('\n');
    }
    out
}

#[test]
fn two_folders_are_one_library() {
    let mut t = two_folders("two-one", "MUSIC", with_playlists("cinder"));
    t.index();
    let first = t.preview();
    assert!(
        first.contains("playlist Mix.m3u8: Gone/Album/1.mp3, Other/Album/1.mp3\n"),
        "{first}"
    );
    let Outcome::Done(logs) = t.confirm() else {
        panic!("the sync did not run")
    };
    assert!(!logs.iter().any(|l| l.contains("fail")), "{logs:#?}");
    assert_eq!(songs_on(&t), BOTH);
    for (on_player, from) in [
        ("Keep/Album/1.mp3", "library"),
        ("Keep/Second/1.mp3", "more"),
        ("Other/Album/1.mp3", "more"),
    ] {
        let read = |rel: String| fs::read(t.at(&rel)).unwrap();
        assert!(
            read(format!("player/MUSIC/{on_player}")) == read(format!("{from}/{on_player}")),
            "{on_player}"
        );
    }
    let again = t.preview();
    assert!(again.lines().all(|l| l.starts_with("playlist ")), "{again}");

    // an artist chosen is the artist in both
    let chosen = json!({ "mode": "chosen", "include": [{ "artist": "Keep" }] });
    t.config.settings.active_profile_mut().selection = serde_json::from_value(chosen).unwrap();
    let plan = t.preview();
    assert!(!plan.contains("remove Keep/"), "{plan}");
    assert!(plan.contains("remove Other/Album/1.mp3"), "{plan}");
}

/// The songs of the folder that is away are not deleted ones.
#[test]
fn neither_folder_may_be_away() {
    let mut t = two_folders("two-away", "MUSIC", with_playlists("cinder"));
    t.index();
    assert!(matches!(t.confirm(), Outcome::Done(_)));
    assert_eq!(songs_on(&t), BOTH);
    for folder in ["library", "more"] {
        let away = t.at("away");
        let stays = |t: &mut Trial, why: &str| {
            let preview = t.look();
            assert!(preview.report.plan.is_none(), "{folder} {why}");
            assert!(preview.report.stale_files.is_empty(), "{folder} {why}");
            assert!(
                matches!(t.say_yes(preview), Outcome::Stopped(_)),
                "{folder} {why}"
            );
            cleanup_stale(&t.config, &t.scan(), false, &mut |_, _, _| {});
            assert_eq!(songs_on(t), BOTH, "{folder} {why}");
        };
        fs::rename(t.at(folder), &away).unwrap();
        stays(&mut t, "missing");
        fs::create_dir(t.at(folder)).unwrap();
        stays(&mut t, "an empty mount point");
        fs::create_dir_all(t.at(folder).join("Keep/Album")).unwrap();
        fs::remove_dir_all(t.at(folder)).unwrap();
        fs::rename(&away, t.at(folder)).unwrap();
        let back = t.preview();
        assert!(back.lines().all(|l| l.starts_with("playlist ")), "{back}");
    }
    // never indexed, and with nothing in it: no part of the plan goes ahead
    t.config.settings.extra_source_dirs = vec![t.at("hollow").to_string_lossy().into_owned()];
    fs::create_dir_all(t.at("hollow/Artist/Album")).unwrap();
    assert!(t.preview().starts_with("no plan: "));
}

#[test]
fn a_folder_is_added_and_taken_out() {
    let mut t = two_folders("two-changed", "MUSIC", with_playlists("cinder"));
    let more = std::mem::take(&mut t.config.settings.extra_source_dirs);
    t.index();
    assert!(matches!(t.confirm(), Outcome::Done(_)));
    assert!(!songs_on(&t).contains("Other/"));
    // not indexed by hand: the preview does it
    t.config.settings.extra_source_dirs = more;
    let plan = t.preview();
    assert!(!plan.contains("remove "), "{plan}");
    assert!(plan.contains("Other/Album/1.mp3"), "{plan}");
    assert!(matches!(t.confirm(), Outcome::Done(_)));
    assert_eq!(songs_on(&t), BOTH);
    t.config.settings.extra_source_dirs.clear();
    let plan = t.preview();
    let removed: Vec<&str> = plan.lines().filter(|l| l.starts_with("remove ")).collect();
    assert_eq!(
        removed,
        ["remove Keep/Second/1.mp3", "remove Other/Album/1.mp3"]
    );
}

#[test]
fn a_path_in_both_folders_is_the_first_ones() {
    let mut t = two_folders("two-doubles", "MUSIC", with_playlists("cinder"));
    // the same path but for its capitals
    t.put("more/keep/album/1.mp3", song("Keep/Album/1.mp3", 999));
    t.index();
    let report = t.scan();
    assert_eq!(report.doubles.len(), 1, "{:?}", report.doubles);
    let shown = t.look().logs.join("\n");
    assert!(shown.contains("1 song(s) are at the same path"), "{shown}");
    assert!(matches!(t.confirm(), Outcome::Done(_)));
    assert!(
        fs::read(t.at("player/MUSIC/Keep/Album/1.mp3")).unwrap()
            == fs::read(t.at("library/Keep/Album/1.mp3")).unwrap()
    );
    let again = t.preview();
    assert!(again.lines().all(|l| l.starts_with("playlist ")), "{again}");
}

#[test]
fn folders_in_each_other_and_players_in_them_are_refused() {
    let mut t = two_folders("two-inside", "MUSIC", with_playlists("cinder"));
    t.config.settings.extra_source_dirs = vec![t.at("library/Keep").to_string_lossy().into()];
    let plan = t.preview();
    assert!(plan.contains("one in the other"), "{plan}");
    // a player's folder in the second music folder
    t.config.settings.extra_source_dirs = vec![t.at("player").to_string_lossy().into()];
    assert!(t.config.target_refusal().is_some());
}

/// The Zune gets both folders' songs, and knows them all again.
#[test]
fn a_zune_and_two_folders() {
    let mut t = two_folders("zune-two", "none", with_playlists("zune"));
    t.config.settings.active_profile_mut().internal_drive = "zune://today-two".into();
    t.index();
    let report = t.scan();
    let plan = report.plan.as_ref().unwrap();
    let jobs = build_copy_jobs(&t.config, plan, &report.device_scans);
    assert_eq!(jobs.len(), 7);
    assert!(jobs.iter().all(|j| Path::new(&j.src).is_file()));

    // its tracks, listed by their tags alone, are matched to both folders
    let cat = Catalog::open(None).unwrap();
    let rows = t.config.library().rows(&cat);
    let tracks: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| crate::zune::library::DeviceTrack {
            handle: i as u32 + 1,
            title: r.title.clone(),
            artist: r.artist.clone(),
            album: r.album.clone(),
            ..Default::default()
        })
        .collect();
    let matched = crate::zune::library::match_tracks(&tracks, &HashMap::new(), &rows);
    assert_eq!((matched.adopted.len(), matched.foreign.len()), (7, 0));
}
