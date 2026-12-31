//! A check against a real Walkman running musicOS. Ignored by default; run with
//! the Walkman on Wi-Fi and Settings > Web & Sync Service set to LAN:
//!
//! ```text
//! MUSICOS_WALKMAN=walkman-ab12cd.local \
//!     cargo test --test musicos_hardware -- --ignored --nocapture
//! ```
//!
//! They ask only to read, and write nothing to the Walkman, but for
//! [`a_real_walkman_is_synced`] and [`a_real_walkman_gets_likes`] when they are
//! told to.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use media_ferry::likes::{self, LibraryIndex};
use media_ferry::manifest::Manifest;
use media_ferry::musicos::client::Client;
use media_ferry::musicos::{find, listing, pair, player, Found};
use media_ferry::song_key::{track_key, TrackMeta};
use media_ferry::storage;
use media_ferry::sync::{apply_likes, build_copy_jobs, confirmed, AppConfig};

/// Needs nobody to approve anything: no token is asked for or sent.
#[test]
#[ignore = "needs a Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_is_found() {
    let started = Instant::now();
    let players = find::around().unwrap();
    println!("around   {players:?}, in {:.1?}", started.elapsed());
    let player = players.first().expect("none announced itself");
    // 192.0.2.1 is nobody's: as when its address has changed
    for last in [&*player.address, "", "192.0.2.1", "10.255.255.1"] {
        let started = Instant::now();
        let found = find::locate(&player.serial, last).unwrap();
        println!(
            "located  {found:?} from {last:?}, in {:.1?}",
            started.elapsed()
        );
        assert_eq!(found.serial, player.serial);
    }
}

#[test]
#[ignore = "needs a Walkman running musicOS on Wi-Fi, and someone to approve it"]
fn a_real_walkman_is_listed_whole() {
    let address = std::env::var("MUSICOS_WALKMAN").expect("MUSICOS_WALKMAN is its address");
    let found = Found::at(&address).unwrap();
    println!("found    {}, serial {}", found.model, found.serial);
    let serial = found.serial.clone();

    let request = pair::ask(&found, pair::Wish::Look).unwrap();
    println!(
        "approve  open {} and check the code {}; allow only read",
        request.page, request.code
    );
    let token = loop {
        if let Some(token) = request.look(&found).unwrap() {
            break token;
        }
        std::thread::sleep(pair::PAUSE);
    };
    let client = found.sign_in(&serial, token).unwrap();

    // a token is not left valid for 30 days when something fails
    let listed = list(&client);
    client.sign_out().unwrap();
    println!("signed out");
    listed.unwrap();
}

fn list(client: &Client) -> Result<(), String> {
    for room in client.storages().map_err(|t| t.text)? {
        let mut lists = vec![];
        for _ in 0..2 {
            let started = Instant::now();
            let files = listing::everything(client, room.storage).map_err(|t| t.text)?;
            println!(
                "listed   {}: {} files, {:.1} GB, in {:.1} s",
                room.storage.name(),
                files.len(),
                files.iter().map(|f| f.size).sum::<u64>() as f64 / 1e9,
                started.elapsed().as_secs_f64()
            );
            lists.push(files);
        }
        if lists[0] != lists[1] {
            return Err("asked a second time, it gave another list".into());
        }
    }
    Ok(())
}

