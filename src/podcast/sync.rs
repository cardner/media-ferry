//! Puts episodes on an iPod with RockWheel or RepriseOS or of the 1st to 3rd
//! generation, or a classic Zune, and
//! reads what was played there.
//!
//! RockWheel lists every file below a folder named `Podcasts` in its Podcasts
//! menu, not among the music (`apps/tagcache.c`, `unsynced_kind()`): shows by
//! their album tag, episodes by their date tag. It remembers the place in
//! each. So an episode goes to `/Podcasts/<show>/<date> <title>.mp3` with
//! those tags set, and played state comes back from RockWheel's own database:
//! a place means begun, no place and a play means played.
//!
//! RepriseOS lists what its iTunesDB says is a podcast. There an episode is
//! stored as music is, under `iPod_Control/Music/Fnn/`, and [`episodes_on`]
//! tells the iTunesDB writer (`crate::ipod::sync_db`) which files they are.
//! Plays and places come back from the iTunesDB and `Play Counts`.
//!
//! A Zune takes them over MTP: see [`zune`].
//!
//! A sync calls, in order: [`prepare`] (read the player, check feeds,
//! download), [`remove`], then after the music [`copy`]. Only files this app
//! put there, listed in `podcast_on_player`, are ever removed.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use super::draw::{civil, hours};
use super::rules::{self, Action, Plan, PodcastSelection};
use super::store::{Podcast, Store};
use super::{art, download, now, refresh, short_hash, Episode, OnPlayer};
use crate::catalog::Catalog;
use crate::ipod::{build, tagcache, Firmware};
use crate::sync::AppConfig;
use crate::walkman::human_size;

mod zune;

const FOLDER: &str = "Podcasts";
const COVER: &str = "cover.jpg";
const COVER_SIDE: u32 = 600;
/// Feeds checked this recently are not checked again: the preview has just
/// done it, and the sync must do what the preview said.
const FRESH_S: i64 = 30 * 60;
/// Left free on the iPod for its own files.
const KEEP_FREE: u64 = 64 << 20;

pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, u64);

/// Whether a root-relative path on an iPod is a podcast's.
pub fn is_podcast_path(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(|dir| dir.eq_ignore_ascii_case(FOLDER))
}

/// Why this player gets no podcasts, for the screen; empty when it does.
pub fn unsupported(config: &AppConfig) -> &'static str {
    if config.is_zune() {
        return "";
    }
    let profile = config
        .settings
        .active_profile()
        .filter(|_| config.is_ipod());
    let known = profile.and_then(|p| {
        let firmware = crate::walkman::ipod_firmware_known(&p.internal_drive, &p.ipod_firmware)?;
        let early = match firmware {
            Firmware::Stock => crate::walkman::ipod_is_early(&p.internal_drive)?,
            _ => false,
        };
        Some((firmware, early))
    });
    match known {
        Some((Firmware::RockWheel | Firmware::RepriseOs, _) | (Firmware::Stock, true)) => "",
        Some(_) => "Not copied yet: podcasts only go on Zunes, 1st to 3rd generation iPods, and iPods with RockWheel or RepriseOS.",
        None => "Podcasts don't go on every iPod. Connect this one to check.",
    }
}

/// One player and everything known about its podcasts.
struct Job {
    /// Empty for a Zune, which has no files to reach.
    root: PathBuf,
    zune: Option<zune::ZunePlayer>,
    /// The folder of the music when episodes go among it (RepriseOS).
    fnn: Option<String>,
    /// An iPod with Apple's software: it plays fewer formats, and those that
    /// get podcasts show no pictures.
    apple: bool,
    serial: String,
    rules: PodcastSelection,
    store: Store,
    store_path: PathBuf,
    catalog: Catalog,
    downloads: PathBuf,
    check_feeds: bool,
}

impl Job {
    /// None when the player gets no podcasts, or isn't here.
    fn open(config: &AppConfig) -> Result<Option<Self>, String> {
        if !unsupported(config).is_empty() || !config.dest_is_connected() {
            return Ok(None);
        }
        // asked before each step, as each opens the player anew
        if let Some(why) = config.target_refusal() {
            return Err(why);
        }
        let zune = config.is_zune().then(|| zune::ZunePlayer {
            uri: config.dest_drive(),
            key_file: config.settings.zune_key_file.clone(),
            ffmpeg: config.settings.zune_ffmpeg.clone(),
        });
        let (root, music) = match crate::sync::ipod_layout(&config.dest_drive()) {
            _ if zune.is_some() => Default::default(),
            Some(layout) => layout,
            None => return Ok(None),
        };
        let Some(profile) = config.settings.active_profile() else {
            return Ok(None);
        };
        let serial = profile.primary_serial().to_string();
        let catalog = Catalog::open(None).map_err(|e| format!("catalog: {e}"))?;
        if serial.is_empty()
            || (profile.podcasts.shows.is_empty() && catalog.podcast_on_player(&serial).is_empty())
        {
            return Ok(None);
        }
        let downloads = download::default_dir();
        download::check_dir(&downloads, Path::new(&config.source_dir()))?;
        let firmware =
            crate::walkman::ipod_firmware_for(&profile.internal_drive, &profile.ipod_firmware);
        Ok(Some(Self {
            root,
            apple: zune.is_none() && firmware == Firmware::Stock,
            fnn: (zune.is_none() && crate::ipod::uses_short_names(&music)).then_some(music),
            zune,
            serial,
            rules: profile.podcasts.clone(),
            store: Store::load()?,
            store_path: Store::path(),
            catalog,
            downloads,
            check_feeds: config.settings.sync_steps.podcast_feeds,
        }))
    }

