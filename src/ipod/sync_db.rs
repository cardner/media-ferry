//! Indexes the music on an iPod and writes its iTunesDB.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::build::{self, apply_tracks, track_from_tags, Rng, Track};
use super::cache::{Cache, ContentKey, Row};
use super::chunk::{Chunk, ITunesDb};
use super::{
    artists_by_album_artist, artwork_write, device, fits, hash58, is_short_layout, otg, playcounts,
    ratings, read_playlists, relocate_rows, remote, same_song_key, scan, scrobble, tags, unchanged,
    unify_spellings, Firmware, CACHE_PATH, PLAYLISTS,
};
use crate::storage::target::Target;
use crate::util::{atomic, clock, ProgressFn};

#[derive(Clone, Debug)]
pub struct Options {
    /// Folders below the iPod root to index, e.g. `["Music"]`.
    pub folders: Vec<String>,
    pub firmware: Firmware,
    /// FireWire GUID override (16 hex digits); detected when None.
    pub guid: Option<String>,
    pub dry_run: bool,
    pub allow_mass_removal: bool,
    /// Files the sync just removed on purpose (root-relative, '/'-separated,
    /// lowercase): they do not count towards the mass-removal guard.
    pub expected_removed: std::collections::HashSet<String>,
    /// Write album artwork (ArtworkDB + .ithmb files).
    pub artwork: bool,
    /// Library album folders to take covers from, by root-relative track
    /// path (lowercase), for tracks stored under short names.
    pub cover_dirs: HashMap<String, PathBuf>,
    /// Show plays counted elsewhere (ListenBrainz): each track's play count is
    /// the larger of the device's own and the remote one. Off ignores the
    /// stored remote figures (they are kept).
    pub remote_plays: bool,
    /// Where to refresh remote plays from; None keeps the stored figures.
    pub plays_source: Option<remote::PlaysSource>,
    /// On-The-Go as a like button: its tracks are rated 5 stars and the
    /// On-The-Go lists are cleared. Off keeps On-The-Go, pointed at the new track order.
    pub otg_likes: bool,
    /// The podcast episodes this app put on the iPod.
    pub episodes: Vec<build::Episode>,
    /// On an iPod without a Podcasts menu, list the podcasts iTunes put there
    /// by show too, as this app's are.
    pub all_podcasts_by_show: bool,
    /// List artists by album artist: a track with an album artist shows under
    /// it, and its own artist credit moves into the title ('feat. X').
    pub album_artists: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            folders: vec!["Music".into()],
            firmware: Firmware::Stock,
            guid: None,
            dry_run: false,
            allow_mass_removal: false,
            expected_removed: std::collections::HashSet::new(),
            artwork: true,
            cover_dirs: HashMap::new(),
            remote_plays: false,
            plays_source: None,
            otg_likes: false,
            episodes: Vec::new(),
            all_podcasts_by_show: false,
            album_artists: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub logs: Vec<String>,
    /// The new iTunesDB was written (or, on a dry run, built and verified).
    pub ok: bool,
    pub tracks: usize,
    pub added: usize,
    pub moved: usize,
    pub updated: usize,
    pub removed: usize,
    pub merged_plays: usize,
    /// Tracks whose play count comes from ListenBrainz.
    pub remote_tracks: usize,
    /// Plays from `Play Counts` added to the scrobble log.
    pub queued_scrobbles: usize,
    /// Refused because too many known tracks vanished.
    pub mass_removal_blocked: bool,
}

impl Outcome {
    pub(super) fn log(&mut self, m: impl Into<String>) {
        self.logs.push(m.into());
    }
}

const REMOTE_SEEN_META: &str = "remote_newest_listen";
/// Unix time of the last iTunesDB this tool wrote.
pub(super) const LAST_WRITE_META: &str = "last_db_write";

/// How an iPod wants its iTunesDB signed.
enum Seal {
    /// With hash58, for this FireWire GUID.
    Hash58([u8; 8]),
    /// Not at all: its software is older than the signature. What iTunes put
    /// in the fields stays there.
    None,
}

impl Seal {
    /// Err: why the iTunesDB `current` can't be replaced.
    fn of(root: &Path, guid: Option<String>, current: &[u8]) -> Result<Self, String> {
        if device::is_early(root) {
            return Ok(Self::None);
        }
        let Some(guid) = guid.or_else(|| device::detect_guid(root)) else {
            return Err("Could not find the iPod's FireWire GUID (iPod_Control/Device/SysInfo). Set ipod_guid in sync.json (16 hex digits, the iPod's USB serial).".into());
        };
        let fwid = hash58::parse_guid(&guid).map_err(|e| e.to_string())?;
        if !hash58::verify(current, &fwid) {
            return Err(format!(
                "The iTunesDB on the iPod is not signed for GUID {guid}; refusing to continue."
            ));
        }
        Ok(Self::Hash58(fwid))
    }