/// What Preview shows for the player in use, by the settings in
/// `SONY_SYNC_ROOT`: over Wi-Fi when its cable is not plugged in. Saved in that
/// folder, to compare one way with the other.
#[test]
#[ignore = "needs a paired Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_is_previewed() {
    let root = std::env::var("SONY_SYNC_ROOT").expect("SONY_SYNC_ROOT has the settings");
    let mut config = AppConfig::load_without_detect();
    let started = Instant::now();
    let preview = confirmed::preview(&mut config, 0, &mut |_, _, _| {});
    let dest = config.dest_drive();
    println!("read     {dest}, in {:.1?}", started.elapsed());
    println!("space    {:?} (total, free)", storage::disk_usage(&dest));
    println!("sync     {:?}", config.target_refusal());
    let report = &preview.report;
    let plan = report.plan.as_ref().expect(&report.blocked);
    let on_player = &report.device_scans[&dest];
    let jobs = build_copy_jobs(&config, plan, &report.device_scans);
    println!(
        "preview  {} songs there, {} files to remove, {} to copy",
        on_player.files.len(),
        report.stale_files.len(),
        jobs.len()
    );
    let of_file = |l: &&String| ["+ ", "- ", "~ "].iter().any(|p| l.starts_with(p));
    for line in preview.logs.iter().filter(|l| !of_file(l)) {
        println!("log      {line}");
    }
    let mut lines: Vec<String> = report
        .stale_files
        .iter()
        .map(|r| format!("- {r}"))
        .collect();
    lines.extend(jobs.iter().map(|j| j.progress_label()));
    lines.sort();
    let way = match dest.starts_with("musicos://") {
        true => "wifi",
        false => "cable",
    };
    let save = |name: &str, lines: Vec<String>| {
        let path = std::path::Path::new(&root).join(name);
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    };
    save(&format!("preview-{way}.txt"), lines);
    let sizes = on_player.files.iter();
    let mut sizes: Vec<String> = sizes
        .map(|(rel, (size, _))| format!("{size}\t{rel}"))
        .collect();
    sizes.sort();
    save(&format!("songs-{way}.txt"), sizes);
    let record = storage::read_text(&Manifest::path_for(&dest)).unwrap_or_default();
    save(
        &format!("record-{way}.txt"),
        record.lines().map(String::from).collect(),
    );
}

/// Syncs a few test songs to the internal storage. It needs the exact list of
/// what may change, in `MUSICOS_EXPECTED`, and stops at anything else. Without
/// `MUSICOS_WRITE=yes` it only compares, and writes nothing.
///
/// `MUSICOS_CUES` has lines such as `25|Wi-Fi off|40|Wi-Fi on`: at 25 % the
/// first is printed as a cue, and the other 40 seconds later. With
/// `MUSICOS_AGAIN=yes` the sync has to be cut off, and a second one has to
/// finish it, with nothing but what is left of the list.
#[test]
#[ignore = "writes to a paired Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_is_synced() {
    const OURS: &str = "Media Ferry Test/";
    let expected = std::env::var("MUSICOS_EXPECTED").expect("MUSICOS_EXPECTED is a file");
    let expected = std::fs::read_to_string(expected).unwrap();
    let mut config = AppConfig::load_without_detect();
    let changes = |config: &mut AppConfig| {
        let preview = confirmed::preview(config, 0, &mut |_, _, _| {});
        let dest = config.dest_drive();
        assert!(dest.starts_with("musicos://") && dest.ends_with("/internal"));
        let report = preview.report;
        let plan = report.plan.as_ref().expect(&report.blocked);
        let jobs = build_copy_jobs(config, plan, &report.device_scans);
        let stale = report.stale_files.iter();
        let mut lines: Vec<String> = stale.map(|r| format!("- {r}")).collect();
        lines.extend(jobs.iter().map(|j| j.progress_label()));
        lines.sort();
        for (name, tracks) in &plan.playlist {
            println!("playlist {name}: {tracks:?}");
        }
        let only_ours = report.stale_files.iter().all(|r| r.starts_with(OURS))
            && jobs.iter().all(|j| j.rel_path.starts_with(OURS));
        assert!(only_ours, "more than the test songs: {lines:#?}");
        let shown = report.stale_files.iter().map(|r| storage::fold_rel(r));
        (lines, shown.collect())
    };
    let (lines, shown) = changes(&mut config);
    println!("would change:\n{}", lines.join("\n"));
    assert_eq!(
        lines,
        expected.lines().collect::<Vec<_>>(),
        "not as approved"
    );
    if std::env::var("MUSICOS_WRITE").as_deref() != Ok("yes") {
        println!("nothing was written");
        return;
    }
    let serial = config
        .settings
        .active_profile()
        .unwrap()
        .wifi_serial
        .clone();
    let cues = std::env::var("MUSICOS_CUES").unwrap_or_default();
    let mut done = watched_sync(&mut config, &shown, &serial, &cues);
    if std::env::var("MUSICOS_AGAIN").as_deref() == Ok("yes") {
        let confirmed::Outcome::CutOff(logs) = done else {
            panic!("it was not cut off");
        };
        println!("cut off, as it should be:\n{}", logs.join("\n"));
        println!("CUE Turn Wi-Fi on again");
        let began = Instant::now();
        while find::locate(&serial, "").is_err() {
            assert!(began.elapsed().as_secs() < 600, "it did not come back");
        }
        let (rest, shown) = changes(&mut config);
        println!("left to do:\n{}", rest.join("\n"));
        assert!(rest.iter().all(|l| lines.contains(l)), "not as approved");
        assert!(rest.len() < lines.len(), "what was finished is sent again");
        done = watched_sync(&mut config, &shown, &serial, "");
    }
    match done {
        confirmed::Outcome::Done(logs) => println!("{}", logs.join("\n")),
        confirmed::Outcome::CutOff(logs) => panic!("cut off: {logs:#?}"),
        confirmed::Outcome::Stopped(why) => panic!("{why}"),
        confirmed::Outcome::NotAsShown(now) => panic!("{}", now.why),
    }
    let (left, _) = changes(&mut config);
    assert!(
        left.is_empty(),
        "the next Preview has more to do: {left:#?}"
    );
}