    fn on_player(&self) -> Vec<OnPlayer> {
        self.catalog.podcast_on_player(&self.serial)
    }

    /// Episodes of the podcasts followed, and of those unfollowed whose
    /// episodes are to come off.
    fn episodes(&self) -> Vec<Episode> {
        let mut shows: Vec<&str> = self.store.podcasts.iter().map(|p| p.id.as_str()).collect();
        for (id, rule) in &self.rules.shows {
            if rule.off && self.store.get(id).is_none() {
                shows.push(id);
            }
        }
        shows
            .into_iter()
            .flat_map(|id| self.catalog.podcast_episodes(id))
            .collect()
    }

    fn plan(&self, episodes: &[Episode], space: Option<u64>) -> Plan {
        let on: HashSet<(String, String)> = self
            .on_player()
            .into_iter()
            // one from the other firmware is of no use there: it goes on again
            .filter(|o| self.misplaced(&o.object).is_none())
            .map(|o| (o.show, o.episode))
            .collect();
        rules::plan(&self.rules, episodes, &on, space)
    }

    /// Whether a sync decides about this podcast's episodes. The others on the
    /// player stay: those of podcasts without a rule or no longer followed.
    fn decides(&self, show: &str) -> bool {
        self.rules
            .shows
            .get(show)
            .is_some_and(|r| r.off || self.store.get(show).is_some())
    }

    fn space(&self, config: &AppConfig, budget: u64) -> u64 {
        if budget == 0 {
            return 0;
        }
        let limited = config.settings.active_profile().is_some_and(|p| {
            if config.dest_is_internal() {
                p.internal_max_gb > 0.0
            } else {
                p.sd_max_gb > 0.0
            }
        });
        let (mut ours, mut stay, mut misplaced) = (0, 0, 0);
        let episodes = self.zune.is_some().then(|| self.episodes());
        for o in self.on_player() {
            if let Some(file) = self.misplaced(&o.object) {
                if self.decides(&o.show) {
                    misplaced += fs::metadata(file).map_or(0, |m| m.len());
                }
                continue;
            }
            let bytes = match &episodes {
                // as the plan counts them
                Some(episodes) => episodes
                    .iter()
                    .find(|e| e.show == o.show && e.id == o.episode)
                    .map_or(0, Episode::bytes),
                None => {
                    let file = self.file(&o.object).and_then(|f| fs::metadata(f).ok());
                    file.map_or(0, |m| m.len())
                }
            };
            if self.decides(&o.show) {
                ours += bytes;
            } else {
                stay += bytes;
            }
        }
        // these come off first, and `budget` counts them neither free nor held
        let budget = if limited { budget } else { budget + misplaced };
        if limited || self.fnn.is_some() {
            // among the music, `budget` has counted them already
            budget.saturating_sub(stay).max(1)
        } else {
            // free space, which the podcasts there now are not part of
            budget + ours
        }
    }

    /// The file of an episode recorded as on the player. A path that could
    /// lead anywhere else gives None.
    fn file(&self, object: &str) -> Option<PathBuf> {
        let rel = Path::new(object);
        let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
        let inside = match &self.fnn {
            Some(music) => object
                .strip_prefix(&format!("{music}/"))
                .is_some_and(|o| crate::ipod::is_short_layout(o) && o.matches('/').count() == 1),
            None => {
                rel.components().count() == 3
                    && rel.components().next() == Some(Component::Normal(FOLDER.as_ref()))
            }
        };
        (plain && inside).then(|| self.root.join(rel))
    }

