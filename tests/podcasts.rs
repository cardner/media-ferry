//! Podcasts from a feed onto a pretend iPod with RockWheel, through the same
//! calls the app makes. Everything is in a temp folder; the feed is served
//! from this computer.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use lofty::file::TaggedFileExt;
use lofty::tag::{Accessor, ItemKey};
use media_ferry::catalog::Catalog;
use media_ferry::podcast::rules::{Rule, ShowRule};
use media_ferry::podcast::store::Store;
use media_ferry::podcast::sync as podcasts;
use media_ferry::sync::{self, AppConfig, ScanOpts};

/// Silent MPEG audio: 128 kbit/s, 44.1 kHz.
fn mp3(frames: usize) -> Vec<u8> {
    let mut one = vec![0xff, 0xfb, 0x90, 0x00];
    one.resize(417, 0);
    one.repeat(frames)
}

fn feed(base: &str) -> String {
    let items: String = (1..=4)
        .rev()
        .map(|n| {
            format!(
                "<item><title>Part {n}: who/what?</title><guid>g{n}</guid>\
                 <pubDate>0{n} Dec 2026 08:00:00 +0000</pubDate>\
                 <enclosure url=\"{base}/{n}.mp3\" length=\"41700\" type=\"audio/mpeg\"/></item>"
            )
        })
        .collect();
    format!(
        "<rss xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\"><channel>\
         <title>Salt &amp; Tide</title><itunes:author>Dara Finch</itunes:author>{items}</channel></rss>"
    )
}