    /// The bytes of `db`, signed, once they are known to read back the same.
    fn sign(&self, mut db: ITunesDb) -> Result<Vec<u8>, String> {
        let bytes = db.to_bytes();
        let (signed, sealed) = match self {
            Self::Hash58(fwid) => {
                let signed =
                    hash58::sign(&bytes, fwid).map_err(|e| format!("iTunesDB sign: {e}"))?;
                let sealed = hash58::verify(&signed, fwid);
                (signed, sealed)
            }
            Self::None => (bytes, true),
        };
        let round_trip = ITunesDb::from_bytes(&signed).map(|mut db| db.to_bytes() == signed);
        if !matches!(round_trip, Ok(true)) || !sealed {
            return Err(
                "internal error: the new iTunesDB does not round-trip; nothing written".into(),
            );
        }
        Ok(signed)
    }
}

fn saved_guid(cache: &Cache) -> Option<String> {
    let guid = cache.get_meta("guid")?;
    guid.as_str().map(str::to_string)
}

/// Why `sync_db` would refuse this iPod's iTunesDB, to know it before
/// anything is copied. Reads only. None also when there is no iTunesDB.
pub fn refusal(root: &Path, guid: Option<String>) -> Option<String> {
    let current = fs::read(root.join(device::ITUNES_DIR).join("iTunesDB")).ok()?;
    let cache = root.join(CACHE_PATH);
    let guid = guid.or_else(|| {
        // dropped, not closed: closing one saves it to the iPod
        saved_guid(&cache.is_file().then(|| Cache::open(&cache).ok())??)
    });
    Seal::of(root, guid, &current).err()
}

/// Index the music on a mounted iPod and write its iTunesDB.
pub fn sync_db(on: &Target, opts: &Options, progress: ProgressFn) -> Outcome {
    let mut out = Outcome::default();
    match index_and_write(on, opts, &mut out, progress) {
        Ok(()) => out.ok = true,
        Err(why) => out.log(why),
    }
    out
}

/// The steps of `sync_db`, in order. Err: why the iTunesDB was not written.
fn index_and_write(
    on: &Target,
    opts: &Options,
    out: &mut Outcome,
    progress: ProgressFn,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    let mut rng = Rng::from_entropy();
    let (mut run, seal, mut db) = Run::open(on, opts, out)?;
    let early = matches!(seal, Seal::None);
    let mut episodes = run.take_podcasts(&db);

    // 1. what was played, rated and liked on the device since the last sync.
    // On-The-Go lists point at positions in the iTunesDB being replaced.
    let on_the_go = otg::read(&run.itunes, &track_ids(&db));
    if !opts.dry_run {
        run.merge_play_counts(&db, &mut episodes);
        run.apply_queued_ratings(); // after the merge, so Play Counts cannot undo them
        if opts.otg_likes && !on_the_go.is_empty() {
            run.like_on_the_go(&on_the_go);
        }
    }

    // 2. scan the disk and work out what changed
    let files = run.scan_music(&episodes.files, progress);
    let changed = run.read_changed(&files, progress);

    // 3. update the cache, then match plays counted elsewhere (ListenBrainz)
    // now that the tags are current
    run.update_rows(&files, changed, &mut rng)?;
    let remote = if opts.remote_plays {
        remote_plays(on, &run.cache, &run.rows, opts, run.out)
    } else {
        HashMap::new()
    };
    run.out.remote_tracks = remote.values().filter(|v| v.0 > 0).count();

    // 4. build the new iTunesDB
    let (mut tracks, listed) = run.list_songs(&files, &remote);
    let mut playlist_folders = vec![PLAYLISTS.to_string()];
    playlist_folders.extend(opts.folders.iter().cloned());
    let playlists = read_playlists(&run.root, &playlist_folders, &listed.ids, run.out);

    let episodes_added = run.add_new_episodes(&mut episodes, &db, &mut rng);
    let mut podcasts = episodes.podcasts;
    if early {
        let mine = opts.episodes.iter().map(|e| e.path.to_lowercase());
        podcasts.by_show(&mine.collect(), opts.all_podcasts_by_show);
        podcasts.date_by_file(|path| tags::release_time(&run.root.join(path)));
    }
    let last_id = tracks.iter().map(|t| t.id).max().unwrap_or(0);
    podcasts.number_from(last_id.max(999) + 1);

    let artwork_db = if opts.artwork && !early {
        run.add_artwork(&mut tracks, &listed.ids, &mut podcasts, progress)
    } else {
        None
    };

    progress("iPod: building iTunesDB", 0, 0);
    run.out.tracks = apply_tracks(
        &mut db,
        tracks,
        &mut rng,
        playlists.as_deref(),
        &podcasts,
        early,
    )
    .map_err(|e| format!("iTunesDB build: {e}"))?
    .len();
    if early && opts.all_podcasts_by_show {
        for name in podcasts.drop_repeats(&mut db) {
            run.out.log(format!(
                "  playlist \"{name}\" removed: the show's own playlist has the same episodes"
            ));
        }
    }
    let new_db = seal.sign(db)?;

    // 5. report and write
    run.report(&listed, podcasts.mhits.len(), episodes_added);
    if opts.dry_run {
        let _ = run.cache.close(on);
        out.log("Dry run: iTunesDB not written.");
        return Ok(());
    }
    run.write(&new_db, artwork_db.as_deref())?;
    run.clear_merged(&on_the_go, &new_db, &podcasts);
    let db_path = run.db_path();
    let _ = run.cache.close(on);
    out.log(format!(
        "Wrote {} ({:.1} MB, {:.0} s; previous copy: iTunesDB.prev). Eject the iPod before unplugging.",
        db_path.display(),
        new_db.len() as f64 / 1e6,
        started.elapsed().as_secs_f64()
    ));
    Ok(())
}