    /// The file of an episode copied when this iPod ran the other firmware
    /// (RockWheel or RepriseOS), which keeps them elsewhere.
    fn misplaced(&self, object: &str) -> Option<PathBuf> {
        if self.zune.is_some() {
            return None;
        }
        let rel = Path::new(object);
        let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
        let parts: Vec<&str> = object.split('/').collect();
        let there = match (&self.fnn, parts.as_slice()) {
            (Some(_), [folder, _, _]) => *folder == FOLDER,
            (None, [control, music, fnn, name]) => {
                control.eq_ignore_ascii_case("iPod_Control")
                    && music.eq_ignore_ascii_case("Music")
                    && crate::ipod::is_short_layout(&format!("{fnn}/{name}"))
            }
            _ => false,
        };
        (plain && there).then(|| self.root.join(rel))
    }

    /// Takes off the episodes the other firmware left. Returns how many
    /// could not be; those stay recorded, for the next sync to try again.
    fn remove_misplaced(&self, logs: &mut Vec<String>) -> usize {
        let (mut removed, mut failed) = (0, 0);
        for o in self.on_player() {
            let Some(file) = self.misplaced(&o.object) else {
                continue;
            };
            if !self.decides(&o.show) {
                continue;
            }
            match fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    failed += 1;
                    logs.push(format!("Podcasts: could not remove {}: {e}", o.object));
                }
                _ => {
                    let _ = self
                        .catalog
                        .drop_podcast_on_player(&self.serial, &o.show, &o.episode);
                    removed += 1;
                    if let Some(folder) = file.parent().filter(|_| self.fnn.is_some()) {
                        tidy(folder);
                    }
                }
            }
        }
        if removed > 0 {
            logs.push(format!(
                "Podcasts: removed {} from this iPod's other firmware",
                count(removed)
            ));
        }
        failed
    }

    /// Fills in lengths feeds leave out, from the files. Without one, an
    /// episode left near its end would never count as played.
    fn fill_lengths(&self) {
        for e in self.episodes().iter().filter(|e| e.length_s == 0) {
            let length = download::existing(&self.downloads, e)
                .and_then(|file| crate::ipod::tags::read(&file).ok())
                .map_or(0, |tags| tags.length_ms / 1000);
            if length > 0 {
                let _ = self.catalog.set_podcast_length(&e.show, &e.id, length);
            }
        }
    }

    /// Takes in what was played and deleted on the player.
    fn read(&mut self, logs: &mut Vec<String>) {
        self.fill_lengths();
        if let Some(zune) = self.zune.take() {
            self.read_zune(&zune, logs);
            self.zune = Some(zune);
            return;
        }
        let before = self.on_player();
        if before.is_empty() || !self.root.is_dir() {
            return;
        }
        let places = if self.fnn.is_some() {
            crate::ipod::podcast_places(&self.root)
        } else {
            tagcache::Db::open(&self.root).map(|db| {
                db.entries
                    .into_iter()
                    .filter(|e| is_podcast_path(&e.path))
                    .map(|e| (fold(&e.path), (e.playcount, u64::from(e.position_ms))))
                    .collect()
            })
        };
        let places: HashMap<String, (u32, u64)> = match places {
            Ok(places) => places,
            Err(e) => {
                logs.push(format!(
                    "Podcasts: could not read what was played on the iPod: {e:#}"
                ));
                HashMap::new()
            }
        };
        let mut now_on = Vec::new();
        let mut deleted = 0;
        for mut o in before {
            let Some(file) = self.file(&o.object) else {
                // kept until a sync has removed the file
                let gone = |e: std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
                if self
                    .misplaced(&o.object)
                    .is_some_and(|f| !fs::symlink_metadata(f).is_err_and(gone))
                {
                    now_on.push(o);
                }
                continue;
            };
            match fs::symlink_metadata(&file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Deleted on the iPod: done with, so it must not come
                    // back. When its whole folder is gone too, the iPod was
                    // more likely wiped, and it may.
                    // RepriseOS can't delete one, so there it was lost.
                    if self.fnn.is_none()
                        && file.parent().is_some_and(Path::is_dir)
                        && self
                            .catalog
                            .mark_podcast_played(&o.show, &o.episode, true)
                            .is_ok()
                    {
                        deleted += 1;
                    }
                    continue;
                }
                // not there to be read just now: nothing learned
                Err(_) => {}
                Ok(_) => {
                    // no entry: copied since the iPod last built its database
                    if let Some(&(plays, place)) = places.get(&fold(&o.object)) {
                        // RockWheel counts a play each time one is left, so
                        // plays only mean "played" when no place is kept. A
                        // rebuilt database counts from 0 again. RepriseOS
                        // counts one that was heard to its end.
                        if self.fnn.is_some() {
                            o.position_ms = place;
                            o.plays = plays;
                        } else if place > 0 {
                            o.position_ms = place;
                        } else if plays >= o.plays {
                            o.position_ms = 0;
                            o.plays = plays;
                        }
                    }
                }
            }
            now_on.push(o);
        }
        if let Err(e) = self.catalog.read_podcast_player(&self.serial, &now_on) {
            logs.push(format!("Podcasts: could not save what was played: {e}"));
            return;
        }
        if deleted > 0 {
            logs.push(format!(
                "Podcasts: {} deleted on the iPod, now marked played",
                count(deleted)
            ));
        }
    }

    /// Checks the feeds of the podcasts on this player.
    fn check(&mut self, logs: &mut Vec<String>, progress: Progress) {
        let old = now() - FRESH_S;
        let ids: Vec<String> = self
            .store
            .podcasts
            .iter()
            .filter(|p| p.checked < old && self.rules.shows.get(&p.id).is_some_and(|r| !r.off))
            .map(|p| p.id.clone())
            .collect();
        if ids.is_empty() || !self.check_feeds {
            return;
        }
        let checked =
            refresh::refresh(&mut self.store, &mut self.catalog, &ids, &mut |t, n, of| {
                progress(&format!("Podcasts: checking {t}"), n as u64, of as u64)
            });
        for c in checked {
            if let Err(e) = c.result {
                let title = self.store.get(&c.id).map_or("", |p| p.title.as_str());
                logs.push(format!(
                    "Podcasts: could not check {title}: {e}. Its episodes are kept."
                ));
            }
        }
        if let Err(e) = self.store.save_to(&self.store_path) {
            logs.push(format!("Podcasts: could not save the feeds' state: {e}"));
        }
    }

    fn download(&self, space: Option<u64>, logs: &mut Vec<String>, progress: Progress) -> usize {
        let episodes = self.episodes();
        let plan = self.plan(&episodes, space);
        let todo: Vec<&Episode> = wanted(&plan, &episodes, Action::Add)
            .filter(|e| download::existing(&self.downloads, e).is_none())
            .collect();
        let mut failed = 0;
        for (n, e) in todo.iter().enumerate() {
            let Some(podcast) = self.store.get(&e.show) else {
                continue;
            };
            let label = format!(
                "Podcasts: downloading {} of {}: {}",
                n + 1,
                todo.len(),
                e.title
            );
            progress(&label, 0, e.bytes());
            let got = download::episode(
                &self.downloads,
                podcast,
                e,
                &self.catalog,
                &mut |have, all| {
                    progress(
                        &label,
                        have,
                        if all > 0 { all } else { e.bytes().max(have) },
                    );
                    true
                },
            );
            if let Err(why) = got {
                failed += 1;
                logs.push(format!("Podcasts: could not download {}: {why}", e.title));
            }
        }
        failed
    }

    fn remove(&self, space: Option<u64>, logs: &mut Vec<String>) -> usize {
        if let Some(zune) = &self.zune {
            return self.remove_zune(zune, space, logs);
        }
        let episodes = self.episodes();
        let plan = self.plan(&episodes, space);
        let objects: HashMap<(String, String), String> = self
            .on_player()
            .into_iter()
            .map(|o| ((o.show, o.episode), o.object))
            .collect();
        let mut failed = self.remove_misplaced(logs);
        for d in plan.with(Action::Remove) {
            let object = objects.get(&(d.show.clone(), d.episode.clone()));
            let Some(file) = object.and_then(|o| self.file(o)) else {
                continue;
            };
            let title = title_of(&episodes, &d.show, &d.episode);
            match fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    failed += 1;
                    logs.push(format!("Podcasts: could not remove {title}: {e}"));
                }
                _ => {
                    let _ = self
                        .catalog
                        .drop_podcast_on_player(&self.serial, &d.show, &d.episode);
                    logs.push(format!("- podcast: {title} ({})", d.why.text()));
                    if let Some(folder) = file.parent().filter(|_| self.fnn.is_none()) {
                        tidy(folder);
                    }
                }
            }
        }
        failed
    }

    fn copy(
        &self,
        space: Option<u64>,
        logs: &mut Vec<String>,
        progress: Progress,
    ) -> (usize, usize) {
        if let Some(zune) = &self.zune {
            return self.copy_zune(zune, space, logs, progress);
        }
        let episodes = self.episodes();
        let plan = self.plan(&episodes, space);
        let (mut copied, mut failed) = (0, 0);
        // a copy would take the place of its record, and leave the file behind
        let stuck: HashSet<(String, String)> = self
            .on_player()
            .into_iter()
            .filter(|o| self.misplaced(&o.object).is_some())
            .map(|o| (o.show, o.episode))
            .collect();
        let todo: Vec<(&Episode, PathBuf)> = wanted(&plan, &episodes, Action::Add)
            .filter(|e| !stuck.contains(&(e.show.clone(), e.id.clone())))
            .filter_map(|e| Some((e, download::existing(&self.downloads, e)?)))
            .collect();
        let mut folders = HashSet::new();
        for (n, (e, from)) in todo.iter().enumerate() {
            let Some(podcast) = self.store.get(&e.show) else {
                continue;
            };
            let label = format!("Podcasts: copying {} of {}: {}", n + 1, todo.len(), e.title);
            match self.copy_one(podcast, e, from, &label, progress) {
                Ok(object) => {
                    copied += 1;
                    logs.push(format!("+ podcast: {} · {}", e.title, podcast.title));
                    if let Some(folder) = self.file(&object).as_deref().and_then(Path::parent) {
                        folders.insert((folder.to_path_buf(), podcast.image.clone()));
                    }
                }
                Err(why) => {
                    failed += 1;
                    logs.push(format!("Podcasts: could not copy {}: {why}", e.title));
                }
            }
        }
        if self.fnn.is_some() {
            if !self.apple {
                progress("Podcasts: covers", 0, 0);
                self.keep_covers();
            }
            return (copied, failed);
        }
        for (folder, image) in folders {
            // for episodes with no picture of their own
            let cover = folder.join(COVER);
            if !image.is_empty() && !cover.exists() {
                progress("Podcasts: covers", 0, 0);
                if let Some(bytes) = art::jpeg(&image, COVER_SIDE) {
                    let _ = fs::write(cover, bytes);
                }
            }
        }
        if copied > 0 {
            crate::ipod::rockwheel::clean_apple_double(&self.root, &[FOLDER]);
        }
        (copied, failed)
    }

    /// Fetches the covers the iTunesDB writer needs. They are kept here: it
    /// goes through all the pictures at each sync.
    fn keep_covers(&self) {
        let shows: HashSet<String> = self.on_player().into_iter().map(|o| o.show).collect();
        for podcast in shows.iter().filter_map(|id| self.store.get(id)) {
            let dir = cover_dir(&self.downloads, &podcast.image);
            let cover = dir.join(COVER);
            if podcast.image.is_empty() || cover.exists() {
                continue;
            }
            if let Some(bytes) = art::jpeg(&podcast.image, COVER_SIDE) {
                let partial = dir.join("cover.partial");
                let _ = fs::create_dir_all(&dir)
                    .and_then(|()| fs::write(&partial, bytes))
                    .and_then(|()| fs::rename(&partial, &cover));
            }
        }
    }

    /// Where an episode goes on this iPod, under a name not yet taken.
    fn free_path(&self, podcast: &Podcast, e: &Episode, ext: &str) -> String {
        if let Some(music) = &self.fnn {
            let path = |n: usize| {
                let key = format!("{FOLDER}/{}/{} {n}.{ext}", podcast.id, short_hash(&e.id));
                format!("{music}/{}", crate::ipod::short_path(&key))
            };
            let mut n = 0;
            while self.root.join(path(n)).exists() {
                n += 1;
            }
            return path(n);
        }
        let (y, m, d) = civil(e.published);
        let day = if e.published > 0 {
            format!("{y:04}-{m:02}-{d:02} ")
        } else {
            String::new()
        };
        let folder = format!("{FOLDER}/{}", name(&podcast.title, 60));
        let stem = format!("{day}{}", name(&e.title, 100));
        let object = format!("{folder}/{stem}.{ext}");
        if self.root.join(&object).exists() {
            // another episode of that name, or a file that isn't ours. Under
            // a name with its own id it can only be this episode.
            return format!("{folder}/{stem} {}.{ext}", short_hash(&e.id));
        }
        object
    }

    /// Why this player can't play a downloaded episode; empty when it can.
    fn unplayable(&self, file: &Path, ext: &str) -> String {
        let dotted = format!(".{ext}");
        let tags = crate::ipod::tags::read(file).unwrap_or_default();
        if !self.apple || crate::ipod::tags::playable(&dotted, &tags, Firmware::Stock) {
            return String::new();
        }
        format!("Apple's iPod software can't play this {dotted} file")
    }

    fn copy_one(
        &self,
        podcast: &Podcast,
        e: &Episode,
        from: &Path,
        label: &str,
        progress: Progress,
    ) -> Result<String, String> {
        // tagged beside the download, so that stays as it came
        let ext = from
            .extension()
            .map_or("mp3".into(), |x| x.to_string_lossy().to_lowercase());
        let why = self.unplayable(from, &ext);
        if !why.is_empty() {
            return Err(why);
        }
        let staged = from.with_extension(format!("tagging.{ext}"));
        let tagged = fs::copy(from, &staged)
            .map_err(anyhow::Error::from)
            .and_then(|_| tag(&staged, &ext, podcast, e));
        // without tags it still plays and is still listed as a podcast
        let source = if tagged.is_ok() { &staged } else { from };
        let done = self.place(podcast, e, source, &ext, label, progress);
        let _ = fs::remove_file(&staged);
        done
    }

    fn place(
        &self,
        podcast: &Podcast,
        e: &Episode,
        source: &Path,
        ext: &str,
        label: &str,
        progress: Progress,
    ) -> Result<String, String> {
        let io = |e: std::io::Error| e.to_string();
        let size = fs::metadata(source).map_err(io)?.len();
        let object = self.free_path(podcast, e, ext);
        let to = self.root.join(&object);
        if let Some((_, free)) = crate::storage::disk_usage(&self.root.to_string_lossy()) {
            if free < size + KEEP_FREE {
                return Err("the iPod is full".into());
            }
        }
        if let Some(folder) = to.parent() {
            fs::create_dir_all(folder).map_err(io)?;
        }
        // not an audio name until it is whole, so the iPod never lists half
        let partial = to.with_extension("partial");
        let written = write_file(source, &partial, size, &mut |n| progress(label, n, size));
        if let Err(e) = written {
            let _ = fs::remove_file(&partial);
            return Err(e.to_string());
        }
        let on = OnPlayer {
            show: e.show.clone(),
            episode: e.id.clone(),
            object: object.clone(),
            ..Default::default()
        };
        // recorded first: a file not known to be an episode would never be
        // removed, and on RepriseOS would be listed as a song
        if let Err(e) = self.catalog.put_podcast_on_player(&self.serial, &on) {
            let _ = fs::remove_file(&partial);
            return Err(format!("could not record it: {e}"));
        }
        if let Err(why) = fs::rename(&partial, &to) {
            let _ = fs::remove_file(&partial);
            let _ = self
                .catalog
                .drop_podcast_on_player(&self.serial, &e.show, &e.id);
            return Err(why.to_string());
        }
        Ok(object)
    }

    /// What a sync would do, in the words of the sync preview.
    fn describe(&self, space: Option<u64>) -> Vec<String> {
        let episodes = self.episodes();
        let plan = self.plan(&episodes, space);
        let adds: Vec<&Episode> = wanted(&plan, &episodes, Action::Add).collect();
        let theirs: HashSet<(String, String)> = self
            .on_player()
            .into_iter()
            .filter(|o| zune::is_theirs(&o.object))
            .map(|o| (o.show, o.episode))
            .collect();
        let removes: Vec<_> = plan
            .with(Action::Remove)
            .filter(|d| !theirs.contains(&(d.show.clone(), d.episode.clone())))
            .collect();
        let mut out = vec![format!(
            "Podcasts: {} episode(s) would be removed, {} added ({})",
            removes.len(),
            adds.len(),
            human_size(adds.iter().map(|e| e.bytes()).sum())
        )];
        for d in &removes {
            let title = title_of(&episodes, &d.show, &d.episode);
            out.push(format!("- podcast: {title} ({})", d.why.text()));
        }
        for e in &adds {
            let show = self.store.get(&e.show).map_or("", |p| p.title.as_str());
            let length = hours(e.length_s.into());
            let gap = if length.is_empty() { "" } else { " · " };
            out.push(format!("+ podcast: {} · {show}{gap}{length}", e.title));
        }
        let misplaced = self
            .on_player()
            .iter()
            .filter(|o| self.decides(&o.show) && self.misplaced(&o.object).is_some())
            .count();
        if misplaced > 0 {
            out.push(format!(
                "Podcasts: {} from this iPod's other firmware would be removed",
                count(misplaced)
            ));
        }
        let left = self
            .on_player()
            .iter()
            .filter(|o| self.store.get(&o.show).is_none() && !self.decides(&o.show))
            .count();
        if left > 0 {
            out.push(format!(
                "Podcasts: {} of podcasts you no longer follow stay on the {}",
                count(left),
                if self.zune.is_some() { "Zune" } else { "iPod" }
            ));
        }
        if plan.no_room() > 0 {
            out.push(format!(
                "Podcasts: no room for {} more chosen",
                count(plan.no_room())
            ));
        }
        out
    }
}