/// Serves the feed and its episodes; episode 3 is missing.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let rss = feed(&base);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut line = String::from("-");
            while !line.trim().is_empty() {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let (status, body) = match path.as_str() {
                "/rss" => ("200 OK", rss.clone().into_bytes()),
                "/3.mp3" => ("404 Not Found", Vec::new()),
                _ => ("200 OK", mp3(100)),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    base
}

/// What RockWheel's database says of files: path, plays, place in ms.
fn database(root: &Path, files: &[(&str, i32, i32)]) {
    const MAGIC: i32 = 0x5257_4403;
    let mut names: Vec<u8> = [MAGIC, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut index: Vec<u8> = [MAGIC, 0, files.len() as i32, 1, 2, 0, 32, 104]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    for (i, (path, plays, place)) in files.iter().enumerate() {
        let mut entry = [0i32; 26];
        entry[4] = names.len() as i32;
        entry[15] = *plays;
        entry[21] = *place;
        let text = format!("/<HDD0>/{path}\0");
        names.extend((text.len() as i32).to_le_bytes());
        names.extend((i as i32).to_le_bytes());
        names.extend(text.as_bytes());
        index.extend(entry.iter().flat_map(|v| v.to_le_bytes()));
    }
    fs::write(root.join(".rockbox/database_idx.tcd"), index).unwrap();
    fs::write(root.join(".rockbox/database_4.tcd"), names).unwrap();
}

struct Pretend {
    tmp: tempfile::TempDir,
    config: AppConfig,
    ipod: PathBuf,
    show: String,
}

impl Pretend {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path();
        std::env::set_var("SONY_SYNC_ROOT", at);
        std::env::set_var("SONY_SYNC_CATALOG", at.join("catalog.sqlite"));
        std::env::set_var("SONY_SYNC_PODCASTS", at.join("podcasts.json"));
        std::env::set_var("SONY_SYNC_CREDENTIALS", at.join("credentials.json"));
        let library = at.join("library");
        let playlists = at.join("playlists");
        let ipod = at.join("ipod");
        for dir in [
            library.join("Ann/Album"),
            playlists.clone(),
            ipod.join("iPod_Control/iTunes"),
            ipod.join(".rockbox"),
            ipod.join("Music"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(library.join("Ann/Album/1.mp3"), mp3(50)).unwrap();

        let mut store = Store::load().unwrap();
        let (show, _) = store.follow(&format!("{}/rss", serve()), "x").unwrap();
        store.save().unwrap();

        let mut settings = media_ferry::walkman::SyncSettings {
            source_dir: library.to_string_lossy().into_owned(),
            playlist_dir: playlists.to_string_lossy().into_owned(),
            auto_detect_drives: false,
            active_device: "ipod".into(),
            ..Default::default()
        };
        let mut profile = media_ferry::walkman::DeviceProfile {
            name: "ipod".into(),
            internal_drive: ipod.join("Music").to_string_lossy().into_owned(),
            internal_serial: "PRETEND".into(),
            dest: "internal".into(),
            device_kind: media_ferry::walkman::KIND_IPOD.into(),
            ipod_firmware: "rockwheel".into(),
            ..Default::default()
        };
        profile.podcasts.shows.insert(
            show.clone(),
            ShowRule {
                rule: Rule::NewestUnplayed,
                count: 3,
                ..Default::default()
            },
        );
        settings.devices.insert("ipod".into(), profile);
        let config = AppConfig {
            settings,
            credentials: Default::default(),
            detected: Vec::new(),
            new_walkman: String::new(),
        };
        Self {
            tmp,
            config,
            ipod,
            show,
        }
    }

    fn sync(&self) -> String {
        let mut logs = Vec::new();
        podcasts::prepare(&self.config, 0, &mut logs, &mut |_, _, _| {});
        let report =
            sync::build_scan_report(&self.config, ScanOpts::BEFORE_SYNC, &mut |_, _, _| {});
        let done = sync::sync_library(&self.config, &report, false, &mut |_, _, _| {});
        logs.extend(done.logs);
        logs.join("\n")
    }

    fn preview(&self) -> String {
        podcasts::preview(&self.config, 0, &mut |_, _, _| {}).join("\n")
    }

    fn on_ipod(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.ipod.join("Podcasts/Salt & Tide"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn rule(&mut self) -> &mut ShowRule {
        let profile = self.config.settings.active_profile_mut();
        profile.podcasts.shows.get_mut(&self.show).unwrap()
    }
}

const FOUR: &str = "2026-12-04 Part 4_ who_what_.mp3";
const TWO: &str = "2026-12-02 Part 2_ who_what_.mp3";
const ONE: &str = "2026-12-01 Part 1_ who_what_.mp3";

#[test]
fn episodes_go_on_are_played_and_come_off() {
    let mut p = Pretend::new();
    // a podcast someone put there without this app
    let own = p.ipod.join("Podcasts/Mine/talk.mp3");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, mp3(5)).unwrap();

    // the preview says it all and writes nothing
    let text = p.preview();
    assert!(
        text.contains("0 episode(s) would be removed, 3 added"),
        "{text}"
    );
    assert!(p.on_ipod().is_empty());

    let text = p.sync();
    assert!(text.contains("could not download Part 3"), "{text}");
    assert!(text.contains("2 episode(s) copied, 0 failed"), "{text}");
    assert_eq!(p.on_ipod(), [TWO, FOUR]);
    assert!(p.ipod.join("Music/Ann/Album/1.mp3").is_file(), "{text}");

    let file = lofty::read_from_path(p.ipod.join("Podcasts/Salt & Tide").join(FOUR)).unwrap();
    let tag = file.primary_tag().unwrap();
    assert_eq!(tag.title().as_deref(), Some("Part 4: who/what?"));
    assert_eq!(tag.album().as_deref(), Some("Salt & Tide"));
    assert_eq!(tag.artist().as_deref(), Some("Dara Finch"));
    assert_eq!(tag.genre().as_deref(), Some("Podcast"));
    assert_eq!(tag.get_string(&ItemKey::RecordingDate), Some("2026-12-04"));
    // the download is as it came, with nothing left beside it
    let downloads = p.tmp.path().join(".sony-sync/podcasts");
    let kept: Vec<PathBuf> = fs::read_dir(downloads)
        .unwrap()
        .flat_map(|d| fs::read_dir(d.unwrap().path()).unwrap())
        .map(|f| f.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(kept.iter().all(|f| fs::read(f).unwrap() == mp3(100)));

    // nothing new: nothing is written again
    let text = p.sync();
    assert!(!text.contains("+ podcast"), "{text}");
    assert_eq!(p.on_ipod(), [TWO, FOUR]);

    // 4 was left part way, which RockWheel counts as a play too; 2 finished
    database(
        &p.ipod,
        &[
            (&format!("Podcasts/Salt & Tide/{FOUR}"), 1, 61_000),
            (&format!("podcasts/salt & tide/{TWO}"), 1, 0),
        ],
    );
    let text = p.sync();
    assert!(
        text.contains("- podcast: Part 2: who/what? (played)"),
        "{text}"
    );
    assert_eq!(p.on_ipod(), [ONE, FOUR]);
    let cat = Catalog::open(None).unwrap();
    let all = cat.podcast_episodes(&p.show);
    let known = |id: &str| all.iter().find(|e| e.id == id).unwrap().clone();
    assert!(known("g2").played && !known("g4").played);
    assert_eq!(known("g4").position_ms, 61_000);
    drop(cat);

    // deleted on the iPod: it does not come back
    fs::remove_file(p.ipod.join("Podcasts/Salt & Tide").join(ONE)).unwrap();
    let text = p.sync();
    assert!(text.contains("1 episode deleted on the iPod"), "{text}");
    assert_eq!(p.on_ipod(), [FOUR]);

    // off: its episodes and folder go, and nobody else's
    p.rule().off = true;
    p.sync();
    assert!(!p.ipod.join("Podcasts/Salt & Tide").exists());
    assert!(own.is_file() && p.ipod.join("Music/Ann/Album/1.mp3").is_file());

    // a feed that can't be reached takes nothing off
    p.rule().off = false;
    p.sync();
    assert_eq!(p.on_ipod(), [FOUR]);
    let mut store = Store::load().unwrap();
    for show in &mut store.podcasts {
        show.checked = 0;
        show.url = "http://127.0.0.1:9/rss".into();
    }
    store.save().unwrap();
    let text = p.sync();
    assert!(text.contains("could not check"), "{text}");
    assert_eq!(p.on_ipod(), [FOUR]);

    // unfollowed: they stay unless asked to come off
    let mut store = Store::load().unwrap();
    store.unfollow(&p.show);
    store.save().unwrap();
    let text = p.preview();
    assert!(
        text.contains("1 episode of podcasts you no longer follow"),
        "{text}"
    );
    p.sync();
    assert_eq!(p.on_ipod(), [FOUR]);
    p.rule().off = true;
    p.sync();
    assert!(p.on_ipod().is_empty());

    // another firmware gets none, and says so
    p.config.settings.active_profile_mut().ipod_firmware = "stock".into();
    assert!(podcasts::unsupported(&p.config).contains("RockWheel"));
    assert!(p.preview().is_empty());
}