fn track_ids(db: &ITunesDb) -> Vec<u32> {
    db.tracks().iter().map(|m| m.get_u32(0x10)).collect()
}

/// Music files on the iPod: path -> (size, mtime).
type Files = BTreeMap<String, (u64, i64)>;

/// The podcasts on the iPod. They are carried over, never read as songs.
struct Episodes<'a> {
    podcasts: build::Podcasts,
    /// The ids of all in the old iTunesDB, the ones whose files are gone too.
    old_ids: HashSet<u32>,
    /// Lowercase paths of all, the new ones too.
    files: HashSet<String>,
    /// Not in the iTunesDB yet.
    new: Vec<&'a build::Episode>,
}

/// What `list_songs` made of the files.
#[derive(Default)]
struct Listed {
    /// Path -> track id. A hidden copy of a song has the id of the one listed.
    ids: HashMap<String, u32>,
    /// Extension -> how many the firmware can't play.
    unplayable: BTreeMap<String, usize>,
    /// Path and why.
    unreadable: Vec<(String, String)>,
    too_long: Vec<String>,
    by_album_artist: usize,
    respelled: usize,
}

/// One run of `sync_db`: the iPod, and the songs known on it.
struct Run<'a> {
    on: &'a Target,
    opts: &'a Options,
    root: PathBuf,
    itunes: PathBuf,
    cache: Cache,
    /// The songs in the cache, by path. A change goes to both.
    rows: BTreeMap<String, Row>,
    out: &'a mut Outcome,
}

impl<'a> Run<'a> {
    /// Reads the iPod's cache and iTunesDB, and refuses one that can't be
    /// replaced.
    fn open(
        on: &'a Target,
        opts: &'a Options,
        out: &'a mut Outcome,
    ) -> Result<(Self, Seal, ITunesDb), String> {
        let root = on.root();
        let itunes = root.join(device::ITUNES_DIR);
        let db_path = itunes.join("iTunesDB");
        if !db_path.is_file() {
            return Err(format!(
                "{} not found: restore or set up the iPod once in Finder/iTunes, then sync again.",
                db_path.display()
            ));
        }
        // The tag cache is always kept (it only speeds up later runs); a dry run
        // never touches the iTunesDB or the device's Play Counts.
        let cache_error = |e| format!("iPod cache: {e}");
        let cache = Cache::open(&root.join(CACHE_PATH)).map_err(cache_error)?;
        let current = fs::read(&db_path).map_err(|e| format!("read {}: {e}", db_path.display()))?;
        let guid = opts.guid.clone().or_else(|| saved_guid(&cache));
        let seal = Seal::of(&root, guid, &current)?;
        if let Seal::Hash58(fwid) = &seal {
            let _ = cache.set_meta("guid", serde_json::json!(hex::encode_upper(fwid)));
        }
        let db = ITunesDb::from_bytes(&current).map_err(|e| format!("iTunesDB: {e}"))?;
        let rows = cache.rows().map_err(cache_error)?;
        let run = Self {
            on,
            opts,
            root,
            itunes,
            cache,
            rows,
            out,
        };
        Ok((run, seal, db))
    }

    fn db_path(&self) -> PathBuf {
        self.itunes.join("iTunesDB")
    }

    /// Where the iPod counts plays since the iTunesDB was written.
    fn play_counts(&self) -> PathBuf {
        self.itunes.join("Play Counts")
    }

    fn paths_by_id(&self) -> HashMap<u32, String> {
        let rows = self.rows.values();
        rows.map(|r| (r.id, r.path.clone())).collect()
    }