fn cover_dir(downloads: &Path, image: &str) -> PathBuf {
    downloads
        .join("covers")
        .join("full")
        .join(short_hash(image))
}

fn count(n: usize) -> String {
    format!("{n} episode{}", if n == 1 { "" } else { "s" })
}

fn fold(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.nfc().collect::<String>().to_lowercase()
}

fn title_of<'a>(episodes: &'a [Episode], show: &str, id: &str) -> &'a str {
    episodes
        .iter()
        .find(|e| e.show == show && e.id == id)
        .map_or("an episode", |e| e.title.as_str())
}

/// The episodes a plan does this with. Its decisions are in their order.
fn wanted<'a>(
    plan: &'a Plan,
    episodes: &'a [Episode],
    action: Action,
) -> impl Iterator<Item = &'a Episode> {
    let ids: HashSet<(&str, &str)> = plan
        .with(action)
        .map(|d| (d.show.as_str(), d.episode.as_str()))
        .collect();
    episodes
        .iter()
        .filter(move |e| ids.contains(&(e.show.as_str(), e.id.as_str())))
}

/// Feed text as a file name on the iPod: at most `max` bytes, as RockWheel's
/// paths are at most 260.
fn name(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    match out.trim_matches([' ', '.']) {
        "" => "_".into(),
        name => name.into(),
    }
}

