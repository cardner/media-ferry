//! A check that pictures and `.nfo` files get to the SD card of a real Walkman,
//! over Wi-Fi and then by cable. The card has the user's own music on it.
//! Ignored by default. Settings come from `SONY_SYNC_ROOT`; they must keep what
//! is on the card (`keep_existing`).
//!
//! `PICTURES_WRITE` says what to do, and without it nothing is written:
//!
//! - `add`: syncs the few files of the test library;
//! - `remove` (by cable): takes all of them off again, with their folders.
//!
//! With `PICTURES_DURING_SCAN`, `add` over Wi-Fi has the Walkman scan just before
//! the first file is copied, and copies once that scan has made its list of
//! songs. It misses the new one then, as the scan does that runs just after the
//! Walkman was unplugged, so the app has to ask for another.
//!
//! Each step stops when anything else would change, playlists included, and
//! compares all other files before and after.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use media_ferry::manifest::Manifest;
use media_ferry::musicos::change::Look;
use media_ferry::musicos::player;
use media_ferry::playlists;
use media_ferry::storage;
use media_ferry::sync::{build_copy_jobs, confirmed, AppConfig};

const OURS: &str = "Media Ferry Test";
const OVER_WIFI: [&str; 5] = [
    "+ Media Ferry Test/Pictures Wi-Fi/01 First.flac",
    "+ Media Ferry Test/Pictures Wi-Fi/album.nfo",
    "+ Media Ferry Test/Pictures Wi-Fi/cover.jpg",
    "+ Media Ferry Test/artist.jpg",
    "+ Media Ferry Test/artist.nfo",
];
/// After those: a second album, and another picture of the artist.
const BY_CABLE: [&str; 4] = [
    "+ Media Ferry Test/Pictures Cable/01 Second.flac",
    "+ Media Ferry Test/Pictures Cable/album.nfo",
    "+ Media Ferry Test/Pictures Cable/cover.png",
    "~ Media Ferry Test/artist.jpg",
];
/// In the test's folder; the last is left from an earlier test.
const FOLDERS: [&str; 3] = ["Pictures Wi-Fi", "Pictures Cable", "Card"];
/// What the app itself keeps on a card, and may write by cable.
const STATE: &str = ".walkman-sync/playlists.json";
const SERIAL: &str = ".sony-sync-serial";
const OF_MACOS: [&str; 6] = [
    "._MUSIC",
    "._.walkman-sync",
    "._.sony-sync-serial",
    ".walkman-sync/._playlists.json",
    "MUSIC/._.sony-sync-manifest.tsv",
    "MUSIC/._Media Ferry Test",
];
/// What macOS keeps on a drive.
const SYSTEM: [&str; 5] = [
    ".Spotlight-V100",
    ".fseventsd",
    ".Trashes",
    ".TemporaryItems",
    ".DS_Store",
];

type Files = BTreeMap<String, (u64, u64)>;

struct Trial {
    config: AppConfig,
    root: PathBuf,
    card: String,
}

#[test]
#[ignore = "writes to the SD card of a real Walkman"]
fn pictures_on_a_real_walkman() {
    let mut trial = Trial::begin();
    match &*std::env::var("PICTURES_WRITE").unwrap_or_default() {
        "" => trial.look(),
        "add" => trial.add(),
        "remove" => trial.remove(),
        other => panic!("PICTURES_WRITE={other}?"),
    }
}

impl Trial {
    fn begin() -> Self {
        let root = std::env::var("SONY_SYNC_ROOT").expect("SONY_SYNC_ROOT has the settings");
        let mut config = AppConfig::load_without_detect();
        let _ = config.refresh_active();
        let card = config.dest_drive();
        let expected = std::env::var("PICTURES_CARD").expect("PICTURES_CARD is its folder");
        assert_eq!(card, expected, "{:?}", config.target_refusal());
        assert!(!config.dest_is_internal());
        assert!(config.keep_existing(), "it could remove the user's music");
        assert!(!config.settings.sync_steps.likes);
        Self {
            config,
            root: root.into(),
            card,
        }
    }

    fn over_wifi(&self) -> bool {
        self.card.starts_with("musicos://")
    }

