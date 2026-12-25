//! Podcasts on a Zune, over MTP (`crate::zune::podcasts`).
//!
//! `podcast_on_player.object` is `<handle> <address>`: the handle in hex, and
//! a hash of the address the file came from, so a handle the Zune has given
//! to something else is never taken for ours. An episode chosen here that
//! other software put on the Zune is recorded with [`THEIRS`] in front: it
//! isn't sent twice, its plays count, and it is never taken off.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::*;
use crate::util::ProgressFn;
use crate::zune::device::{self, Session};
use crate::zune::objects::{Episode as ZuneEpisode, Link, Show, Writer};
use crate::zune::podcasts::{list, OnZune};
use crate::zune::{convert, keys, upload};

const THEIRS: &str = "theirs ";
const COVER_SIDE: u32 = 240;
/// Failures in a row after which no more are sent.
const GIVE_UP_AFTER: usize = 3;

/// The Zune a [`Job`] is for.
pub(super) struct ZunePlayer {
    /// `zune://<serial>`
    pub uri: String,
    pub key_file: String,
    pub setup: convert::Setup,
}

impl ZunePlayer {
    /// `write` runs the handshake, which changing anything needs.
    fn open(&self, write: bool) -> Result<(Session, u32), String> {
        let serial = device::serial_of(&self.uri).ok_or("no Zune for this player")?;
        let keys = write
            .then(|| keys::load(&self.key_file))
            .transpose()
            .map_err(|e| e.to_string())?;
        let session = Session::open(serial, keys.as_ref()).map_err(|e| e.to_string())?;
        if write && session.asks_for_mtpz() && !session.trusted {
            return Err("the handshake did not run".into());
        }
        let storage = *session.storages.first().ok_or("it reports no storage")?;
        Ok((session, storage))
    }
}

pub(super) fn is_theirs(object: &str) -> bool {
    object.starts_with(THEIRS)
}

fn object_of(handle: u32, url: &str) -> String {
    format!("{handle:08x} {}", short_hash(url))
}

/// Where a recorded episode is now, if the Zune still has that very one.
fn find<'a>(there: &'a [OnZune], object: &str) -> Option<&'a OnZune> {
    let object = object.strip_prefix(THEIRS).unwrap_or(object);
    there.iter().find(|z| object_of(z.handle, &z.url) == object)
}

/// The same episode, whoever put it there.
fn same(z: &OnZune, podcast: &str, e: &Episode) -> bool {
    (!z.url.is_empty() && z.url == e.url)
        || (!z.show.is_empty()
            && caseless(&z.show) == caseless(podcast)
            && caseless(&z.title) == caseless(&e.title))
}

fn published(at: i64) -> String {
    if at <= 0 {
        return String::new();
    }
    let (y, m, d) = civil(at);
    let s = at.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}.0",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

impl Job {
    pub(super) fn read_zune(&mut self, zune: &ZunePlayer, logs: &mut Vec<String>) {
        let there = zune
            .open(false)
            .and_then(|(mut session, _)| list(&mut session).map_err(|e| e.to_string()));
        match there {
            Ok(there) => self.take_in(&there, logs),
            Err(e) => logs.push(format!(
                "Podcasts: could not read what was played on the Zune: {e}"
            )),
        }
    }

    /// Records what is on the Zune, and what was played there.
    fn take_in(&mut self, there: &[OnZune], logs: &mut Vec<String>) {
        let mut now_on = Vec::new();
        let mut used = HashSet::new();
        for mut o in self.on_player() {
            // one that is gone was lost: a sync puts it back
            if let Some(z) = find(there, &o.object) {
                used.insert(z.handle);
                o.plays = z.plays;
                o.position_ms = z.place_ms.into();
                now_on.push(o);
            }
        }
        let known: HashSet<(String, String)> = now_on
            .iter()
            .map(|o| (o.show.clone(), o.episode.clone()))
            .collect();
        for e in self.episodes() {
            let chosen = self.rules.shows.get(&e.show).is_some_and(|r| !r.off);
            if !chosen || known.contains(&(e.show.clone(), e.id.clone())) {
                continue;
            }
            let podcast = self.store.get(&e.show).map_or("", |p| p.title.as_str());
            let Some(z) = there
                .iter()
                .find(|z| !used.contains(&z.handle) && same(z, podcast, &e))
            else {
                continue;
            };
            used.insert(z.handle);
            now_on.push(OnPlayer {
                show: e.show,
                episode: e.id,
                object: format!("{THEIRS}{}", object_of(z.handle, &z.url)),
                plays: z.plays,
                position_ms: z.place_ms.into(),
            });
        }
        if let Err(e) = self.catalog.read_podcast_player(&self.serial, &now_on) {
            logs.push(format!("Podcasts: could not save what was played: {e}"));
        }
    }