/// Syncs, and prints when a file begins, when the player is waited for, and from
/// where a file goes on after it.
fn watched_sync(
    config: &mut AppConfig,
    shown: &HashSet<String>,
    serial: &str,
    cues: &str,
) -> confirmed::Outcome {
    let started = Instant::now();
    let mut cues: Vec<Vec<String>> = cues
        .lines()
        .map(|l| l.split('|').map(String::from).collect())
        .collect();
    let (mut file, mut at, mut heard) = (String::new(), 0, Instant::now());
    let over = AtomicBool::new(false);
    let done = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut waited = false;
            while !over.load(Ordering::Relaxed) {
                if player::is_waited_for(serial) != waited {
                    waited = !waited;
                    let what = if waited {
                        "waits for it"
                    } else {
                        "waits no more"
                    };
                    println!("{:6.1?} {what}", started.elapsed());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let done = confirmed::sync(config, shown, None, 0, &mut |_| {}, &mut |what, n, all| {
            if what != file {
                println!("{:6.1?} {what}: {n} of {all}", started.elapsed());
                file = what.to_string();
            } else if n < at || heard.elapsed().as_secs() >= 5 {
                println!("{:6.1?} had {at}, goes on to {n}", started.elapsed());
            }
            (at, heard) = (n, Instant::now());
            // only the copies are counted in bytes
            let due =
                |c: &Vec<String>| all > 1_000_000 && n * 100 >= all * c[0].parse::<u64>().unwrap();
            if cues.first().is_some_and(due) {
                let cue = cues.remove(0);
                println!("CUE {}", cue[1]);
                if let [_, _, after, then] = &cue[..] {
                    let (after, then) = (after.parse().unwrap(), then.clone());
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(after));
                        println!("CUE {then}");
                    });
                }
            }
        });
        over.store(true, Ordering::Relaxed);
        done
    });
    println!("synced   in {:.1?}", started.elapsed());
    done
}