    /// Of the test: in its folder on the card.
    fn is_ours(&self, path: &str) -> bool {
        path.starts_with(&format!("{}/{OURS}/", self.card))
    }

    /// All files on both storages, listed anew. By cable that is everything on
    /// the drives, but for what macOS and the app keep there.
    fn files(&self) -> Files {
        let started = Instant::now();
        let mut files = Files::new();
        if self.over_wifi() {
            for folder in [self.card.clone(), self.card.replace("/sd", "/internal")] {
                for file in player::walk(&folder).unwrap().iter() {
                    let path = format!("{folder}/{}", file.rel);
                    files.insert(path, (file.size, file.mtime));
                }
            }
        } else {
            for music in [self.card.clone(), self.config.internal_drive()] {
                walk(Path::new(&music).parent().unwrap(), &mut files);
            }
            let root = Path::new(&self.card).parent().unwrap();
            for own in [STATE, SERIAL] {
                files.remove(&*root.join(own).to_string_lossy());
            }
            files.remove(&Manifest::path_for(&self.card));
            // macOS puts one of its own beside what it writes to such a drive
            for own in OF_MACOS {
                files.remove(&*root.join(own).to_string_lossy());
            }
        }
        println!(
            "listed   {} files in {:.1?}",
            files.len(),
            started.elapsed()
        );
        files
    }

    fn unchanged(&self, before: &Files, now: &Files) {
        let others = |files: &Files| -> Files {
            let files = files.iter().filter(|(path, _)| !self.is_ours(path));
            files.map(|(path, is)| (path.clone(), *is)).collect()
        };
        let (was, is) = (others(before), others(now));
        let changed: Vec<_> = (was.iter())
            .filter(|(path, was)| is.get(*path) != Some(was))
            .chain(is.iter().filter(|(path, _)| !was.contains_key(*path)))
            .collect();
        assert!(changed.is_empty(), "OTHER FILES CHANGED: {changed:#?}");
        println!("compared {} other files: none changed", is.len());
    }

    fn ours(&self, files: &Files) -> BTreeSet<String> {
        let ours = files.keys().filter(|path| self.is_ours(path));
        ours.map(|path| path[self.card.len() + 1..].to_string())
            .collect()
    }

    fn record(&self) -> BTreeSet<String> {
        let text = storage::read_text(&Manifest::path_for(&self.card)).expect("the record");
        text.lines().map(String::from).collect()
    }

    fn scan(&self) -> Look {
        let look = player::look(&self.config.checked_target().unwrap()).unwrap();
        println!("scan     {look:?}");
        look
    }

    /// What the app itself keeps above the music folder. Out of reach by Wi-Fi.
    fn own(&self) -> [Option<String>; 2] {
        let root = match self.over_wifi() {
            true => return [None, None],
            false => Path::new(&self.card).parent().unwrap(),
        };
        [STATE, SERIAL].map(|own| std::fs::read_to_string(root.join(own)).ok())
    }

    /// What a sync would do now. Stops when it is not in the test's folder, or
    /// has to do with playlists.
    fn changes(&mut self) -> Vec<String> {
        let preview = confirmed::preview(&mut self.config, 0, &mut |_, _, _| {});
        assert_eq!(self.config.dest_drive(), self.card);
        let report = preview.report;
        let plan = report.plan.as_ref().expect(&report.blocked);
        assert!(report.stale_files.is_empty(), "it would remove files");
        assert!(plan.playlist.is_empty(), "it would write playlists");
        assert!(plan.remote_playlists.iter().flatten().next().is_none());
        if let Some(device) = playlists::stock_device(&self.config) {
            // as the sync does it, by cable
            let sources = playlists::synced_library_source(plan).into_iter().collect();
            let lists = playlists::plan_device(&device, sources);
            assert!(lists.remove.is_empty(), "PLAYLISTS GO: {:?}", lists.remove);
            assert!(lists.write.is_empty(), "it would write playlists");
        }
        let jobs = build_copy_jobs(&self.config, plan, &report.device_scans);
        for job in &jobs {
            assert!(self.is_ours(&job.dst), "{}", job.dst);
            assert_eq!(job.dst, format!("{}/{}", self.card, job.rel_path));
            assert!(
                job.adopt_from.is_empty(),
                "it would move {}",
                job.adopt_from
            );
        }
        let mut lines: Vec<String> = jobs.iter().map(|j| j.progress_label()).collect();
        lines.sort();
        lines
    }

