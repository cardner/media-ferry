//! Podcasts from a feed onto pretend iPods with RockWheel and RepriseOS, through
//! the same calls the app makes. Everything is in a temp folder; the feed is served
//! from this computer.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

use lofty::file::TaggedFileExt;
use lofty::tag::{Accessor, ItemKey};
use media_ferry::catalog::Catalog;
use media_ferry::ipod::chunk::{Chunk, ITunesDb};
use media_ferry::ipod::{build, hash58};
use media_ferry::player::PlayerKind;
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

const GUID: &str = "000A27001234ABCD";

/// Whether the test of this name has the process for itself. If not, it is run in
/// a new one, and passed when this returns.
///
/// Where the app keeps its files is one setting for the whole program: in one
/// process, the tests would have to take turns.
fn alone(name: &str) -> bool {
    const ALONE: &str = "MEDIA_FERRY_TEST_ALONE";
    if std::env::var(ALONE).is_ok_and(|v| v == name) {
        return true;
    }
    let run = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env(ALONE, name)
        .output()
        .unwrap();
    let said = [run.stdout, run.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    // no test of that name is a success too
    let passed = run.status.success() && said.contains("1 passed");
    assert!(passed, "{said}");
    false
}

fn feed(base: &str, cover: bool) -> String {
    let image = if cover {
        format!("<itunes:image href=\"{base}/cover.png\"/>")
    } else {
        String::new()
    };
    let items: String = (1..=4)
        .rev()
        .map(|n| {
            format!(
                "<item><title>Part {n}: who/what?</title><guid>g{n}</guid>\
                 <pubDate>0{n} Dec 2026 08:00:00 +0000</pubDate>\
                 <itunes:duration>600</itunes:duration>\
                 <enclosure url=\"{base}/{n}.mp3\" length=\"41700\" type=\"audio/mpeg\"/></item>"
            )
        })
        .collect();
    format!(
        "<rss xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\"><channel>\
         <title>Salt &amp; Tide</title><itunes:author>Dara Finch</itunes:author>{image}{items}</channel></rss>"
    )
}

fn cover() -> Vec<u8> {
    let red = image::RgbImage::from_pixel(700, 700, image::Rgb([200, 30, 30]));
    let mut png = std::io::Cursor::new(Vec::new());
    red.write_to(&mut png, image::ImageOutputFormat::Png)
        .unwrap();
    png.into_inner()
}

/// Serves the feed and its episodes; episode 3 is missing.
fn serve(with_cover: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let rss = feed(&base, with_cover);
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
                "/cover.png" => ("200 OK", cover()),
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

/// The iTunesDB of an iPod just set up: an empty library, signed for `GUID`.
fn empty_itunesdb() -> Vec<u8> {
    let chunk = |tag: &[u8; 4], len: usize, kids: Vec<Chunk>| {
        let mut h = vec![0u8; len];
        h[..4].copy_from_slice(tag);
        h[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        Chunk::new(tag, h, kids, Vec::new())
    };
    let mut master = chunk(
        b"mhyp",
        0x6C,
        vec![build::string_mhod(build::TITLE, "iPod")],
    );
    master.header[0x14] = 1;
    let section = |kind: u32, list: Chunk| {
        let mut s = chunk(b"mhsd", 0x60, vec![list]);
        s.set_u32(12, kind);
        s
    };
    let lists = vec![
        section(4, chunk(b"mhla", 0x5C, Vec::new())),
        section(1, chunk(b"mhlt", 0x5C, Vec::new())),
        section(3, chunk(b"mhlp", 0x5C, vec![master.clone()])),
        section(2, chunk(b"mhlp", 0x5C, vec![master])),
    ];
    let mut root = chunk(b"mhbd", 0xF4, lists);
    root.set_u32(0x10, 0x75);
    hash58::sign(&root.to_bytes(), &hash58::parse_guid(GUID).unwrap()).unwrap()
}

struct Pretend {
    tmp: tempfile::TempDir,
    config: AppConfig,
    ipod: PathBuf,
    show: String,
}

impl Pretend {
    fn new(firmware: &str) -> Self {
        let reprise = firmware == "repriseos";
        let music = if firmware != "rockwheel" {
            "iPod_Control/Music"
        } else {
            "Music"
        };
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
            ipod.join(music),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        if firmware != "rockwheel" {
            fs::write(ipod.join("iPod_Control/iTunes/iTunesDB"), empty_itunesdb()).unwrap();
        }
        fs::write(library.join("Ann/Album/1.mp3"), mp3(50)).unwrap();

        let mut store = Store::load().unwrap();
        let (show, _) = store
            .follow(&format!("{}/rss", serve(reprise)), "x")
            .unwrap();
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
            allow_same_volume: true,
            internal_drive: ipod.join(music).to_string_lossy().into_owned(),
            internal_serial: "PRETEND".into(),
            dest: "internal".into(),
            device_kind: PlayerKind::Ipod,
            ipod_firmware: firmware.into(),
            ipod_guid: GUID.into(),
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
    if !alone("episodes_go_on_are_played_and_come_off") {
        return;
    }
    let mut p = Pretend::new("rockwheel");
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

/// What an iPod's iTunesDB says of its podcasts and songs.
#[derive(Debug, Default, PartialEq)]
struct Listed {
    songs: Vec<String>,
    /// Title, plays, place in ms, whether it has a picture.
    episodes: Vec<(String, u32, u32, bool)>,
    /// The Podcasts menu: headings, and the episodes below them.
    menu: Vec<String>,
}

fn text(c: &Chunk, kind: u32) -> String {
    let m = c.find(b"mhod").find(|m| m.get_u32(12) == kind).unwrap();
    let units: Vec<u16> = m.body[16..]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    String::from_utf16(&units).unwrap()
}

impl Pretend {
    fn db(&self) -> ITunesDb {
        let bytes = fs::read(self.ipod.join("iPod_Control/iTunes/iTunesDB")).unwrap();
        assert!(hash58::verify(&bytes, &hash58::parse_guid(GUID).unwrap()));
        ITunesDb::from_bytes(&bytes).unwrap()
    }

    fn listed(&self) -> Listed {
        let mut db = self.db();
        let mut out = Listed::default();
        let mut titles = std::collections::HashMap::new();
        let mut last = 0;
        for m in db.tracks() {
            let (id, title) = (m.get_u32(0x10), text(m, build::TITLE));
            assert!(id > last, "ids go up");
            last = id;
            assert!(self.ipod.join(build::location_of(m)).is_file(), "{title}");
            titles.insert(id, title.clone());
            if m.get_u32(0xD0) == 4 {
                assert_eq!(text(m, build::ALBUM), "Salt & Tide");
                assert_eq!(text(m, build::ARTIST), "Dara Finch");
                assert_eq!(m.header[0xA5..0xA8], [1, 1, 1]);
                let (plays, place) = (m.get_u32(0x50), m.get_u32(0x6C));
                assert_eq!(m.header[0xB2], if plays > 0 { 1 } else { 2 });
                out.episodes
                    .push((title, plays, place, m.get_u32(0x160) != 0));
            } else {
                assert_eq!(m.get_u32(0xD0), 1);
                out.songs.push(title);
            }
        }
        out.episodes.sort();
        for section in [2, 3] {
            let list = db.section_list(section).unwrap();
            let entries =
                |pl: &Chunk| -> Vec<u32> { pl.find(b"mhip").map(|c| c.get_u32(0x18)).collect() };
            assert_eq!(entries(&list.children[0]).len(), out.songs.len());
            let shows: Vec<&Chunk> = list.find(b"mhyp").filter(|p| p.header[0x2A] == 1).collect();
            assert!(shows.len() <= 1);
            out.menu.clear();
            let mut heading = 0;
            for c in shows.iter().flat_map(|p| p.find(b"mhip")) {
                if c.get_u32(0x10) == 0x100 {
                    assert_eq!(section, 3);
                    heading = c.get_u32(0x14);
                    out.menu.push(format!("[{}]", text(c, build::TITLE)));
                } else {
                    assert_eq!(c.get_u32(0x20), heading);
                    out.menu.push(titles[&c.get_u32(0x18)].clone());
                }
            }
        }
        out
    }

    /// The iPod's `Play Counts`: plays and place of tracks, by title.
    fn played(&self, what: &[(&str, u32, u32)]) {
        let db = self.db();
        let tracks = db.tracks();
        let mut out = vec![0u8; 96];
        out[..4].copy_from_slice(b"mhdp");
        for (at, v) in [(4, 96), (8, 28), (12, tracks.len() as u32)] {
            out[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        for m in tracks {
            let title = text(m, build::TITLE);
            let hit = what.iter().find(|w| w.0 == title);
            let (plays, place) = hit.map_or((0, 0), |w| (w.1, w.2));
            for v in [plays, 0, place, 0, 0, 0, 0] {
                out.extend(v.to_le_bytes());
            }
        }
        fs::write(self.ipod.join("iPod_Control/iTunes/Play Counts"), out).unwrap();
    }

    fn files(&self) -> usize {
        fs::read_dir(self.ipod.join("iPod_Control/Music"))
            .unwrap()
            .map(|d| d.unwrap().path())
            .filter(|d| d.is_dir())
            .map(|d| fs::read_dir(d).unwrap().count())
            .sum()
    }
}

#[test]
fn repriseos_lists_episodes_from_the_itunesdb() {
    if !alone("repriseos_lists_episodes_from_the_itunesdb") {
        return;
    }
    let mut p = Pretend::new("repriseos");
    assert_eq!(podcasts::unsupported(&p.config), "");
    let [one, two, four] = [1, 2, 4].map(|n| format!("Part {n}: who/what?"));
    let episode = |t: &str, plays, place| (t.to_string(), plays, place, true);
    let head = || "[Salt & Tide]".to_string();

    let log = p.sync();
    assert!(log.contains("2 episode(s) copied, 0 failed"), "{log}");
    let first = p.listed();
    // it has no title tag, so it goes by its file name on the iPod
    assert_eq!(first.songs.len(), 1, "{log}");
    let song = first.songs[0].clone();
    assert_eq!(first.episodes, [episode(&two, 0, 0), episode(&four, 0, 0)]);
    assert_eq!(first.menu, [head(), four.clone(), two.clone()]);
    assert_eq!(p.files(), 3);
    assert!(!p.ipod.join("Podcasts").exists());

    // nothing new: all stays, also when only the database is rebuilt
    let log = p.sync();
    assert!(!log.contains("+ podcast"), "{log}");
    assert_eq!(p.listed(), first);
    sync::rebuild_ipod_database(&p.config, &mut |_, _, _| {});
    assert_eq!(p.listed(), first);

    // one left part way: its place is kept on the iPod and here
    p.played(&[(&four, 0, 61_000), (&song, 2, 0)]);
    podcasts::read_player(&p.config);
    let known = |p: &Pretend, id: &str| {
        let all = Catalog::open(None).unwrap().podcast_episodes(&p.show);
        all.into_iter().find(|e| e.id == id).unwrap()
    };
    assert_eq!(known(&p, "g4").position_ms, 61_000);
    p.sync();
    let now = p.listed();
    assert_eq!(
        now.episodes,
        [episode(&two, 0, 0), episode(&four, 0, 61_000)]
    );
    assert!(!p.ipod.join("iPod_Control/iTunes/Play Counts").exists());

    // one finished: it goes, the next comes, and the other keeps its place
    p.played(&[(&two, 1, 0), (&four, 0, 61_000)]);
    let log = p.sync();
    assert!(
        log.contains("- podcast: Part 2: who/what? (played)"),
        "{log}"
    );
    assert!(known(&p, "g2").played && !known(&p, "g4").played);
    let now = p.listed();
    assert_eq!(now.songs, first.songs);
    assert_eq!(
        now.episodes,
        [episode(&one, 0, 0), episode(&four, 0, 61_000)]
    );
    assert_eq!(now.menu, [head(), four.clone(), one.clone()]);
    assert_eq!(p.files(), 3);

    // a song's plays are still the song's
    let db = p.db();
    let song = db.tracks().into_iter().find(|m| m.get_u32(0xD0) == 1);
    assert_eq!(song.unwrap().get_u32(0x50), 2);

    // a file that went missing is copied again, not marked played
    let gone = db
        .tracks()
        .into_iter()
        .find(|m| text(m, build::TITLE) == one)
        .map(build::location_of)
        .unwrap();
    fs::remove_file(p.ipod.join(gone)).unwrap();
    let log = p.sync();
    assert!(log.contains("+ podcast: Part 1"), "{log}");
    assert_eq!(p.listed(), now);

    // off: every episode goes, and the menu with them
    p.rule().off = true;
    p.sync();
    let end = p.listed();
    assert_eq!((end.songs.len(), end.episodes.len()), (1, 0));
    assert!(end.menu.is_empty());
    assert_eq!(p.files(), 1);
}

#[test]
fn an_ipod_whose_itunesdb_cannot_be_written_gets_no_files() {
    if !alone("an_ipod_whose_itunesdb_cannot_be_written_gets_no_files") {
        return;
    }
    let p = Pretend::new("repriseos");
    let db = p.ipod.join("iPod_Control/iTunes/iTunesDB");
    let mut other = fs::read(&db).unwrap();
    other[0x58] ^= 1; // signed for another iPod
    fs::write(&db, &other).unwrap();
    let report = sync::build_scan_report(&p.config, ScanOpts::BEFORE_SYNC, &mut |_, _, _| {});
    let run = |dry| sync::sync_library(&p.config, &report, dry, &mut |_, _, _| {});
    let preview = run(true).logs.join("\n");
    assert!(preview.contains("A sync would stop here"), "{preview}");
    let done = run(false);
    let log = done.logs.join("\n");
    assert!(log.contains("not signed for GUID"), "{log}");
    assert!(log.contains("Nothing was changed."), "{log}");
    assert_eq!((done.copied, done.failed), (0, 1));
    assert_eq!(p.files(), 0);
    assert_eq!(fs::read(&db).unwrap(), other);
}

/// An iPod's playlists in one section: names, and the titles they hold.
fn playlists_of(p: &Pretend, section: u32) -> Vec<(String, Vec<String>)> {
    let bytes = fs::read(p.ipod.join("iPod_Control/iTunes/iTunesDB")).unwrap();
    let mut db = ITunesDb::from_bytes(&bytes).unwrap();
    let titles: std::collections::HashMap<u32, String> = db
        .tracks()
        .iter()
        .map(|m| (m.get_u32(0x10), text(m, build::TITLE)))
        .collect();
    let list = db.section_list(section).unwrap();
    list.find(b"mhyp")
        .map(|pl| {
            let items = pl.find(b"mhip").filter(|c| c.get_u32(0x10) == 0);
            let items = items.map(|c| titles[&c.get_u32(0x18)].clone());
            (text(pl, build::TITLE), items.collect())
        })
        .collect()
}

#[test]
fn early_ipods_list_episodes_by_show() {
    if !alone("early_ipods_list_episodes_by_show") {
        return;
    }
    let mut p = Pretend::new("stock");
    // a newer iPod with Apple's software gets none
    assert!(podcasts::unsupported(&p.config).contains("Not copied yet"));
    let device = p.ipod.join("iPod_Control/Device");
    fs::create_dir_all(&device).unwrap();
    fs::write(device.join("SysInfo"), "ModelNumStr: M9460\n").unwrap();
    assert_eq!(podcasts::unsupported(&p.config), "");
    // the library has a playlist named like the show's
    let lists = p.tmp.path().join("playlists");
    let name = "Podcast: Salt & Tide";
    if cfg!(not(windows)) {
        fs::write(
            lists.join(format!("{name}.m3u8")),
            "../library/Ann/Album/1.mp3\n",
        )
        .unwrap();
    }

    let [two, four] = [2, 4].map(|n| format!("Part {n}: who/what?"));
    for round in 0..2 {
        let log = p.sync();
        assert_eq!(log.contains("2 episode(s) copied"), round == 0, "{log}");
        assert_eq!(p.files(), 3, "{log}");
        for section in [2, 3] {
            let all = playlists_of(&p, section);
            assert_eq!(all[0].1.len(), 3, "the song and both episodes: {all:?}");
            let mine: Vec<_> = all.iter().filter(|l| l.0 == name).collect();
            let episodes = vec![four.clone(), two.clone()];
            assert_eq!(
                mine.iter().filter(|l| l.1 == episodes).count(),
                1,
                "round {round}, {all:?}\n{log}"
            );
            let menu = all.iter().filter(|l| l.0 == "Podcasts").count();
            assert_eq!(menu, if section == 3 { 1 } else { 0 });
        }
    }
    let bytes = fs::read(p.ipod.join("iPod_Control/iTunes/iTunesDB")).unwrap();
    let db = ITunesDb::from_bytes(&bytes).unwrap();
    for m in db.tracks() {
        let composer = m
            .find(b"mhod")
            .find(|c| c.get_u32(12) == build::COMPOSER)
            .map(|_| text(m, build::COMPOSER));
        let episode = m.get_u32(0xD0) == 4;
        assert_eq!(composer.as_deref(), episode.then_some("Salt & Tide"));
    }

    // the last episode takes its playlist with it, and the song stays
    p.rule().off = true;
    p.sync();
    assert_eq!(p.files(), 1);
    for section in [2, 3] {
        let all = playlists_of(&p, section);
        assert_eq!(all[0].1.len(), 1);
        assert!(all.iter().all(|l| !l.1.contains(&four)), "{all:?}");
    }
}

/// Each firmware keeps episodes elsewhere: a change moves them, leaving none.
#[test]
fn a_change_of_firmware_leaves_no_episodes_behind() {
    if !alone("a_change_of_firmware_leaves_no_episodes_behind") {
        return;
    }
    let mut p = Pretend::new("rockwheel");
    p.sync();
    assert_eq!(p.on_ipod(), [TWO, FOUR]);
    let own = p.ipod.join("Podcasts/Mine/talk.mp3");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, mp3(5)).unwrap();
    let recorded = |p: &Pretend, below: &str| {
        let on = Catalog::open(None).unwrap().podcast_on_player("PRETEND");
        assert!(on.iter().all(|o| p.ipod.join(&o.object).is_file()));
        on.iter().filter(|o| o.object.starts_with(below)).count()
    };

    let music = p.ipod.join("iPod_Control/Music");
    fs::create_dir_all(&music).unwrap();
    fs::write(
        p.ipod.join("iPod_Control/iTunes/iTunesDB"),
        empty_itunesdb(),
    )
    .unwrap();
    let profile = p.config.settings.active_profile_mut();
    profile.ipod_firmware = "repriseos".into();
    profile.internal_drive = music.to_string_lossy().into_owned();
    // the preview says so, and forgets and removes nothing
    let text = p.preview();
    assert!(text.contains("2 episodes from this iPod's other"), "{text}");
    assert_eq!(p.on_ipod(), [TWO, FOUR]);
    assert_eq!(recorded(&p, "Podcasts/"), 2);
    let text = p.sync();
    assert!(!p.ipod.join("Podcasts/Salt & Tide").exists(), "{text}");
    assert!(own.is_file());
    assert_eq!(recorded(&p, "iPod_Control/Music/"), 2, "{text}");

    // and back, with the podcast off: they go, and none is copied
    let profile = p.config.settings.active_profile_mut();
    profile.ipod_firmware = "rockwheel".into();
    profile.internal_drive = p.ipod.join("Music").to_string_lossy().into_owned();
    p.rule().off = true;
    let old: Vec<PathBuf> = Catalog::open(None)
        .unwrap()
        .podcast_on_player("PRETEND")
        .iter()
        .map(|o| p.ipod.join(&o.object))
        .collect();
    let text = p.sync();
    assert!(old.iter().all(|f| !f.exists()), "{text}");
    assert_eq!(recorded(&p, ""), 0);
    assert!(own.is_file());
}