/// Removes a podcast's folder once the last episode is gone, with the cover
/// this app put there.
fn tidy(folder: &Path) {
    let Ok(left) = fs::read_dir(folder) else {
        return;
    };
    let only_ours = left.flatten().all(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        name == COVER || name.starts_with("._")
    });
    if only_ours {
        for e in fs::read_dir(folder).into_iter().flatten().flatten() {
            let _ = fs::remove_file(e.path());
        }
        let _ = fs::remove_dir(folder);
    }
}

fn write_file(
    from: &Path,
    to: &Path,
    size: u64,
    progress: &mut dyn FnMut(u64),
) -> std::io::Result<()> {
    let (mut from, mut out) = (File::open(from)?, File::create(to)?);
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        progress(done);
    }
    out.sync_all()?;
    if fs::metadata(to)?.len() != size {
        return Err(std::io::Error::other("the copy is not whole"));
    }
    Ok(())
}

/// Sets what RockWheel lists an episode by. Everything else in the tags stays,
/// chapters and pictures too.
fn tag(file: &Path, ext: &str, podcast: &Podcast, e: &Episode) -> anyhow::Result<()> {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile;
    use lofty::tag::Accessor;
    let date = (e.published > 0).then(|| {
        let (y, m, d) = civil(e.published);
        format!("{y:04}-{m:02}-{d:02}")
    });
    let mut open = File::open(file)?;
    match ext {
        "mp3" => {
            use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, Id3v2Version, TimestampFrame};
            use lofty::TextEncoding;
            let mut mpeg = lofty::mpeg::MpegFile::read_from(
                &mut open,
                ParseOptions::new().read_properties(false),
            )?;
            if mpeg.id3v2().is_none() {
                mpeg.set_id3v2(Id3v2Tag::default());
            }
            let Some(tag) = mpeg.id3v2_mut() else {
                anyhow::bail!("no tag");
            };
            // chapters hold frames of their own in the tag's version
            let old = tag.original_version() != Id3v2Version::V4;
            tag.set_title(e.title.clone());
            tag.set_album(podcast.title.clone());
            tag.set_genre("Podcast".into());
            if !podcast.author.is_empty() {
                tag.set_artist(podcast.author.clone());
            }
            // older versions split it, which only works on a date proper
            if let Some(date) = date.and_then(|d| d.parse().ok()) {
                let id = FrameId::new("TDRC")?;
                let _ = tag.remove(&id);
                tag.insert(Frame::Timestamp(TimestampFrame::new(
                    id,
                    TextEncoding::UTF8,
                    date,
                )));
            }
            mpeg.save_to_path(file, WriteOptions::new().use_id3v23(old))?;
        }
        "m4a" => {
            use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst};
            let mut mp4 = lofty::mp4::Mp4File::read_from(
                &mut open,
                ParseOptions::new().read_properties(false),
            )?;
            if mp4.ilst().is_none() {
                mp4.set_ilst(Ilst::default());
            }
            let Some(tag) = mp4.ilst_mut() else {
                anyhow::bail!("no tag");
            };
            tag.set_title(e.title.clone());
            tag.set_album(podcast.title.clone());
            tag.set_genre("Podcast".into());
            if !podcast.author.is_empty() {
                tag.set_artist(podcast.author.clone());
            }
            if let Some(date) = date {
                let id = AtomIdent::Fourcc(*b"\xa9day");
                let _ = tag.remove(&id).count();
                tag.insert(Atom::new(id, AtomData::UTF8(date)));
            }
            mp4.save_to_path(file, WriteOptions::default())?;
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------- for the app

/// Bytes music and the podcasts a sync decides about may take together on this
/// player; 0 = unknown. `budget` is what music alone could take with the
/// podcasts as they are.
pub fn space(config: &AppConfig, budget: u64) -> u64 {
    match Job::open(config) {
        Ok(Some(job)) => job.space(config, budget),
        _ => budget,
    }
}

/// The episodes among the music of an iPod whose iTunesDB is to be written.
/// They are known by the catalog alone: with the feeds' titles missing, their
/// tags say what they are.
pub fn episodes_on(config: &AppConfig) -> Result<Vec<build::Episode>, String> {
    let Some(serial) = config.settings.active_profile().map(|p| p.primary_serial()) else {
        return Ok(Vec::new());
    };
    let catalog = Catalog::open(None).map_err(|e| format!("catalog: {e}"))?;
    let store = Store::load().unwrap_or_default();
    let downloads = download::default_dir();
    let mut known: HashMap<String, Vec<Episode>> = HashMap::new();
    let mut out = Vec::new();
    for on in catalog.podcast_on_player(serial) {
        if is_podcast_path(&on.object) {
            continue; // from when it ran RockWheel
        }
        let mut episode = build::Episode {
            path: on.object,
            ..Default::default()
        };
        if let Some(podcast) = store.get(&on.show) {
            episode.show.clone_from(&podcast.title);
            episode.author.clone_from(&podcast.author);
            let dir = cover_dir(&downloads, &podcast.image);
            episode.cover_dir = dir.is_dir().then_some(dir);
        }
        let episodes = known
            .entry(on.show.clone())
            .or_insert_with(|| catalog.podcast_episodes(&on.show));
        if let Some(e) = episodes.iter().find(|e| e.id == on.episode) {
            episode.title.clone_from(&e.title);
            episode.description.clone_from(&e.description);
            episode.published = e.published;
        }
        out.push(episode);
    }
    Ok(out)
}

/// What is left of `budget` for music once the podcasts have their space.
pub fn music_budget(config: &AppConfig, budget: u64) -> u64 {
    if budget == 0 {
        return 0;
    }
    let Ok(Some(job)) = Job::open(config) else {
        return budget;
    };
    let total = job.space(config, budget);
    let plan = job.plan(&job.episodes(), Some(total));
    // 0 would mean no limit
    total.saturating_sub(plan.bytes()).max(1)
}

/// The space of music and podcasts together, worked out once per sync: the
/// free space it comes from changes as files are copied. None = unknown.
#[derive(Clone, Copy, Debug)]
pub struct Room(Option<u64>);

impl Room {
    /// `held` is the bytes of music on the player.
    pub fn of(config: &AppConfig, held: u64) -> Self {
        // the music on a Zune costs nothing: its budget is the free space
        let held = if config.is_zune() { 0 } else { held };
        let space = space(config, config.dest_budget_bytes(held));
        Self((space > 0).then_some(space))
    }
}

/// Runs `work` for a player that gets podcasts. What goes wrong is a line in
/// the log: podcasts never stop the music.
fn with_job(config: &AppConfig, work: impl FnOnce(&mut Job, &mut Vec<String>)) -> Vec<String> {
    let mut logs = Vec::new();
    match Job::open(config) {
        Ok(Some(mut job)) => work(&mut job, &mut logs),
        Ok(None) => {}
        Err(e) => logs.push(format!("Podcasts: left as they are: {e}")),
    }
    logs
}

/// Takes in what was played on the connected player.
pub fn read_player(config: &AppConfig) -> Vec<String> {
    with_job(config, |job, logs| job.read(logs))
}

/// Before the sync preview: reads the player, checks feeds, and says what a
/// sync would do. `held` is the bytes of music on the player.
pub fn preview(config: &AppConfig, held: u64, progress: Progress) -> Vec<String> {
    with_job(config, |job, logs| {
        job.read(logs);
        job.check(logs, progress);
        logs.extend(job.describe(Room::of(config, held).0));
    })
}

/// First in a sync, before the music is planned: reads the player, checks
/// feeds and downloads. Gives how many failed.
pub fn prepare(config: &AppConfig, held: u64, logs: &mut Vec<String>, progress: Progress) -> usize {
    let mut failed = 0;
    logs.extend(with_job(config, |job, logs| {
        job.read(logs);
        job.check(logs, progress);
        failed = job.download(Room::of(config, held).0, logs, progress);
    }));
    failed
}

/// Takes off what is done with, before the music is copied.
pub fn remove(config: &AppConfig, room: Room) -> Vec<String> {
    with_job(config, |job, logs| {
        job.remove(room.0, logs);
    })
}

/// Copies the new episodes, after the music's removals have made room.
pub fn copy(config: &AppConfig, room: Room, progress: Progress) -> Vec<String> {
    with_job(config, |job, logs| {
        let (copied, failed) = job.copy(room.0, logs, progress);
        if copied + failed > 0 {
            logs.insert(
                0,
                format!("Podcasts: {copied} episode(s) copied, {failed} failed"),
            );
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit_and_stay_inside_their_folder() {
        assert_eq!(name("../a:b?", 60), "_a_b_");
        assert_eq!(name(" . ", 60), "_");
        assert_eq!(name(&"é".repeat(60), 61).len(), 60);
        for (path, is) in [
            ("Podcasts/A/x.mp3", true),
            ("podcasts/x.mp3", true),
            ("Music/Podcasts", false),
            ("Music/A/x.mp3", false),
        ] {
            assert_eq!(is_podcast_path(path), is, "{path}");
        }
    }
}