    /// The podcasts in `db` and the new ones, which stop being songs.
    fn take_podcasts(&mut self, db: &ITunesDb) -> Episodes<'a> {
        let mut podcasts = build::Podcasts::of(db);
        let old_ids = podcasts.mhits.iter().map(|m| m.get_u32(0x10)).collect();
        podcasts
            .mhits
            .retain(|m| self.root.join(build::location_of(m)).is_file());
        let mut files: HashSet<String> = podcasts
            .mhits
            .iter()
            .map(|m| build::location_of(m).to_lowercase())
            .collect();
        let new = self
            .opts
            .episodes
            .iter()
            .filter(|e| self.root.join(&e.path).is_file())
            .filter(|e| files.insert(e.path.to_lowercase()))
            .collect();
        if !files.is_empty() {
            self.rows.retain(|p, _| {
                let song = !files.contains(&p.to_lowercase());
                if !song {
                    let _ = self.cache.delete(p);
                }
                song
            });
        }
        Episodes {
            podcasts,
            old_ids,
            files,
            new,
        }
    }

    /// Adds the plays, skips and ratings recorded on the device since `db` was
    /// written.
    fn merge_play_counts(&mut self, db: &ITunesDb, episodes: &mut Episodes) {
        let path = self.play_counts();
        if !path.exists() {
            return;
        }
        let entries = fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|b| playcounts::parse(&b));
        let entries = match entries {
            Ok(entries) => entries,
            Err(e) => {
                self.out
                    .log(format!("Play Counts unreadable, ignored: {e}"));
                return;
            }
        };
        let ids = track_ids(db);
        if entries.len() != ids.len() {
            self.out.log(format!(
                "Play Counts has {} entries but the iTunesDB has {} tracks; ignoring it",
                entries.len(),
                ids.len()
            ));
            return;
        }
        let by_id = self.paths_by_id();
        let mut device_plays: Vec<(Row, u32, i64)> = Vec::new();
        for (pc, id) in entries.iter().zip(ids) {
            // one just removed is no song either
            if episodes.podcasts.played(id, pc) || episodes.old_ids.contains(&id) {
                continue;
            }
            let Some(row) = by_id.get(&id).and_then(|p| self.rows.get_mut(p)) else {
                continue;
            };
            if pc.plays > 0 {
                device_plays.push((row.clone(), pc.plays, pc.last_played));
            }
            if pc.plays > 0 || pc.skips > 0 || pc.rating.is_some_and(|r| r != row.rating) {
                self.out.merged_plays += 1;
            }
            row.playcount += pc.plays;
            row.skipcount += pc.skips;
            row.last_played = row.last_played.max(pc.last_played);
            row.last_skipped = row.last_skipped.max(pc.last_skipped);
            if let Some(r) = pc.rating {
                row.rating = r;
            }
            if pc.bookmark_ms != 0 {
                row.bookmark = pc.bookmark_ms;
            } else if pc.plays > 0 {
                row.bookmark = 0;
            }
            let _ = self.cache.put(row);
        }
        if self.opts.remote_plays {
            queue_device_scrobbles(&self.root, &self.cache, &device_plays, self.out);
        }
    }

    /// Ratings the likes sync queued.
    fn apply_queued_ratings(&mut self) {
        match ratings::apply_intents(&self.cache, &mut self.rows) {
            Ok(0) => {}
            Ok(n) => self.out.log(format!("Likes: {n} star rating(s) updated")),
            Err(e) => self
                .out
                .log(format!("Likes: queued ratings not applied: {e}")),
        }
    }

    /// Rates the tracks on the On-The-Go lists 5 stars.
    fn like_on_the_go(&mut self, lists: &[otg::OtgFile]) {
        let by_id = self.paths_by_id();
        let mut rated = 0;
        for id in lists.iter().flat_map(|f| f.ids()) {
            let Some(row) = by_id.get(&id).and_then(|p| self.rows.get_mut(p)) else {
                continue;
            };
            if row.rating < ratings::LIKED {
                row.rating = ratings::LIKED;
                let _ = self.cache.put(row);
                rated += 1;
            }
        }
        self.out.log(format!(
            "On-The-Go: {rated} track(s) rated 5 stars (liked); On-The-Go will be cleared"
        ));
    }

    /// The music files on the iPod. Songs whose whole folder moved are found
    /// again here.
    fn scan_music(&mut self, podcasts: &HashSet<String>, progress: ProgressFn) -> Files {
        progress("iPod: scanning", 0, 0);
        let mut files = scan(&self.root, &self.opts.folders);
        files.retain(|p, _| !podcasts.contains(&p.to_lowercase()));
        self.out.moved += relocate_rows(&mut self.rows, &files, &self.opts.folders, &self.cache);
        files
    }

    /// The new and changed files, and their tags or why they can't be read.
    fn read_changed(
        &mut self,
        files: &Files,
        progress: ProgressFn,
    ) -> Vec<(String, Result<tags::TagInfo, String>)> {
        let todo: Vec<&String> = files
            .iter()
            .filter(|(p, (s, m))| self.rows.get(*p).is_none_or(|r| !unchanged(r, *s, *m)))
            .map(|(p, _)| p)
            .collect();
        self.out.log(format!(
            "iPod: {} files, {} new or changed",
            files.len(),
            todo.len()
        ));
        let total = todo.len() as u64;
        let read = |(n, p): (usize, &String)| {
            progress(&format!("iPod: reading tags {p}"), n as u64, total);
            let tags = tags::read(&self.root.join(p)).map_err(|e| e.to_string());
            (p.clone(), tags)
        };
        todo.into_iter().enumerate().map(read).collect()
    }

    /// Brings the cache in line with the disk: changed files keep their
    /// identity; vanished files may have moved.
    fn update_rows(
        &mut self,
        files: &Files,
        changed: Vec<(String, Result<tags::TagInfo, String>)>,
        rng: &mut Rng,
    ) -> Result<(), String> {
        let mut gone = self.gone(files)?;
        let mut moved_from: HashMap<ContentKey, String> = gone
            .values()
            .filter(|r| r.tags.is_some())
            .map(|r| (r.content_key(), r.path.clone()))
            .collect();
        let mut next_id = self.next_id();
        for (path, read) in changed {
            let (size, mtime) = files[&path];
            let (tags, error) = match read {
                Ok(tags) => (Some(tags), None),
                Err(e) => (None, Some(e)),
            };
            let mut row = if let Some(old) = self.rows.remove(&path) {
                self.out.updated += 1;
                old
            } else if let Some(old) = tags
                .as_ref()
                .and_then(|tags| {
                    let probe = Row {
                        size,
                        tags: Some(tags.clone()),
                        ..Default::default()
                    };
                    moved_from.remove(&probe.content_key())
                })
                .and_then(|from| gone.remove(&from))
            {
                let _ = self.cache.delete(&old.path);
                self.rows.remove(&old.path);
                self.out.moved += 1;
                old
            } else {
                self.out.added += 1;
                next_id += 1;
                Row {
                    id: next_id - 1,
                    dbid: rng.id63(),
                    added: clock::secs(),
                    ..Default::default()
                }
            };
            row.path = path.clone();
            row.size = size;
            row.mtime = mtime;
            row.tags = tags;
            row.error = error;
            let _ = self.cache.put(&row);
            self.rows.insert(path, row);
        }
        for path in gone.keys() {
            self.rows.remove(path);
            let _ = self.cache.delete(path);
            self.out.removed += 1;
        }
        let _ = self.cache.set_meta("next_id", serde_json::json!(next_id));
        let _ = self.cache.commit(self.on);
        Ok(())
    }

    /// Known songs with no file. A drive that vanishes or remounts mid-scan
    /// looks like mass deletion; never act on that without being told to. Files
    /// the sync removed on purpose (a narrower selection) are expected.
    fn gone(&mut self, files: &Files) -> Result<BTreeMap<String, Row>, String> {
        let gone: BTreeMap<String, Row> = self
            .rows
            .iter()
            .filter(|(p, _)| !files.contains_key(*p))
            .map(|(p, r)| (p.clone(), r.clone()))
            .collect();
        let expected = &self.opts.expected_removed;
        let unexpected = gone
            .keys()
            .filter(|p| !expected.contains(&p.replace('\\', "/").to_lowercase()))
            .count();
        let known = self.rows.len();
        if unexpected > 200usize.max(known / 10) && !self.opts.allow_mass_removal {
            self.out.mass_removal_blocked = true;
            let _ = self.cache.commit(self.on);
            return Err(format!(
                "{unexpected} of {known} known iPod tracks are missing; refusing to remove them (was the iPod unplugged?)."
            ));
        }
        Ok(gone)
    }

    /// A track id no song has had.
    fn next_id(&self) -> u32 {
        let saved = self.cache.get_meta("next_id").and_then(|v| v.as_u64());
        let highest = self.rows.values().map(|r| r.id).max().unwrap_or(0);
        highest.max((saved.unwrap_or(1000) as u32).saturating_sub(1)) + 1
    }

    /// The tracks to list, with the plays counted elsewhere (`remote`).
    fn list_songs(
        &mut self,
        files: &Files,
        remote: &HashMap<u32, (u32, i64)>,
    ) -> (Vec<Track>, Listed) {
        let mut tracks: Vec<Track> = Vec::new();
        let mut listed = Listed::default();
        let keep = self.copies_to_keep(files);
        let mut hidden: Vec<(&String, &String)> = Vec::new();
        for p in files.keys() {
            let r = &self.rows[p];
            if let Some((_, kept)) = r
                .tags
                .as_ref()
                .and_then(same_song_key)
                .and_then(|k| keep.get(&k))
            {
                if *kept != p && fits(kept) {
                    hidden.push((p, kept));
                    continue;
                }
            }
            let Some(tg) = &r.tags else {
                let why = r.error.clone().unwrap_or_default();
                listed.unreadable.push((p.clone(), why));
                continue;
            };
            let ext = tags::ext_of(p);
            if !tags::playable(&ext, tg, self.opts.firmware) {
                *listed.unplayable.entry(ext).or_default() += 1;
                continue;
            }
            if !fits(p) {
                listed.too_long.push(p.clone());
                continue;
            }
            listed.ids.insert(p.clone(), r.id);
            let elsewhere = remote.get(&r.id).copied().unwrap_or_default();
            tracks.push(self.track(r, tg, elsewhere));
        }
        for (p, kept) in &hidden {
            if let Some(id) = listed.ids.get(*kept).copied() {
                listed.ids.insert(p.to_string(), id);
            }
        }
        if !hidden.is_empty() {
            self.out.log(format!(
                "  {} duplicate track(s) hidden: same song stored twice",
                hidden.len()
            ));
        }
        if self.opts.album_artists {
            listed.by_album_artist = artists_by_album_artist(&mut tracks);
        }
        listed.respelled = unify_spellings(&mut tracks);
        (tracks, listed)
    }

    /// The same song under two names (copied by two tools) is listed once: the
    /// copy with the oldest track id; playlists naming the other still find it.
    /// Song -> the id and path of that copy.
    fn copies_to_keep<'f>(&self, files: &'f Files) -> HashMap<String, (u32, &'f String)> {
        let mut keep: HashMap<String, (u32, &String)> = HashMap::new();
        for p in files.keys() {
            let r = &self.rows[p];
            if let Some(key) = r
                .tags
                .as_ref()
                .filter(|tg| tags::playable(&tags::ext_of(p), tg, self.opts.firmware))
                .and_then(same_song_key)
            {
                let e = keep.entry(key).or_insert((r.id, p));
                if r.id < e.0 {
                    *e = (r.id, p);
                }
            }
        }
        keep
    }

    fn track(&self, r: &Row, tg: &tags::TagInfo, (plays, last_played): (u32, i64)) -> Track {
        let mut t = track_from_tags(&r.path, tg, r.size, r.mtime);
        t.id = r.id;
        t.dbid = r.dbid;
        t.added = r.added;
        t.playcount = r.playcount.max(plays);
        t.skipcount = r.skipcount;
        t.rating = r.rating;
        t.last_played = r.last_played.max(last_played);
        t.last_skipped = r.last_skipped;
        t.bookmark_ms = r.bookmark;
        if matches!(self.opts.firmware, Firmware::Stock | Firmware::Rockbox) {
            t.stream_rate = 0;
            t.stream_channels = 0;
        }
        t
    }

    /// Adds the new episodes to the podcasts in `db`. Returns how many.
    fn add_new_episodes(&mut self, episodes: &mut Episodes, db: &ITunesDb, rng: &mut Rng) -> usize {
        let id_0x24 = db.root.header.get(0x24..0x2C).unwrap_or(&[0; 8]);
        let firmware = self.opts.firmware;
        let mut added = 0;
        for e in &episodes.new {
            let file = self.root.join(&e.path);
            let read = tags::read(&file).and_then(|t| Ok((t, fs::metadata(&file)?)));
            match read {
                Ok((t, _)) if !tags::playable(&tags::ext_of(&e.path), &t, firmware) => {
                    self.out.log(format!(
                        "  podcast left out, {} can't play it: {}",
                        firmware.label(),
                        e.title
                    ));
                }
                Ok((t, md)) => {
                    let mut track = e.track(&t, md.len(), clock::modified(&md).as_secs() as i64);
                    track.dbid = rng.id63();
                    track.added = clock::secs();
                    episodes.podcasts.add(&track, id_0x24);
                    added += 1;
                }
                Err(err) => self.out.log(format!(
                    "  podcast left out, unreadable: {}: {err}",
                    e.title
                )),
            }
        }
        added
    }

    /// Links tracks and podcasts to their covers. The .ithmb data is appended
    /// (and synced) here; the ArtworkDB returned is to be written just before
    /// the iTunesDB, so a link never points at a missing image.
    fn add_artwork(
        &mut self,
        tracks: &mut [Track],
        ids: &HashMap<String, u32>,
        podcasts: &mut build::Podcasts,
        progress: ProgressFn,
    ) -> Option<Vec<u8>> {
        let mut covered = self.songs_to_cover(tracks, ids);
        covered.extend(self.podcasts_to_cover(podcasts));
        let write = !self.opts.dry_run;
        let art = artwork_write::build(&self.root, &covered, self.cache.conn(), write, progress);
        let artwork_db = match art {
            Ok(art) => {
                for t in tracks.iter_mut() {
                    if let Some((id, size)) = art.links.get(&t.id) {
                        t.art_id = *id;
                        t.art_size = *size;
                    }
                }
                for m in &mut podcasts.mhits {
                    let link = art.links.get(&m.get_u32(0x10)).copied();
                    build::Podcasts::set_art(m, link);
                }
                self.out.logs.extend(art.logs);
                for d in art.without_art.iter().take(20) {
                    self.out.log(format!("    no art: {d}"));
                }
                if art.without_art.len() > 20 {
                    self.out.log(format!(
                        "    ... and {} more albums without art",
                        art.without_art.len() - 20
                    ));
                }
                art.artwork_db
            }
            Err(e) => {
                self.out.log(format!("  artwork skipped: {e}"));
                None
            }
        };
        let _ = self.cache.commit(self.on);
        artwork_db
    }

    fn songs_to_cover(
        &self,
        tracks: &[Track],
        ids: &HashMap<String, u32>,
    ) -> Vec<artwork_write::ArtTrack> {
        let dbids: HashMap<u32, u64> = tracks.iter().map(|t| (t.id, t.dbid)).collect();
        let cover = |(p, id): (&String, &u32)| {
            let row = self.rows.get(p).filter(|r| r.id == *id)?;
            let mut a = artwork_write::ArtTrack::new(*id, *dbids.get(id)?, p);
            let inner = self
                .opts
                .folders
                .iter()
                .find_map(|f| p.strip_prefix(&format!("{f}/")));
            if inner.is_some_and(is_short_layout) {
                // many albums share an Fnn folder: group by album tags
                if let Some(tg) = &row.tags {
                    let artist = if tg.album_artist.is_empty() {
                        &tg.artist
                    } else {
                        &tg.album_artist
                    };
                    a.group = format!(
                        "album:{}|{}",
                        artist.to_lowercase(),
                        tg.album.to_lowercase()
                    );
                }
                a.cover_dir = self.opts.cover_dirs.get(&p.to_lowercase()).cloned();
            }
            Some(a)
        };
        ids.iter().filter_map(cover).collect()
    }

    fn podcasts_to_cover(&self, podcasts: &build::Podcasts) -> Vec<artwork_write::ArtTrack> {
        let covers: HashMap<String, &PathBuf> = self
            .opts
            .episodes
            .iter()
            .filter_map(|e| Some((e.show.to_lowercase(), e.cover_dir.as_ref()?)))
            .collect();
        let cover = |m: &Chunk| {
            let dbid = u64::from(m.get_u32(0x74)) << 32 | u64::from(m.get_u32(0x70));
            let path = build::location_of(m);
            let mut a = artwork_write::ArtTrack::new(m.get_u32(0x10), dbid, &path);
            let show = build::Podcasts::show_of(m).to_lowercase();
            a.cover_dir = covers.get(&show).map(|dir| dir.to_path_buf());
            a.group = format!("podcast:{show}");
            a
        };
        podcasts.mhits.iter().map(cover).collect()
    }

    fn report(&mut self, listed: &Listed, episodes: usize, episodes_added: usize) {
        let firmware = self.opts.firmware;
        let out = &mut *self.out;
        out.log(format!(
            "iPod database: {} tracks (added {}, moved {}, re-read {}, removed {}; play stats merged for {})",
            out.tracks, out.added, out.moved, out.updated, out.removed, out.merged_plays
        ));
        if episodes > 0 {
            out.log(format!(
                "  {episodes} podcast episode(s), {episodes_added} new"
            ));
        }
        if listed.by_album_artist > 0 {
            out.log(format!(
                "  {} tracks listed under their album artist (credit moved into the title)",
                listed.by_album_artist
            ));
        }
        if listed.respelled > 0 {
            out.log(format!(
                "  {} tracks use another spelling of their artist, album or genre (names that differ only in case)",
                listed.respelled
            ));
        }
        if !listed.unplayable.is_empty() {
            let list: Vec<String> = listed
                .unplayable
                .iter()
                .map(|(e, n)| format!("{n} {e}"))
                .collect();
            out.log(format!(
                "  not playable on {} firmware, left out of the iPod menus (Rockbox still plays them): {}",
                firmware.name(),
                list.join(", ")
            ));
        }
        for (p, e) in listed.unreadable.iter().take(20) {
            out.log(format!("  unreadable: {p}: {e}"));
        }
        if listed.unreadable.len() > 20 {
            out.log(format!(
                "  ... and {} more unreadable files",
                listed.unreadable.len() - 20
            ));
        }
        for p in &listed.too_long {
            out.log(format!("  path too long for the iPod, left out: {p}"));
        }
    }

    /// Writes the ArtworkDB and the iTunesDB, keeping copies of the old one.
    fn write(&self, new_db: &[u8], artwork_db: Option<&[u8]>) -> Result<(), String> {
        if !self.itunes.is_dir() {
            return Err(format!(
                "{} is no longer mounted; nothing written",
                self.root.display()
            ));
        }
        let db_path = self.db_path();
        let bak = self.itunes.join("iTunesDB.bak");
        if !bak.exists() {
            fs::copy(&db_path, &bak).map_err(|e| format!("backup {}: {e}", bak.display()))?;
        }
        fs::copy(&db_path, self.itunes.join("iTunesDB.prev"))
            .map_err(|e| format!("backup iTunesDB.prev: {e}"))?;
        if let Some(art) = artwork_db {
            artwork_write::write_artwork_db(&self.root, art)
                .map_err(|e| format!("write ArtworkDB: {e}"))?;
        }
        atomic::write(&db_path, new_db).map_err(|e| format!("write {}: {e}", db_path.display()))
    }

    /// Once the iTunesDB is written: clears what was merged into it, and points
    /// the On-The-Go lists that stay at the new track order.
    fn clear_merged(
        &mut self,
        on_the_go: &[otg::OtgFile],
        new_db: &[u8],
        podcasts: &build::Podcasts,
    ) {
        let play_counts = self.play_counts();
        if play_counts.exists() {
            let _ = fs::remove_file(play_counts); // the device starts a fresh one
        }
        if self.opts.otg_likes {
            for f in on_the_go {
                let _ = fs::remove_file(&f.path);
            }
        } else if !on_the_go.is_empty() {
            let new_ids = ITunesDb::from_bytes(new_db)
                .map(|db| track_ids(&db))
                .unwrap_or_default();
            for f in on_the_go {
                let list = f.remapped(&new_ids, |id| podcasts.id_now(id));
                if let Err(e) = atomic::write(&f.path, &list) {
                    self.out.log(format!(
                        "On-The-Go: could not update {}: {e}",
                        f.path.display()
                    ));
                }
            }
        }
        // the next Play Counts only holds plays after this write
        let _ = self
            .cache
            .set_meta(LAST_WRITE_META, serde_json::json!(clock::secs()));
        let _ = fs::remove_file(self.root.join(scrobble::SENT_LOG));
    }
}

