//! Indexes the music on an iPod and writes its iTunesDB.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::build::{self, apply_tracks, track_from_tags, Rng, Track};
use super::cache::{Cache, ContentKey, Row};
use super::chunk::ITunesDb;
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
    fn fail(mut self, m: impl Into<String>) -> Self {
        self.log(m);
        self.ok = false;
        self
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
    let root = &on.root();
    let mut out = Outcome::default();
    let t0 = std::time::Instant::now();
    let itunes = root.join(device::ITUNES_DIR);
    let db_path = itunes.join("iTunesDB");
    if !db_path.is_file() {
        return out.fail(format!(
            "{} not found: restore or set up the iPod once in Finder/iTunes, then sync again.",
            db_path.display()
        ));
    }
    // The tag cache is always kept (it only speeds up later runs); a dry run
    // never touches the iTunesDB or the device's Play Counts.
    let cache = match Cache::open(&root.join(CACHE_PATH)) {
        Ok(c) => c,
        Err(e) => return out.fail(format!("iPod cache: {e}")),
    };
    let current = match fs::read(&db_path) {
        Ok(b) => b,
        Err(e) => return out.fail(format!("read {}: {e}", db_path.display())),
    };
    let guid = opts.guid.clone().or_else(|| saved_guid(&cache));
    let seal = match Seal::of(root, guid, &current) {
        Ok(seal) => seal,
        Err(why) => return out.fail(why),
    };
    if let Seal::Hash58(fwid) = &seal {
        let guid = hex::encode_upper(fwid);
        let _ = cache.set_meta("guid", serde_json::json!(guid));
    }
    let early = matches!(seal, Seal::None);
    let mut template = match ITunesDb::from_bytes(&current) {
        Ok(db) => db,
        Err(e) => return out.fail(format!("iTunesDB: {e}")),
    };
    let mut rows = match cache.rows() {
        Ok(r) => r,
        Err(e) => return out.fail(format!("iPod cache: {e}")),
    };

    // podcasts are carried over, never read as songs
    let mut podcasts = build::Podcasts::of(&template);
    let podcast_ids: HashSet<u32> = podcasts.mhits.iter().map(|m| m.get_u32(0x10)).collect();
    podcasts
        .mhits
        .retain(|m| root.join(build::location_of(m)).is_file());
    let mut podcast_files: HashSet<String> = podcasts
        .mhits
        .iter()
        .map(|m| build::location_of(m).to_lowercase())
        .collect();
    let new_episodes: Vec<&build::Episode> = opts
        .episodes
        .iter()
        .filter(|e| root.join(&e.path).is_file())
        .filter(|e| podcast_files.insert(e.path.to_lowercase()))
        .collect();
    if !podcast_files.is_empty() {
        let known: Vec<String> = rows
            .keys()
            .filter(|p| podcast_files.contains(&p.to_lowercase()))
            .cloned()
            .collect();
        for p in known {
            rows.remove(&p);
            let _ = cache.delete(&p);
        }
    }

    // 1. merge plays/skips/ratings recorded on the device since the last sync
    let pc_path = itunes.join("Play Counts");
    if pc_path.exists() && !opts.dry_run {
        let entries = fs::read(&pc_path)
            .map_err(anyhow::Error::from)
            .and_then(|b| playcounts::parse(&b));
        match entries {
            Err(e) => out.log(format!("Play Counts unreadable, ignored: {e}")),
            Ok(entries) => {
                let mhits = template.tracks();
                if entries.len() != mhits.len() {
                    out.log(format!(
                        "Play Counts has {} entries but the iTunesDB has {} tracks; ignoring it",
                        entries.len(),
                        mhits.len()
                    ));
                } else {
                    let ids: Vec<u32> = mhits.iter().map(|m| m.get_u32(0x10)).collect();
                    let by_id: HashMap<u32, String> =
                        rows.values().map(|r| (r.id, r.path.clone())).collect();
                    let mut device_plays: Vec<(Row, u32, i64)> = Vec::new();
                    for (pc, id) in entries.iter().zip(ids) {
                        // one just removed is no song either
                        if podcasts.played(id, pc) || podcast_ids.contains(&id) {
                            continue;
                        }
                        let Some(row) = by_id.get(&id).and_then(|p| rows.get_mut(p)) else {
                            continue;
                        };
                        if pc.plays > 0 {
                            device_plays.push((row.clone(), pc.plays, pc.last_played));
                        }
                        if pc.plays > 0
                            || pc.skips > 0
                            || pc.rating.is_some_and(|r| r != row.rating)
                        {
                            out.merged_plays += 1;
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
                        let _ = cache.put(row);
                    }
                    if opts.remote_plays {
                        queue_device_scrobbles(root, &cache, &device_plays, &mut out);
                    }
                }
            }
        }
    }

    // 1b. ratings the likes sync queued; after the merge, so Play Counts cannot undo them
    if !opts.dry_run {
        match ratings::apply_intents(&cache, &mut rows) {
            Ok(0) => {}
            Ok(n) => out.log(format!("Likes: {n} star rating(s) updated")),
            Err(e) => out.log(format!("Likes: queued ratings not applied: {e}")),
        }
    }

    // 1c. On-The-Go lists point at positions in the iTunesDB being replaced
    let old_ids: Vec<u32> = template.tracks().iter().map(|m| m.get_u32(0x10)).collect();
    let otg_files = otg::read(&itunes, &old_ids);
    if opts.otg_likes && !opts.dry_run && !otg_files.is_empty() {
        let by_id: HashMap<u32, String> = rows.values().map(|r| (r.id, r.path.clone())).collect();
        let mut rated = 0;
        for id in otg_files.iter().flat_map(|f| f.ids()) {
            let Some(row) = by_id.get(&id).and_then(|p| rows.get_mut(p)) else {
                continue;
            };
            if row.rating < ratings::LIKED {
                row.rating = ratings::LIKED;
                let _ = cache.put(row);
                rated += 1;
            }
        }
        out.log(format!(
            "On-The-Go: {rated} track(s) rated 5 stars (liked); On-The-Go will be cleared"
        ));
    }

    // 2. scan the disk and work out what changed
    progress("iPod: scanning", 0, 0);
    let mut found = scan(root, &opts.folders);
    found.retain(|p, _| !podcast_files.contains(&p.to_lowercase()));
    out.moved += relocate_rows(&mut rows, &found, &opts.folders, &cache);
    let todo: Vec<String> = found
        .iter()
        .filter(|(p, (s, m))| rows.get(*p).is_none_or(|r| !unchanged(r, *s, *m)))
        .map(|(p, _)| p.clone())
        .collect();
    out.log(format!(
        "iPod: {} files, {} new or changed",
        found.len(),
        todo.len()
    ));
    let mut results: HashMap<String, (Option<tags::TagInfo>, Option<String>)> = HashMap::new();
    for (n, p) in todo.iter().enumerate() {
        progress(
            &format!("iPod: reading tags {p}"),
            n as u64,
            todo.len() as u64,
        );
        let r = match tags::read(&root.join(p)) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e.to_string())),
        };
        results.insert(p.clone(), r);
    }

    // 3. update the cache: changed files keep their identity; vanished files may have moved
    let mut gone: BTreeMap<String, Row> = rows
        .iter()
        .filter(|(p, _)| !found.contains_key(*p))
        .map(|(p, r)| (p.clone(), r.clone()))
        .collect();
    // A drive that vanishes or remounts mid-scan looks like mass deletion; never
    // act on that without being told to.
    // Files the sync removed on purpose (a narrower selection) are expected.
    let unexpected = gone
        .keys()
        .filter(|p| {
            !opts
                .expected_removed
                .contains(&p.replace('\\', "/").to_lowercase())
        })
        .count();
    if unexpected > 200usize.max(rows.len() / 10) && !opts.allow_mass_removal {
        out.mass_removal_blocked = true;
        let _ = cache.close(on);
        return out.fail(format!(
            "{} of {} known iPod tracks are missing; refusing to remove them (was the iPod unplugged?).",
            unexpected,
            rows.len()
        ));
    }
    let mut moved_from: HashMap<ContentKey, String> = gone
        .values()
        .filter(|r| r.tags.is_some())
        .map(|r| (r.content_key(), r.path.clone()))
        .collect();
    let meta_next = cache
        .get_meta("next_id")
        .and_then(|v| v.as_u64())
        .unwrap_or(1000) as u32;
    let mut next_id = rows
        .values()
        .map(|r| r.id)
        .max()
        .unwrap_or(0)
        .max(meta_next.saturating_sub(1))
        + 1;
    let mut rng = Rng::from_entropy();
    for p in &todo {
        let (size, mtime) = found[p];
        let (t, err) = results.remove(p).unwrap_or((None, None));
        let mut row = match rows.remove(p) {
            Some(old) => {
                out.updated += 1;
                old
            }
            None => {
                let probe = Row {
                    size,
                    tags: t.clone(),
                    ..Default::default()
                };
                let src = if t.is_some() {
                    moved_from.remove(&probe.content_key())
                } else {
                    None
                };
                match src.and_then(|path| gone.remove(&path)) {
                    Some(old) => {
                        let _ = cache.delete(&old.path);
                        rows.remove(&old.path);
                        out.moved += 1;
                        old
                    }
                    None => {
                        out.added += 1;
                        let row = Row {
                            id: next_id,
                            dbid: rng.id63(),
                            added: clock::secs(),
                            ..Default::default()
                        };
                        next_id += 1;
                        row
                    }
                }
            }
        };
        row.path = p.clone();
        row.size = size;
        row.mtime = mtime;
        row.tags = t;
        row.error = err;
        let _ = cache.put(&row);
        rows.insert(p.clone(), row);
    }
    for p in gone.keys() {
        rows.remove(p);
        let _ = cache.delete(p);
        out.removed += 1;
    }
    let _ = cache.set_meta("next_id", serde_json::json!(next_id));
    let _ = cache.commit(on);

    // 3b. plays counted elsewhere (ListenBrainz), matched now that tags are current
    let remote = if opts.remote_plays {
        remote_plays(on, &cache, &rows, opts, &mut out)
    } else {
        HashMap::new()
    };
    out.remote_tracks = remote.values().filter(|v| v.0 > 0).count();

    // 4. build the track list
    let mut tracks: Vec<Track> = Vec::new();
    let mut skipped_fmt: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut too_long: Vec<String> = Vec::new();
    let mut included: HashMap<String, u32> = HashMap::new();
    // the same song under two names (copied by two tools) is listed once: the
    // copy with the oldest track id; playlists naming the other still find it
    let mut keep_copy: HashMap<String, (u32, String)> = HashMap::new();
    for p in found.keys() {
        let r = &rows[p];
        if let Some(key) = r
            .tags
            .as_ref()
            .filter(|tg| tags::playable(&tags::ext_of(p), tg, opts.firmware))
            .and_then(same_song_key)
        {
            let e = keep_copy.entry(key).or_insert((r.id, p.clone()));
            if r.id < e.0 {
                *e = (r.id, p.clone());
            }
        }
    }
    let mut aliases: Vec<(String, String)> = Vec::new();
    for p in found.keys() {
        let r = &rows[p];
        if let Some((_, kept)) = r
            .tags
            .as_ref()
            .and_then(same_song_key)
            .and_then(|k| keep_copy.get(&k))
        {
            if kept != p && fits(kept) {
                aliases.push((p.clone(), kept.clone()));
                continue;
            }
        }
        let Some(tg) = &r.tags else {
            errors.push((p.clone(), r.error.clone().unwrap_or_default()));
            continue;
        };
        let ext = tags::ext_of(p);
        if !tags::playable(&ext, tg, opts.firmware) {
            *skipped_fmt.entry(ext).or_default() += 1;
            continue;
        }
        if !fits(p) {
            too_long.push(p.clone());
            continue;
        }
        let mut t = track_from_tags(p, tg, r.size, r.mtime);
        t.id = r.id;
        t.dbid = r.dbid;
        t.added = r.added;
        let (remote_count, remote_last) = remote.get(&r.id).copied().unwrap_or_default();
        t.playcount = r.playcount.max(remote_count);
        t.skipcount = r.skipcount;
        t.rating = r.rating;
        t.last_played = r.last_played.max(remote_last);
        t.last_skipped = r.last_skipped;
        t.bookmark_ms = r.bookmark;
        if matches!(opts.firmware, Firmware::Stock | Firmware::Rockbox) {
            t.stream_rate = 0;
            t.stream_channels = 0;
        }
        included.insert(p.clone(), r.id);
        tracks.push(t);
    }
    for (p, kept) in &aliases {
        if let Some(id) = included.get(kept).copied() {
            included.insert(p.clone(), id);
        }
    }
    if !aliases.is_empty() {
        out.log(format!(
            "  {} duplicate track(s) hidden: same song stored twice",
            aliases.len()
        ));
    }
    let by_album_artist = if opts.album_artists {
        artists_by_album_artist(&mut tracks)
    } else {
        0
    };
    let respelled = unify_spellings(&mut tracks);
    let mut pl_folders = vec![PLAYLISTS.to_string()];
    pl_folders.extend(opts.folders.iter().cloned());
    let playlists = read_playlists(root, &pl_folders, &included, &mut out);

    let id_0x24 = template.root.header.get(0x24..0x2C).unwrap_or(&[0; 8]);
    let mut episodes_added = 0;
    for e in new_episodes {
        let file = root.join(&e.path);
        let read = tags::read(&file).and_then(|t| Ok((t, fs::metadata(&file)?)));
        match read {
            Ok((t, _)) if !tags::playable(&tags::ext_of(&e.path), &t, opts.firmware) => {
                out.log(format!(
                    "  podcast left out, {} can't play it: {}",
                    opts.firmware.label(),
                    e.title
                ));
            }
            Ok((t, md)) => {
                let mut track = e.track(&t, md.len(), clock::modified(&md).as_secs() as i64);
                track.dbid = rng.id63();
                track.added = clock::secs();
                podcasts.add(&track, id_0x24);
                episodes_added += 1;
            }
            Err(err) => out.log(format!(
                "  podcast left out, unreadable: {}: {err}",
                e.title
            )),
        }
    }

    let last_id = tracks.iter().map(|t| t.id).max().unwrap_or(0);
    if early {
        let mine = opts.episodes.iter().map(|e| e.path.to_lowercase());
        podcasts.by_show(&mine.collect(), opts.all_podcasts_by_show);
        podcasts.date_by_file(|path| tags::release_time(&root.join(path)));
    }
    podcasts.number_from(last_id.max(999) + 1);

    // album art: .ithmb data is appended (and synced) here; the ArtworkDB is
    // written just before the iTunesDB, so a link never points at a missing image
    let mut artwork_db: Option<Vec<u8>> = None;
    if opts.artwork && !early {
        let dbids: HashMap<u32, u64> = tracks.iter().map(|t| (t.id, t.dbid)).collect();
        let listed: HashMap<u32, &String> = included
            .iter()
            .filter(|(p, id)| rows.get(*p).is_some_and(|r| r.id == **id))
            .map(|(p, id)| (*id, p))
            .collect();
        let mut art_tracks: Vec<artwork_write::ArtTrack> = listed
            .iter()
            .filter_map(|(id, p)| {
                let mut a = artwork_write::ArtTrack::new(*id, *dbids.get(id)?, p);
                let inner = opts
                    .folders
                    .iter()
                    .find_map(|f| p.strip_prefix(&format!("{f}/")));
                if inner.is_some_and(is_short_layout) {
                    // many albums share an Fnn folder: group by album tags
                    if let Some(tg) = &rows[*p].tags {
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
                    a.cover_dir = opts.cover_dirs.get(&p.to_lowercase()).cloned();
                }
                Some(a)
            })
            .collect();
        let covers: HashMap<String, &PathBuf> = opts
            .episodes
            .iter()
            .filter_map(|e| Some((e.show.to_lowercase(), e.cover_dir.as_ref()?)))
            .collect();
        art_tracks.extend(podcasts.mhits.iter().map(|m| {
            let dbid = u64::from(m.get_u32(0x74)) << 32 | u64::from(m.get_u32(0x70));
            let path = build::location_of(m);
            let mut a = artwork_write::ArtTrack::new(m.get_u32(0x10), dbid, &path);
            let show = build::Podcasts::show_of(m).to_lowercase();
            a.cover_dir = covers.get(&show).map(|dir| dir.to_path_buf());
            a.group = format!("podcast:{show}");
            a
        }));
        match artwork_write::build(root, &art_tracks, cache.conn(), !opts.dry_run, progress) {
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
                out.logs.extend(art.logs);
                for d in art.without_art.iter().take(20) {
                    out.log(format!("    no art: {d}"));
                }
                if art.without_art.len() > 20 {
                    out.log(format!(
                        "    ... and {} more albums without art",
                        art.without_art.len() - 20
                    ));
                }
                artwork_db = art.artwork_db;
            }
            Err(e) => out.log(format!("  artwork skipped: {e}")),
        }
        let _ = cache.commit(on);
    }

    progress("iPod: building iTunesDB", 0, 0);
    let tracks = match apply_tracks(
        &mut template,
        tracks,
        &mut rng,
        playlists.as_deref(),
        &podcasts,
        early,
    ) {
        Ok(t) => t,
        Err(e) => return out.fail(format!("iTunesDB build: {e}")),
    };
    if early && opts.all_podcasts_by_show {
        for name in podcasts.drop_repeats(&mut template) {
            out.log(format!(
                "  playlist \"{name}\" removed: the show's own playlist has the same episodes"
            ));
        }
    }
    let bytes = template.to_bytes();
    let signed = match &seal {
        Seal::Hash58(fwid) => match hash58::sign(&bytes, fwid) {
            Ok(s) => s,
            Err(e) => return out.fail(format!("iTunesDB sign: {e}")),
        },
        Seal::None => bytes,
    };
    let sealed = match &seal {
        Seal::Hash58(fwid) => hash58::verify(&signed, fwid),
        Seal::None => true,
    };
    let round_trip = ITunesDb::from_bytes(&signed).map(|mut db| db.to_bytes() == signed);
    if !matches!(round_trip, Ok(true)) || !sealed {
        return out.fail("internal error: the new iTunesDB does not round-trip; nothing written");
    }
    out.tracks = tracks.len();

    // 5. report and write
    out.log(format!(
        "iPod database: {} tracks (added {}, moved {}, re-read {}, removed {}; play stats merged for {})",
        out.tracks, out.added, out.moved, out.updated, out.removed, out.merged_plays
    ));
    if !podcasts.mhits.is_empty() {
        out.log(format!(
            "  {} podcast episode(s), {episodes_added} new",
            podcasts.mhits.len()
        ));
    }
    if by_album_artist > 0 {
        out.log(format!(
            "  {by_album_artist} tracks listed under their album artist (credit moved into the title)"
        ));
    }
    if respelled > 0 {
        out.log(format!(
            "  {respelled} tracks use another spelling of their artist, album or genre (names that differ only in case)"
        ));
    }
    if !skipped_fmt.is_empty() {
        let list: Vec<String> = skipped_fmt
            .iter()
            .map(|(e, n)| format!("{n} {e}"))
            .collect();
        out.log(format!(
            "  not playable on {} firmware, left out of the iPod menus (Rockbox still plays them): {}",
            opts.firmware.name(),
            list.join(", ")
        ));
    }
    for (p, e) in errors.iter().take(20) {
        out.log(format!("  unreadable: {p}: {e}"));
    }
    if errors.len() > 20 {
        out.log(format!(
            "  ... and {} more unreadable files",
            errors.len() - 20
        ));
    }
    for p in &too_long {
        out.log(format!("  path too long for the iPod, left out: {p}"));
    }

    if opts.dry_run {
        let _ = cache.close(on);
        out.log("Dry run: iTunesDB not written.");
        out.ok = true;
        return out;
    }
    if !itunes.is_dir() {
        return out.fail(format!(
            "{} is no longer mounted; nothing written",
            root.display()
        ));
    }
    let bak = itunes.join("iTunesDB.bak");
    if !bak.exists() {
        if let Err(e) = fs::copy(&db_path, &bak) {
            return out.fail(format!("backup {}: {e}", bak.display()));
        }
    }
    if let Err(e) = fs::copy(&db_path, itunes.join("iTunesDB.prev")) {
        return out.fail(format!("backup iTunesDB.prev: {e}"));
    }
    if let Some(art) = &artwork_db {
        if let Err(e) = artwork_write::write_artwork_db(root, art) {
            return out.fail(format!("write ArtworkDB: {e}"));
        }
    }
    if let Err(e) = atomic::write(&db_path, &signed) {
        return out.fail(format!("write {}: {e}", db_path.display()));
    }
    if pc_path.exists() {
        let _ = fs::remove_file(&pc_path); // merged above; the device starts a fresh one
    }
    if opts.otg_likes {
        for f in &otg_files {
            let _ = fs::remove_file(&f.path);
        }
    } else if !otg_files.is_empty() {
        let new_ids: Vec<u32> = ITunesDb::from_bytes(&signed)
            .map(|db| db.tracks().iter().map(|m| m.get_u32(0x10)).collect())
            .unwrap_or_default();
        for f in &otg_files {
            if let Err(e) = atomic::write(&f.path, &f.remapped(&new_ids, |id| podcasts.id_now(id)))
            {
                out.log(format!(
                    "On-The-Go: could not update {}: {e}",
                    f.path.display()
                ));
            }
        }
    }
    // the next Play Counts only holds plays after this write
    let _ = cache.set_meta(LAST_WRITE_META, serde_json::json!(clock::secs()));
    let _ = fs::remove_file(root.join(scrobble::SENT_LOG));
    let _ = cache.close(on);
    out.log(format!(
        "Wrote {} ({:.1} MB, {:.0} s; previous copy: iTunesDB.prev). Eject the iPod before unplugging.",
        db_path.display(),
        signed.len() as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    ));
    out.ok = true;
    out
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
