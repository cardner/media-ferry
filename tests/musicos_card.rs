//! A check of the SD card of a real Walkman running musicOS, which has the
//! user's own music on it. Ignored by default. Settings come from
//! `SONY_SYNC_ROOT`; they must keep what is on the card (`keep_existing`).
//!
//! `MUSICOS_WRITE` says what to do, and without it nothing is written:
//!
//! - `add`: copies two test songs to the card;
//! - `likes`: times how long the likes take to read, writes `Liked Songs.m3u`
//!   with both songs, changes it as somebody else would, and removes it;
//! - `remove`: moves both songs to the trash, and takes them off the record.
//!
//! Each step stops when anything but these files would change, and compares all
//! other files on both storages before and after.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use media_ferry::likes::{self, LibraryIndex};
use media_ferry::manifest::Manifest;
use media_ferry::musicos::player;
use media_ferry::song_key::{track_key, TrackMeta};
use media_ferry::storage;
use media_ferry::sync::{apply_likes, build_copy_jobs, confirmed, AppConfig};

const SMALL: &str = "Media Ferry Test/Card/01 Small.flac";
const LARGE: &str = "Media Ferry Test/Card/02 Large.flac";
const LIST: &str = "Liked Songs.m3u";

type Files = Vec<(String, u64, u64)>;

struct Trial {
    config: AppConfig,
    root: PathBuf,
    card: String,
}

#[test]
#[ignore = "writes to the SD card of a paired Walkman running musicOS on Wi-Fi"]
fn the_card_of_a_real_walkman() {
    let mut trial = Trial::begin();
    match &*std::env::var("MUSICOS_WRITE").unwrap_or_default() {
        "" => trial.look(),
        "add" => trial.add(),
        "likes" => trial.likes(),
        "remove" => trial.remove(),
        other => panic!("MUSICOS_WRITE={other}?"),
    }
}

impl Trial {
    fn begin() -> Self {
        let root = std::env::var("SONY_SYNC_ROOT").expect("SONY_SYNC_ROOT has the settings");
        let mut config = AppConfig::load_without_detect();
        let _ = config.refresh_active();
        let card = config.dest_drive();
        assert!(
            card.starts_with("musicos://") && card.ends_with("/sd"),
            "{card:?}: {:?}",
            config.target_refusal()
        );
        assert!(config.keep_existing(), "it could remove the user's music");
        assert!(!config.settings.sync_steps.likes);
        Self {
            config,
            root: root.into(),
            card,
        }
    }

    /// All files but the test's own, on both storages, listed anew; and those of
    /// the test on the card.
    fn files(&self) -> (Files, BTreeSet<String>) {
        let internal = self.card.replace("/sd", "/internal");
        let (mut others, mut ours) = (Vec::new(), BTreeSet::new());
        for folder in [&self.card, &internal] {
            let started = Instant::now();
            let files = player::walk(folder).unwrap();
            println!(
                "listed   {folder}: {}, in {:.1?}",
                files.len(),
                started.elapsed()
            );
            for file in files.iter() {
                let list = file.rel.eq_ignore_ascii_case(LIST);
                assert!(
                    !list || *folder == self.card,
                    "internal has a list of likes"
                );
                if *folder == self.card && (list || [SMALL, LARGE].contains(&&*file.rel)) {
                    ours.insert(file.rel.clone());
                } else {
                    others.push((format!("{folder}/{}", file.rel), file.size, file.mtime));
                }
            }
        }
        others.sort();
        (others, ours)
    }

    /// The record of the copies as it was read by the last listing.
    fn record(&self) -> BTreeSet<String> {
        let text = storage::read_text(&Manifest::path_for(&self.card)).expect("the record");
        text.lines().map(String::from).collect()
    }