    fn expected(&self) -> Vec<&'static str> {
        match self.over_wifi() {
            true => OVER_WIFI.to_vec(),
            false => BY_CABLE.to_vec(),
        }
    }

    /// With the usual settings, which take off what is left over, the test's
    /// files would stay. Only looks.
    fn are_no_leftovers(&mut self) {
        let keep = |config: &mut AppConfig, keep: bool| {
            config.settings.active_profile_mut().keep_existing = keep;
        };
        keep(&mut self.config, false);
        let preview = confirmed::preview(&mut self.config, 0, &mut |_, _, _| {});
        keep(&mut self.config, true);
        let stale = preview.report.stale_files;
        let ours = |rel: &&String| rel.starts_with(&format!("{OURS}/")) && !rel.contains("/._");
        let ours: Vec<_> = stale.iter().filter(ours).collect();
        assert!(ours.is_empty(), "the next sync would remove {ours:?}");
        println!("kept     the usual settings would leave the test's files there");
    }

    fn look(&mut self) {
        let lines = self.changes();
        println!("a sync would change:\n{}", lines.join("\n"));
        println!(
            "space    {:?} (total, free)",
            storage::disk_usage(&self.card)
        );
        let files = self.files();
        println!("there    of the test: {:?}", self.ours(&files));
        println!("record   {} lines", self.record().len());
        if !self.over_wifi() {
            println!("own      {:?}", self.own().map(|o| o.map(|t| t.len())));
        }
        assert_eq!(lines, self.expected());
        println!("nothing was written");
    }

    fn add(&mut self) {
        assert_eq!(self.changes(), self.expected(), "not as approved");
        let (before, record, own) = (self.files(), self.record(), self.own());
        let way = if self.over_wifi() { "wifi" } else { "cable" };
        let saved = self.root.join(format!("record-before-{way}.txt"));
        assert!(!saved.exists(), "{} is there already", saved.display());
        let text = storage::read_text(&Manifest::path_for(&self.card)).unwrap();
        std::fs::write(saved, text).unwrap();
        // by cable: what of the app's own was there, for `remove`
        let there: Vec<_> = own.iter().map(|o| o.is_some().to_string()).collect();
        std::fs::write(self.root.join(format!("own-{way}.txt")), there.join("\n")).unwrap();

        let on = self.config.checked_target().unwrap();
        let during = std::env::var("PICTURES_DURING_SCAN").is_ok();
        assert!(!during || !self.scan().running, "it scans already");
        let mut old = None;
        let mut scan_first = |_: &[_]| {
            if !during || old.is_some() {
                return;
            }
            println!("asked    for a scan: {:?}", player::ask_to_look(&on));
            for _ in 0..90 {
                std::thread::sleep(Duration::from_secs(1));
                match player::look(&on) {
                    Ok(look) if look.running && look.total > 0 => {
                        println!("copies   during {look:?}");
                        old = Some(look);
                        return;
                    }
                    _ => {}
                }
            }
            // no session is open yet
            panic!("NO SCAN: nothing written");
        };

        let started = Instant::now();
        let mut shown = String::new();
        let done = confirmed::sync(
            &mut self.config,
            &HashSet::new(),
            None,
            0,
            &mut scan_first,
            &mut |label, _, _| {
                if label != shown {
                    println!("{:>6.1?}  {label}", started.elapsed());
                    shown = label.to_string();
                }
            },
        );
        println!("synced   in {:.1?}", started.elapsed());
        match done {
            confirmed::Outcome::Done(logs) => println!("{}", logs.join("\n")),
            confirmed::Outcome::CutOff(logs) => panic!("cut off: {logs:#?}"),
            confirmed::Outcome::Stopped(why) => panic!("{why}"),
            confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
        }
        if during {
            let old = old.unwrap();
            let new = self.scan();
            assert!(!new.running, "it still looks for songs");
            assert_eq!(new.total, old.total + 1, "NOT FOUND by the scan");
            println!("found    the new song, by the scan the app asked for");
        }
        let now = self.files();
        self.unchanged(&before, &now);
        // each is as in the library
        for line in self.expected() {
            let rel = &line[2..];
            let library = self.config.source_dir();
            let source = std::fs::metadata(Path::new(&library).join(rel)).unwrap();
            let there = now.get(&format!("{}/{rel}", self.card));
            assert_eq!(there.map(|f| f.0), Some(source.len()), "{rel}");
        }
        println!("there    of the test: {:?}", self.ours(&now));
        let after = self.record();
        let (new, gone) = (after.difference(&record), record.difference(&after));
        let mine = |line: &&String| line.starts_with(&format!("{OURS}/"));
        assert!(new.chain(gone).all(|line| mine(&line)), "the record");
        println!("record   {} lines, before {}", after.len(), record.len());
        if let ([Some(was), _], [is, _]) = (&own, &self.own()) {
            assert_eq!(Some(was), is.as_ref(), "the record of the playlists");
        }
        assert!(self.changes().is_empty(), "the next Preview has more to do");
        println!("the next Preview has nothing to do");
        self.are_no_leftovers();
    }

    fn remove(&mut self) {
        assert!(!self.over_wifi(), "by cable");
        let before = self.files();
        let ours = self.ours(&before);
        let wanted: BTreeSet<&str> = OVER_WIFI.iter().chain(&BY_CABLE).map(|l| &l[2..]).collect();
        let folders = FOLDERS.map(|name| format!("{OURS}/{name}"));
        for rel in &ours {
            // macOS puts one beside a file on such a drive
            let plain = rel.replace("/._", "/");
            let known = wanted.contains(&*plain) || (*rel != plain && folders.contains(&plain));
            assert!(known, "NOT OF THE TEST: {rel}");
        }
        let on = self.config.checked_target().unwrap();
        let mut manifest = Manifest::load(&self.card);
        for rel in &ours {
            match on.remove(&storage::join(&self.card, &[rel])) {
                // it went with its file
                Err(e) if e.kind() == ErrorKind::NotFound && rel.contains("/._") => {}
                done => done.unwrap(),
            }
        }
        for rel in &wanted {
            manifest.forget(rel);
        }
        manifest.save(&on, &self.card).unwrap();
        // each only when it is empty
        let folder = Path::new(&self.card).join(OURS);
        for name in FOLDERS.into_iter().chain([""]) {
            println!(
                "folder   {name:?}: {:?}",
                std::fs::remove_dir(folder.join(name))
            );
        }
        let root = Path::new(&self.card).parent().unwrap();
        let there = std::fs::read_to_string(self.root.join("own-cable.txt")).unwrap();
        for (own, was) in [STATE, SERIAL].iter().zip(there.lines()) {
            if was == "false" && root.join(own).exists() {
                println!("own      {own}: {:?}", std::fs::remove_file(root.join(own)));
            }
        }
        if !folder.exists() {
            let _ = std::fs::remove_file(Path::new(&self.card).join(format!("._{OURS}")));
        }
        // the folder of the first, when that was new
        let _ = std::fs::remove_dir(root.join(".walkman-sync"));
        let now = self.files();
        self.unchanged(&before, &now);
        assert!(self.ours(&now).is_empty());
        let wifi = self.root.parent().unwrap().join("wifi");
        let saved = std::fs::read_to_string(wifi.join("record-before-wifi.txt")).unwrap();
        let saved: BTreeSet<String> = saved.lines().map(String::from).collect();
        assert_eq!(self.record(), saved, "the record is not as before the test");
        println!("record   as before the test, {} lines", saved.len());
    }
}

fn walk(folder: &Path, files: &mut Files) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let (name, path) = (entry.file_name(), entry.path());
        if SYSTEM.contains(&&*name.to_string_lossy()) {
            continue;
        }
        let is = entry.metadata().unwrap();
        if is.is_dir() {
            walk(&path, files);
        } else {
            let time = is.modified().unwrap();
            let time = time.duration_since(SystemTime::UNIX_EPOCH);
            let time = time.map_or(0, |t| t.as_secs());
            files.insert(path.to_string_lossy().into_owned(), (is.len(), time));
        }
    }
}