    pub(super) fn remove_zune(
        &self,
        zune: &ZunePlayer,
        space: Option<u64>,
        logs: &mut Vec<String>,
    ) -> usize {
        let episodes = self.episodes();
        let doomed = self.doomed(&self.plan(&episodes, space));
        if doomed.is_empty() {
            return 0;
        }
        let failed = match zune.open(true) {
            Ok((mut session, storage)) => {
                self.take_off(&mut session, storage, &episodes, &doomed, logs)
            }
            Err(e) => {
                logs.push(format!("Podcasts: nothing removed from the Zune: {e}"));
                doomed.len()
            }
        };
        device::invalidate_disk_usage(&zune.uri);
        failed
    }

    /// What a plan takes off, with why. Never other software's.
    fn doomed(&self, plan: &Plan) -> Vec<(OnPlayer, &'static str)> {
        let mut on: HashMap<(String, String), OnPlayer> = self
            .on_player()
            .into_iter()
            .filter(|o| !is_theirs(&o.object))
            .map(|o| ((o.show.clone(), o.episode.clone()), o))
            .collect();
        plan.with(Action::Remove)
            .filter_map(|d| {
                let o = on.remove(&(d.show.clone(), d.episode.clone()))?;
                Some((o, d.why.text()))
            })
            .collect()
    }