/// Likes on the internal storage, with three test songs that are on it already.
/// The likes come from `SONY_SYNC_ROOT`, and never from ListenBrainz.
///
/// Without `MUSICOS_WRITE` it only reads, and says what the first step would
/// write. `MUSICOS_WRITE=first` writes the list. `MUSICOS_WRITE=rest` changes it
/// as somebody at the Walkman would, syncs the likes after each change, and
/// takes the list away again.
#[test]
#[ignore = "writes a playlist to a paired Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_gets_likes() {
    const FIRST: &str = "Media Ferry Test/Plain/01 First.flac";
    const ACCENT: &str = "Media Ferry Test/été/01 Accent.flac";
    const DOTS: &str = "Media Ferry Test/Dots.../01 Dots.flac";
    let write = std::env::var("MUSICOS_WRITE").unwrap_or_default();
    let trial = Trial::begin();
    match &*write {
        "" => {
            assert_eq!(trial.list(), None, "there is a list already");
            trial.like(&[ACCENT, FIRST]);
            let mut session = trial.session();
            let plan = session.refresh(&mut |_| {});
            println!("would write {}: {:?}", trial.path, plan.playlist);
            let ours = [(trial.internal.clone(), vec![ACCENT.into(), FIRST.into()])];
            let mut lists = plan.playlist;
            lists.retain(|_, songs| !songs.is_empty());
            assert_eq!(lists, ours.into(), "not as approved");
        }
        "first" => {
            assert_eq!(trial.list(), None, "there is a list already");
            trial.like(&[ACCENT, FIRST]);
            trial.sync("the first likes", &[ACCENT, FIRST]);
        }
        "rest" => {
            let trash = player::in_trash(&trial.internal);
            assert_eq!(trial.list(), Some(trial.text(&[ACCENT, FIRST])));
            trial.sync("nothing new", &[ACCENT, FIRST]);

            trial.edit(&[DOTS, FIRST]);
            trial.sync("one off and one on, on the Walkman", &[DOTS, FIRST]);

            trial.like(&[ACCENT, DOTS, FIRST]);
            trial.sync("a later like", &[ACCENT, DOTS, FIRST]);
            trial.edit(&[DOTS, FIRST]);
            trial.sync("the later like off again", &[DOTS, FIRST]);

            trial.like(&[ACCENT, DOTS, FIRST]);
            let mut session = trial.session();
            session.refresh(&mut |_| {});
            trial.edit(&[FIRST]);
            let logs = trial.apply(&mut session);
            assert!(logs.contains("was changed on the Walkman"), "{logs}");
            assert_eq!(trial.list(), Some(trial.text(&[FIRST])));
            trial.sync("a change while Likes was open", &[ACCENT, FIRST]);

            trial.last_edits(&[DOTS, FIRST]);
            println!(
                "trash    {trash:?} before, {:?} after",
                player::in_trash(&trial.internal)
            );
        }
        // for a run of the rest that stopped before these
        "end" => {
            assert_eq!(trial.list(), Some(trial.text(&[ACCENT, FIRST])));
            trial.last_edits(&[DOTS, FIRST]);
        }
        other => panic!("MUSICOS_WRITE={other}?"),
    }
    trial.end();
}

struct Trial {
    config: AppConfig,
    index: std::sync::Arc<LibraryIndex>,
    internal: String,
    /// The list of likes.
    path: String,
    before: Vec<(String, u64)>,
}

impl Trial {
    const LIST: &str = "Liked Songs.m3u";

    fn begin() -> Self {
        std::env::var("SONY_SYNC_ROOT").expect("SONY_SYNC_ROOT has the settings");
        let mut config = AppConfig::load_without_detect();
        let _ = config.refresh_active();
        let internal = config.dest_drive();
        assert!(internal.starts_with("musicos://") && internal.ends_with("/internal"));
        let index = LibraryIndex::from_catalog(&config.library());
        let mut trial = Self {
            path: storage::join(&internal, &[Self::LIST]),
            before: Vec::new(),
            internal,
            index,
            config,
        };
        let session = trial.session();
        assert!(session.listenbrainz.is_none() && !session.config.listenbrainz_enabled);
        assert!(!session.config.musicbee_export_playlist);
        trial.before = trial.files();
        println!("files    {} on both storages", trial.before.len());
        trial
    }

    /// Both storages, listed anew. The SD card must have no list of likes: its
    /// likes would count, and the list would be removed.
    fn files(&self) -> Vec<(String, u64)> {
        let sd = self.internal.replace("/internal", "/sd");
        let mut all = Vec::new();
        for folder in [&self.internal, &sd] {
            let started = Instant::now();
            for file in player::walk(folder).unwrap().iter() {
                let list = file.rel.eq_ignore_ascii_case(Self::LIST);
                assert!(!list || folder != &sd, "the card has {}", file.rel);
                if !list {
                    all.push((format!("{folder}/{}", file.rel), file.size));
                }
            }
            println!("listed   {folder}, in {:.1?}", started.elapsed());
        }
        all.sort();
        all
    }

    fn end(&self) {
        assert_eq!(self.files(), self.before, "other files changed");
        println!("nothing else on the Walkman changed");
    }

    fn session(&self) -> likes::Session {
        likes::Session::with_loves(&self.config, None)
    }