/// Queue `Play Counts` plays as scrobbles for tracks ListenBrainz has plays of
/// (any stored remote figure), minus plays a scrobble log already holds.
fn queue_device_scrobbles(
    root: &Path,
    cache: &Cache,
    plays: &[(Row, u32, i64)],
    out: &mut Outcome,
) {
    let Ok(known) = cache.remote_plays() else {
        return;
    };
    let plays: Vec<scrobble::DevicePlay> = plays
        .iter()
        .filter(|(r, _, _)| known.contains_key(&r.id))
        .map(|(row, plays, last_played)| scrobble::DevicePlay {
            row,
            plays: *plays,
            last_played: *last_played,
        })
        .collect();
    if plays.is_empty() {
        return;
    }
    let since = cache
        .get_meta(LAST_WRITE_META)
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let q = scrobble::queue(&plays, &scrobble::read_logs(root), since);
    if let Err(e) = scrobble::append(&root.join(scrobble::LOG), scrobble::LOG_HEADER, &q.entries) {
        out.log(format!(
            "Play Counts: could not add plays to {}: {e}",
            scrobble::LOG
        ));
        return;
    }
    out.queued_scrobbles = q.entries.len();
    if !q.entries.is_empty() || q.dropped > 0 {
        let mut line = format!(
            "Play Counts: {} plays queued as scrobbles ({} with estimated times; {} already logged)",
            q.entries.len(),
            q.approximate,
            q.already_logged
        );
        if q.dropped > 0 {
            line.push_str(&format!(
                "; {} left out (no room before the last sync)",
                q.dropped
            ));
        }
        out.log(line);
    }
}