    fn take_off<L: Link>(
        &self,
        link: &mut L,
        storage: u32,
        episodes: &[Episode],
        doomed: &[(OnPlayer, &'static str)],
        logs: &mut Vec<String>,
    ) -> usize {
        let there = match list(link) {
            Ok(there) => there,
            Err(e) => {
                logs.push(format!("Podcasts: nothing removed from the Zune: {e}"));
                return doomed.len();
            }
        };
        let mut writer = Writer::new(link, storage);
        let mut failed = 0;
        for (o, why) in doomed {
            let title = title_of(episodes, &o.show, &o.episode);
            let gone = match find(&there, &o.object) {
                Some(z) => writer.remove_episode(z.handle),
                None => Ok(()),
            };
            match gone {
                Ok(()) => {
                    let _ = self
                        .catalog
                        .drop_podcast_on_player(&self.serial, &o.show, &o.episode);
                    logs.push(format!("- podcast: {title} ({why})"));
                }
                Err(e) => {
                    failed += 1;
                    logs.push(format!("Podcasts: could not remove {title}: {e}"));
                }
            }
        }
        failed
    }

    pub(super) fn copy_zune(
        &self,
        zune: &ZunePlayer,
        space: Option<u64>,
        logs: &mut Vec<String>,
        progress: ProgressFn,
    ) -> (usize, usize) {
        let episodes = self.episodes();
        let plan = self.plan(&episodes, space);
        let todo: Vec<(&Episode, PathBuf)> = wanted(&plan, &episodes, Action::Add)
            .filter_map(|e| Some((e, download::existing(&self.downloads, e)?)))
            .collect();
        if todo.is_empty() {
            return (0, 0);
        }
        // read before the session is open: only one can be
        let free = crate::storage::disk_usage(&zune.uri).map(|(_, free)| free);
        progress("Podcasts: opening the Zune", 0, 0);
        let done = match zune.open(true) {
            Ok((mut session, storage)) => self.send(
                &mut session,
                storage,
                &todo,
                &zune.setup,
                free,
                logs,
                progress,
            ),
            Err(e) => {
                logs.push(format!("Podcasts: nothing copied to the Zune: {e}"));
                (0, todo.len())
            }
        };
        device::invalidate_disk_usage(&zune.uri);
        done
    }

    #[allow(clippy::too_many_arguments)]
    fn send<L: Link>(
        &self,
        link: &mut L,
        storage: u32,
        todo: &[(&Episode, PathBuf)],
        setup: &convert::Setup,
        mut free: Option<u64>,
        logs: &mut Vec<String>,
        progress: ProgressFn,
    ) -> (usize, usize) {
        let there = match list(link) {
            Ok(there) => there,
            Err(e) => {
                logs.push(format!("Podcasts: nothing copied to the Zune: {e}"));
                return (0, todo.len());
            }
        };
        let mut writer = Writer::new(link, storage);
        let mut covers: HashMap<&str, Option<Vec<u8>>> = HashMap::new();
        let (mut copied, mut failed, mut in_a_row) = (0, 0, 0);
        for (n, (e, from)) in todo.iter().enumerate() {
            let Some(podcast) = self.store.get(&e.show) else {
                continue;
            };
            // chosen since the Zune was last read
            if there.iter().any(|z| same(z, &podcast.title, e)) {
                logs.push(format!("Podcasts: {} is on the Zune already", e.title));
                continue;
            }
            let label = format!("Podcasts: copying {} of {}: {}", n + 1, todo.len(), e.title);
            progress(&label, 0, e.bytes());
            let cover = covers.entry(&podcast.image).or_insert_with(|| {
                (!podcast.image.is_empty())
                    .then(|| art::jpeg(&podcast.image, COVER_SIDE))
                    .flatten()
            });
            // its file is at fault, not the Zune, until it is sent
            let sent = readied(podcast, e, from, setup).and_then(|(episode, bytes)| {
                let size = bytes.len() as u64;
                if free.is_some_and(|free| free < size + KEEP_FREE) {
                    return Err("the Zune is full".into());
                }
                let show = Show {
                    title: podcast.title.clone(),
                    author: podcast.author.clone(),
                    url: podcast.url.clone(),
                };
                let put =
                    writer.push_episode(&show, &episode, &bytes, cover.as_deref(), &mut |n| {
                        progress(&label, n as u64, size)
                    });
                let handle = put.map_err(|e| {
                    in_a_row += 1;
                    e.to_string()
                })?;
                in_a_row = 0;
                free = free.map(|free| free.saturating_sub(size));
                let on = OnPlayer {
                    show: e.show.clone(),
                    episode: e.id.clone(),
                    object: object_of(handle, &episode.url),
                    ..Default::default()
                };
                // one not recorded would never be removed
                self.catalog
                    .put_podcast_on_player(&self.serial, &on)
                    .map_err(|e| {
                        let _ = writer.remove_episode(handle);
                        format!("could not record it: {e}")
                    })
            });
            match sent {
                Ok(()) => {
                    copied += 1;
                    logs.push(format!("+ podcast: {} · {}", e.title, podcast.title));
                }
                Err(why) => {
                    failed += 1;
                    logs.push(format!("Podcasts: could not copy {}: {why}", e.title));
                }
            }
            if in_a_row >= GIVE_UP_AFTER {
                let left = todo.len() - n - 1;
                logs.push(format!(
                    "Podcasts: stopped after {GIVE_UP_AFTER} failures in a row; {left} not sent"
                ));
                failed += left;
                break;
            }
        }
        (copied, failed)
    }
}

/// An episode's file as the Zune plays it: as it came, or converted.
fn readied(
    podcast: &Podcast,
    e: &Episode,
    from: &Path,
    setup: &convert::Setup,
) -> Result<(ZuneEpisode, Vec<u8>), String> {
    let read = |file: &Path| fs::read(file).map_err(|e| e.to_string());
    let (track, bytes) = match upload::prepare(from, "", None) {
        upload::Ready::Track(track) => (track, read(from)?),
        upload::Ready::Convert {
            mut track, shape, ..
        } => {
            let preset = convert::Preset::Aac;
            upload::as_preset(&mut track, preset);
            let ffmpeg = convert::find(&setup.ffmpeg)?;
            let cache = convert::cache_dir();
            convert::room(&cache)?;
            let file = convert::converted(&ffmpeg, &cache, from, "", shape, preset)?;
            let bytes = read(&file);
            convert::prune(&cache, setup.keep);
            (track, bytes?)
        }
    };
    let length = match track.duration_ms {
        0 => e.length_s.saturating_mul(1000),
        ms => ms,
    };
    let episode = ZuneEpisode {
        title: e.title.clone(),
        author: podcast.author.clone(),
        description: e.description.clone(),
        url: e.url.clone(),
        published: published(e.published),
        duration_ms: length,
        format: track.format,
        extension: track.extension,
    };
    Ok((episode, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::podcast::feed::Item;
    use crate::podcast::rules::{Rule, ShowRule};
    use crate::zune::objects::{fake::Fake, format, zprop, PropValue, ROOT};
    use crate::zune::track::USE_COUNT;

    const EPISODES: &str = "Podcasts/Salt & Tide";

    /// Silent MPEG audio: 128 kbit/s, 44.1 kHz.
    fn mp3() -> Vec<u8> {
        let mut one = vec![0xff, 0xfb, 0x90, 0x00];
        one.resize(417, 0);
        one.repeat(100)
    }

    /// A podcast of four episodes, all downloaded, of which the two newest
    /// unplayed are wanted.
    fn job(dir: &Path) -> Job {
        let mut store = Store::default();
        let (show, _) = store
            .follow("https://salt.example/rss", "Salt & Tide")
            .unwrap();
        let mut catalog = Catalog::open(Some(&dir.join("c.sqlite"))).unwrap();
        let items: Vec<Item> = (1..=4)
            .map(|n| Item {
                guid: format!("g{n}"),
                url: format!("https://salt.example/{n}.mp3"),
                title: format!("Part {n}"),
                published: 1_700_000_000 + n * 86_400,
                length_s: 1000,
                ..Item::default()
            })
            .collect();
        catalog.merge_podcast_episodes(&show, &items, 0).unwrap();
        for e in catalog.podcast_episodes(&show) {
            let file = format!("{}.mp3", e.title);
            fs::write(dir.join(&file), mp3()).unwrap();
            let size = mp3().len() as u64;
            catalog.set_podcast_file(&show, &e.id, &file, size).unwrap();
        }
        let rule = ShowRule {
            rule: Rule::NewestUnplayed,
            count: 2,
            ..ShowRule::default()
        };
        let mut rules = PodcastSelection::default();
        rules.shows.insert(show, rule);
        Job {
            on: Target::at(dir),
            root: PathBuf::new(),
            zune: None,
            fnn: None,
            apple: false,
            serial: "zune-x".into(),
            rules,
            store,
            store_path: dir.join("podcasts.json"),
            catalog,
            downloads: dir.into(),
            check_feeds: false,
        }
    }

    /// Reads, removes and copies as a sync does, and gives what the log says.
    fn sync(job: &mut Job, z: &mut Fake) -> Vec<String> {
        let mut logs = Vec::new();
        let there = list(z).unwrap();
        job.take_in(&there, &mut logs);
        let episodes = job.episodes();
        let doomed = job.doomed(&job.plan(&episodes, None));
        assert_eq!(job.take_off(z, 1, &episodes, &doomed, &mut logs), 0);
        let plan = job.plan(&episodes, None);
        let todo: Vec<(&Episode, PathBuf)> = wanted(&plan, &episodes, Action::Add)
            .map(|e| (e, download::existing(&job.downloads, e).unwrap()))
            .collect();
        job.send(
            z,
            1,
            &todo,
            &convert::Setup::default(),
            None,
            &mut logs,
            &mut |_, _, _| {},
        );
        logs
    }

    fn episodes_on(z: &Fake) -> Vec<String> {
        let mut paths = z.paths();
        paths.retain(|p| p.ends_with(".mp3"));
        paths
    }

    #[test]
    fn a_finished_episode_makes_way_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path());
        let mut z = Fake::default();
        sync(&mut job, &mut z);
        let first = [
            format!("{EPISODES}/Part 3.mp3"),
            format!("{EPISODES}/Part 4.mp3"),
        ];
        assert_eq!(episodes_on(&z), first);
        assert!(sync(&mut job, &mut z).is_empty(), "nothing more to do");

        // one heard to the end, one begun
        let four = z.by_path(&first[1]).unwrap();
        let three = z.by_path(&first[0]).unwrap();
        let set = |z: &mut Fake, h: u32, code: u16, v: u32| {
            let props = &mut z.objects.get_mut(&h).unwrap().props;
            props.insert(code, PropValue::U32(v));
        };
        set(&mut z, four, USE_COUNT, 1);
        set(&mut z, three, zprop::PLACE, 90_000);
        sync(&mut job, &mut z);
        assert_eq!(
            episodes_on(&z),
            [
                format!("{EPISODES}/Part 2.mp3"),
                format!("{EPISODES}/Part 3.mp3")
            ]
        );
        let begun = job.episodes().into_iter().find(|e| e.title == "Part 3");
        assert_eq!(begun.unwrap().position_ms, 90_000);

        // off this player: all of ours come off, and the folder with them
        job.rules.shows.values_mut().for_each(|r| r.off = true);
        sync(&mut job, &mut z);
        assert_eq!(episodes_on(&z), [""; 0]);
        assert_eq!(z.by_path(EPISODES), None);
        assert!(z.by_path("Podcasts").is_some());
    }

    #[test]
    fn what_other_software_put_there_is_used_and_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path());
        let mut z = Fake::default();
        // its address differs, its names do not
        let show = Show {
            title: "Salt & Tide".into(),
            url: "https://salt.example/rss".into(),
            ..Show::default()
        };
        let theirs = ZuneEpisode {
            title: "Part 4".into(),
            url: "https://cdn.example/4.mp3?x".into(),
            format: format::MP3,
            extension: "mp3".into(),
            ..ZuneEpisode::default()
        };
        let h = Writer::new(&mut z, 1)
            .push_episode(&show, &theirs, b"x", None, &mut |_| {})
            .unwrap();
        sync(&mut job, &mut z);
        assert_eq!(episodes_on(&z).len(), 2, "not sent twice");
        let shows = z.objects.values().filter(|o| o.format == format::SHOW);
        assert_eq!(shows.count(), 1, "in the podcast that was there");

        let props = &mut z.objects.get_mut(&h).unwrap().props;
        props.insert(USE_COUNT, PropValue::U32(1));
        sync(&mut job, &mut z);
        let played = job.episodes().into_iter().find(|e| e.title == "Part 4");
        assert!(played.unwrap().played, "its plays count");
        assert!(z.objects.contains_key(&h), "but it stays");
        assert!(!job.describe(None).iter().any(|l| l.starts_with('-')));

        job.rules.shows.values_mut().for_each(|r| r.off = true);
        sync(&mut job, &mut z);
        assert_eq!(episodes_on(&z), [format!("{EPISODES}/Part 4.mp3")]);
    }