    fn unchanged(&self, before: &Files, ours: &[&str]) {
        let (now, there) = self.files();
        let (was, is): (HashSet<_>, HashSet<_>) = (before.iter().collect(), now.iter().collect());
        let changed: Vec<_> = was.symmetric_difference(&is).collect();
        assert!(changed.is_empty(), "OTHER FILES CHANGED: {changed:#?}");
        let ours: BTreeSet<String> = ours.iter().map(|s| s.to_string()).collect();
        assert_eq!(there, ours, "the test's own files");
        println!("compared {} other files: none changed", now.len());
    }

    /// What a sync would do now. Stops when that is more than the two songs.
    fn changes(&mut self) -> Vec<String> {
        let preview = confirmed::preview(&mut self.config, 0, &mut |_, _, _| {});
        assert_eq!(self.config.dest_drive(), self.card);
        let report = preview.report;
        let plan = report.plan.as_ref().expect(&report.blocked);
        assert!(report.stale_files.is_empty(), "it would remove files");
        assert!(plan.playlist.is_empty(), "it would write playlists");
        let jobs = build_copy_jobs(&self.config, plan, &report.device_scans);
        for job in &jobs {
            assert!([SMALL, LARGE].contains(&&*job.rel_path), "{}", job.rel_path);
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

    fn look(&mut self) {
        let lines = self.changes();
        println!("a sync would change:\n{}", lines.join("\n"));
        println!(
            "space    {:?} (total, free)",
            storage::disk_usage(&self.card)
        );
        println!("trash    {:?} bytes", player::in_trash(&self.card));
        let (others, ours) = self.files();
        println!(
            "there    {} other files, of the test: {ours:?}",
            others.len()
        );
        println!("record   {} lines", self.record().len());
        assert_eq!(lines, [format!("+ {SMALL}"), format!("+ {LARGE}")]);
        assert!(ours.is_empty());
        println!("nothing was written");
    }

    fn add(&mut self) {
        assert_eq!(self.changes().len(), 2, "not as approved");
        let (before, ours) = self.files();
        assert!(ours.is_empty(), "{ours:?}");
        let record = self.record();
        // to put it back by hand, should it ever be needed
        let saved = self.root.join("record-before.txt");
        assert!(!saved.exists(), "{} is there already", saved.display());
        let text = storage::read_text(&Manifest::path_for(&self.card)).unwrap();
        std::fs::write(saved, text).unwrap();

        let started = Instant::now();
        let done = confirmed::sync(
            &mut self.config,
            &HashSet::new(),
            None,
            0,
            &mut |_| {},
            &mut |_, _, _| {},
        );
        println!("synced   in {:.1?}", started.elapsed());
        match done {
            confirmed::Outcome::Done(logs) => println!("{}", logs.join("\n")),
            confirmed::Outcome::CutOff(logs) => panic!("cut off: {logs:#?}"),
            confirmed::Outcome::Stopped(why) => panic!("{why}"),
            confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
        }
        self.unchanged(&before, &[SMALL, LARGE]);
        let now = self.record();
        assert!(record.is_subset(&now), "the record lost lines");
        assert_eq!(now.len(), record.len() + 2, "lines in the record");
        println!("record   {} lines, 2 of them new", now.len());
        assert!(self.changes().is_empty(), "the next Preview has more to do");
        println!("the next Preview has nothing to do");
    }

    fn session(&self) -> likes::Session {
        let session = likes::Session::with_loves(&self.config, None);
        assert!(session.listenbrainz.is_none() && !session.config.listenbrainz_enabled);
        assert!(!session.config.musicbee_export_playlist);
        session
    }

    fn read(&self, what: &str) -> likes::Session {
        let started = Instant::now();
        let mut session = self.session();
        let plan = session.refresh(&mut |_| {});
        let view = &plan.views["device"];
        assert!(!view.unread, "{}", view.note);
        println!("TIME     {what}: {:.1?} ({})", started.elapsed(), view.note);
        session
    }

    fn apply(&self, session: &mut likes::Session) -> String {
        let (applied, more) = apply_likes(&self.config, session, &mut |_, _, _| {});
        [applied.logs, more].concat().join("\n")
    }

    /// The list, and the likes the app knows, are these songs.
    fn are(&self, songs: &[&str]) {
        let path = storage::join(&self.card, &[LIST]);
        let text = storage::read_text(&path).unwrap();
        assert_eq!(text, body(songs));
        assert_eq!(self.session().state.liked.len(), songs.len());
    }

    /// Changes the list as somebody else would.
    fn edit(&self, songs: &[&str]) {
        let on = self.config.checked_target().unwrap();
        player::begin(&on, None).unwrap();
        let written = on.write_text(&storage::join(&self.card, &[LIST]), &body(songs));
        player::finish(&on);
        written.unwrap();
        println!("edit     the list has {songs:?} now");
    }

    fn likes(&mut self) {
        let index = LibraryIndex::from_catalog(&self.config.library());
        // before anything else has listed the files
        self.read("first reading");
        self.read("second reading");
        let (before, ours) = self.files();
        let songs = BTreeSet::from([SMALL.to_string(), LARGE.to_string()]);
        assert_eq!(ours, songs, "the songs, and no list of likes");

        let mut state = self.session().state;
        assert!(state.liked.is_empty(), "{:?}", state.liked);
        let liked = [SMALL, LARGE].map(|rel| {
            let entry = index.by_rel_path(rel).expect("in the test library");
            let meta = TrackMeta {
                artist: entry.artist.clone(),
                title: entry.title.clone(),
                when: 0,
            };
            (track_key(&meta.artist, &meta.title), meta)
        });
        state.liked = liked.into();
        state.save().unwrap();
        let mut session = self.read("with two likes to write");
        println!("{}", self.apply(&mut session));
        self.are(&[SMALL, LARGE]);
        self.read("right after writing");
        std::thread::sleep(Duration::from_secs(45));
        self.read("45 seconds later");

        // off the list, Likes is opened, and on it again
        self.edit(&[SMALL]);
        let mut session = self.read("with one off the list");
        self.edit(&[SMALL, LARGE]);
        let logs = self.apply(&mut session);
        println!("{logs}");
        assert!(logs.contains("was changed on the Walkman"));
        let mut session = self.read("with it on the list again");
        println!("{}", self.apply(&mut session));
        self.are(&[SMALL, LARGE]);
        println!("likes    the song that was put back is liked");

        self.edit(&[]);
        let mut session = self.read("with all off");
        println!("{}", self.apply(&mut session));
        assert!(self.session().state.liked.is_empty());
        self.unchanged(&before, &[SMALL, LARGE]);
    }

    fn remove(&mut self) {
        let (before, ours) = self.files();
        let songs = BTreeSet::from([SMALL.to_string(), LARGE.to_string()]);
        assert_eq!(ours, songs, "not as approved");
        let record = self.record();
        let on = self.config.checked_target().unwrap();
        player::begin(&on, None).unwrap();
        let mut manifest = Manifest::load(&self.card);
        let mut done = Ok(());
        for rel in [SMALL, LARGE] {
            done = done.and_then(|()| on.remove(&storage::join(&self.card, &[rel])));
            manifest.forget(rel);
        }
        let done = done.and_then(|()| manifest.save(&on, &self.card));
        println!("ended    {:?}", player::finish(&on));
        done.unwrap();
        self.unchanged(&before, &[]);
        let now = self.record();
        assert!(now.is_subset(&record) && now.len() + 2 == record.len());
        let saved = std::fs::read_to_string(self.root.join("record-before.txt")).unwrap();
        let saved: BTreeSet<String> = saved.lines().map(String::from).collect();
        assert_eq!(now, saved, "the record is not as before the test");
        println!("record   as before the test, {} lines", now.len());
        println!("trash    {:?} bytes", player::in_trash(&self.card));
    }
}

fn body(songs: &[&str]) -> String {
    let lines: String = songs.iter().map(|s| format!("{s}\n")).collect();
    format!("#EXTM3U\n{lines}")
}