    /// Sets the likes there are, as if some came from elsewhere.
    fn like(&self, songs: &[&str]) {
        let mut state = self.session().state;
        let songs = songs.iter().map(|rel| {
            let entry = self.index.by_rel_path(rel).expect("in the test library");
            let meta = TrackMeta {
                artist: entry.artist.clone(),
                title: entry.title.clone(),
                when: 0,
            };
            (track_key(&meta.artist, &meta.title), meta)
        });
        state.liked = songs.collect();
        state.save().unwrap();
    }

    fn text(&self, songs: &[&str]) -> String {
        let lines = songs
            .iter()
            .map(|s| player::spelled_there(&self.internal, s) + "\n");
        format!("#EXTM3U\n{}", lines.collect::<String>())
    }

    fn list(&self) -> Option<String> {
        match storage::read_text(&self.path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("{e}"),
        }
    }

    /// Changes the list as somebody else would.
    fn edit(&self, songs: &[&str]) {
        let on = self.config.checked_target().unwrap();
        player::begin(&on, None).unwrap();
        let written = on.write_text(&self.path, &self.text(songs));
        player::finish(&on);
        written.unwrap();
        println!("edit     the list has {songs:?} now");
    }

    fn last_edits(&self, songs: &[&str]) {
        self.edit_by_musicos(songs);
        self.sync("an edit by musicOS itself", songs);
        self.edit(&[]);
        self.sync("all off", &[]);
        assert_eq!(self.list(), None);
    }

    /// Changes the list through the service's own playlists, which put the
    /// Walkman's folder in front of each song. It takes the first list of that
    /// name, and makes one on the SD card if there is none.
    fn edit_by_musicos(&self, songs: &[&str]) {
        assert!(self.list().is_some());
        let profile = self.config.settings.active_profile().unwrap();
        let found = find::locate(&profile.wifi_serial, &profile.wifi_address).unwrap();
        let token = self.config.credentials.walkman_token(&profile.wifi_serial);
        let token = token.unwrap().expect("paired");
        let at = match found.address.contains(':') {
            true => found.address,
            false => format!("{}:8080", found.address),
        };
        let url = format!("http://{at}/api/v1/playlists/Liked%20Songs");
        let ask = |how: &str| {
            let asked = ureq::request(how, &url).timeout(Duration::from_secs(30));
            asked.set("Authorization", &format!("Bearer {token}"))
        };
        let is_ours = |said: ureq::Response| {
            let said: serde_json::Value = said.into_json().unwrap();
            assert_eq!(said["path"], "/internal/Liked Songs.m3u");
        };
        is_ours(ask("GET").call().unwrap());
        let tracks = songs
            .iter()
            .map(|s| format!("/internal/{}", player::spelled_there(&self.internal, s)));
        let tracks: Vec<String> = tracks.collect();
        let sent = serde_json::json!({ "tracks": tracks, "root": "internal" });
        is_ours(ask("PUT").send_json(sent).unwrap());
        let list = self.list().unwrap();
        println!("edit     musicOS saved {list:?}");
        assert!(list.contains("/contents/"), "not with full paths");
    }

    fn apply(&self, session: &mut likes::Session) -> String {
        let (applied, more) = apply_likes(&self.config, session, &mut |_, _, _| {});
        [applied.logs, more].concat().join("\n")
    }

    /// Reads and applies the likes. Then they, and the list, must be `songs`.
    fn sync(&self, what: &str, songs: &[&str]) {
        let started = Instant::now();
        let mut session = self.session();
        session.refresh(&mut |_| {});
        let read = started.elapsed();
        let logs = self.apply(&mut session);
        let all = started.elapsed();
        println!("likes    {what}: read in {read:.1?}, done in {all:.1?}\n{logs}");
        let sorted = |text: &str| {
            let mut lines: Vec<String> = text.lines().map(String::from).collect();
            lines.sort();
            lines
        };
        let there = self.list().unwrap_or_else(|| self.text(&[]));
        assert_eq!(sorted(&there), sorted(&self.text(songs)), "{what}");
        let liked = self.session().state.liked;
        assert_eq!(liked.len(), songs.len(), "{what}: {liked:?}");
    }
}