    #[test]
    fn a_handle_given_to_something_else_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path());
        let mut z = Fake::default();
        sync(&mut job, &mut z);
        let h = z.by_path(&format!("{EPISODES}/Part 4.mp3")).unwrap();
        let props = &mut z.objects.get_mut(&h).unwrap().props;
        props.insert(zprop::SOURCE_URL, PropValue::Long("https://other/1".into()));
        props.insert(zprop::NAME, PropValue::Str("Another".into()));
        job.rules.shows.values_mut().for_each(|r| r.off = true);
        sync(&mut job, &mut z);
        assert!(z.objects.contains_key(&h));
        assert_eq!(z.objects.values().filter(|o| o.parent == ROOT).count(), 2);
    }

    #[test]
    fn an_unplugged_zune_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path());
        let mut z = Fake {
            unplug_after: Some(1),
            ..Fake::default()
        };
        let logs = sync(&mut job, &mut z);
        assert!(
            logs.iter().any(|l| l.contains("could not copy")),
            "{logs:?}"
        );
        assert_eq!(job.on_player().len(), 1);
        z.gone = false;
        z.unplug_after = None;
        sync(&mut job, &mut z);
        assert_eq!(episodes_on(&z).len(), 2);
    }

    #[test]
    fn a_length_the_feed_leaves_out_comes_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path());
        let show = job.store.podcasts[0].id.clone();
        let item = Item {
            guid: "g9".into(),
            url: "https://salt.example/9.mp3".into(),
            title: "Part 9".into(),
            published: 1_800_000_000,
            ..Item::default()
        };
        let items = [item];
        job.catalog
            .merge_podcast_episodes(&show, &items, 0)
            .unwrap();
        let size = mp3().len() as u64;
        fs::write(dir.path().join("9.mp3"), mp3()).unwrap();
        let find = |job: &Job| {
            job.episodes()
                .into_iter()
                .find(|e| e.title == "Part 9")
                .unwrap()
        };
        let id = find(&job).id;
        job.catalog
            .set_podcast_file(&show, &id, "9.mp3", size)
            .unwrap();
        job.fill_lengths();
        assert_eq!(find(&job).length_s, 2);
        // the next look at the feed keeps it
        job.catalog
            .merge_podcast_episodes(&show, &items, 0)
            .unwrap();
        assert_eq!(find(&job).length_s, 2);
    }

    #[test]
    fn dates_are_as_the_zune_writes_them() {
        assert_eq!(published(1_700_000_000), "20231114T221320.0");
        assert_eq!(published(0), "");
    }

    #[test]
    fn apples_software_gets_only_what_it_plays() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("episode.opus");
        std::fs::write(&file, b"x").unwrap();
        let mut ipod = job(dir.path());
        assert_eq!(ipod.unplayable(&file, "opus"), "");
        ipod.apple = true;
        assert!(ipod.unplayable(&file, "opus").contains(".opus"));
        assert_eq!(ipod.unplayable(&file, "mp3"), "");
        assert_eq!(ipod.unplayable(&file, "m4a"), "");
    }
}