/// Refresh the stored remote plays from `opts.plays_source` (not on a dry run)
/// and return them by track id. A failed fetch keeps the stored figures.
fn remote_plays(
    on: &Target,
    cache: &Cache,
    rows: &BTreeMap<String, Row>,
    opts: &Options,
    out: &mut Outcome,
) -> HashMap<u32, (u32, i64)> {
    let stored = match cache.remote_plays() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("ListenBrainz play counts: cache unreadable ({e})"));
            return HashMap::new();
        }
    };
    let Some(source) = opts.plays_source.as_ref().filter(|_| !opts.dry_run) else {
        return stored;
    };
    let since = cache
        .get_meta(REMOTE_SEEN_META)
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let fetched = match source.fetch(since) {
        Ok(f) => f,
        Err(e) => {
            out.log(format!("ListenBrainz play counts not updated: {e}"));
            return stored;
        }
    };
    let (fresh, report) = remote::match_plays(rows.values(), &fetched, &stored);
    let newest = fetched
        .recent
        .iter()
        .map(|l| l.last_played)
        .max()
        .unwrap_or(0)
        .max(since);
    if cache.set_remote_plays(&fresh).is_err() {
        out.log("ListenBrainz play counts: could not save them in the iPod cache");
    }
    let _ = cache.set_meta(REMOTE_SEEN_META, serde_json::json!(newest));
    let _ = cache.commit(on);
    if fetched.counts.is_empty() {
        out.log(
            "ListenBrainz play counts: no stats yet (ListenBrainz computes them about once a day)",
        );
    } else {
        out.log(format!(
            "ListenBrainz play counts: {} of {} top recordings matched {} iPod tracks",
            report.matched,
            fetched.counts.len(),
            report.tracks
        ));
    }
    fresh
}
