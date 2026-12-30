//! Which of the library's music goes on the player: makes a [`LibraryPlan`].

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::config::{fnv64, AppConfig};
use super::index::{
    file_row_to_entry, library_problem, no_music, resolve_source_folders, source_files_from_catalog,
};
use super::ipod::device_playlist_refs;
use super::jobs::is_current;
use super::plan::{DeviceScan, FileEntry, LibraryPlan, RemotePlaylist};
use super::result::SyncResult;
use super::zune::{keep_zune_matched, zune_cost, zune_reconvert};
use crate::catalog::Catalog;
use crate::ipod::device::ipod_layout;
use crate::library::Library;
use crate::manifest::Manifest;
use crate::playlists::{library_playlist_files, playlist_tracks, IpodPlan, MANAGED_PLAYLISTS};
use crate::selection::{resolve, LibraryPlaylist, Reason, Selection};
use crate::storage;
use crate::util::{clock, format, ProgressFn};

/// `playlists_first` are those an iPod gets before its music, when they are not on it
/// yet: the plan is for the iPod with them.
pub fn build_library_plan(
    config: &AppConfig,
    playlists_first: Option<&IpodPlan>,
    result: &mut SyncResult,
    device_scans: &HashMap<String, DeviceScan>,
    cat: &Catalog,
    mut progress: Option<ProgressFn<'_>>,
) -> Option<LibraryPlan> {
    let _span = crate::trace::span("sync.build_library_plan");
    if let Some(why) = library_problem(config) {
        result.log(why);
        return None;
    }
    if let Some(cb) = progress.as_mut() {
        cb("Planning: listing albums…", 0, 0);
    }
    let folders = config.library();
    let library = match library_music(config, cat, &folders) {
        Ok(library) => library,
        Err(why) => {
            result.log(why);
            return None;
        }
    };

    let on_player = device_scans.get(&config.dest_drive());
    let mut planning = Planning::new(config, cat, &folders, &library, on_player, result);
    planning.choose_music();
    if config.is_zune() {
        planning.convert_again();
    }
    if config.is_ipod() {
        planning.add_playlist_tracks(playlists_first);
    }
    if config.kind().is_walkman() {
        planning.add_companions();
    }
    let planned = planning.planned();
    planning.match_library_playlists(&planned, progress);
    let Planning {
        selection,
        mut plan,
        result,
        wifi,
        ..
    } = planning;
    plan.no_room = wifi.map_or(0, |w| w.left_out);
    if !config.is_ipod() {
        add_remote_playlists(&selection, &folders, &planned, &mut plan, result);
    }
    Some(plan)
}

/// The library's music by its top folders, without those left out in Settings
/// and those with no music in them; or why there is none. Each of the library's
/// folders must have music: without it, or if it went away since it was looked
/// for, a sync would take what is from it off the player.
fn library_music(config: &AppConfig, cat: &Catalog, library: &Library) -> Result<Music, String> {
    let excluded: HashSet<String> = (config.excluded_albums().iter())
        .map(|e| storage::fold_rel(e))
        .collect();
    let mut parts = Vec::new();
    for src in library.folders() {
        let mut music = folder_music(cat, src);
        music.retain(|_, files| !files.is_empty());
        if music.is_empty() {
            return Err(no_music(src));
        }
        music.retain(|f, _| !excluded.contains(&storage::fold_rel(f)));
        parts.push(music);
    }
    let music = as_one(parts);
    // whatever is chosen, a library without music would clear the player
    if music.is_empty() {
        return Err(no_music(library.main()));
    }
    Ok(music)
}

/// Songs by the top folder they are in.
type Music = HashMap<String, Vec<FileEntry>>;

/// The music in one of the library's folders. From the catalog, or when that
/// has nothing yet, from the disk.
fn folder_music(cat: &Catalog, src: &str) -> Music {
    let folders = resolve_source_folders(src);
    let mut music = source_files_from_catalog(cat, src, &folders);
    if music.values().all(|files| files.is_empty()) {
        let twins = cat.case_twins(src);
        let known = |f: &&String| !twins.iter().any(|t| t.holds(&storage::fold_rel(f)));
        for folder in folders.iter().filter(known) {
            let tree = storage::walk_files(&storage::join(src, &[folder]), false);
            let entry = |(rel, size, mtime): (String, u64, f64)| FileEntry {
                rel_path: storage::join(folder, &[&rel]),
                size,
                mtime,
                ..FileEntry::default()
            };
            music.insert(folder.clone(), tree.into_iter().map(entry).collect());
        }
    }
    music
}

/// The music of the library's folders, in their order, as one: an artist in
/// two of them is one artist, and a path in two is the first one's file.
fn as_one(parts: impl IntoIterator<Item = Music>) -> Music {
    let mut all = Music::new();
    // each top folder as it was first spelled
    let mut names: HashMap<String, String> = HashMap::new();
    let mut held: HashSet<String> = HashSet::new();
    for (i, part) in parts.into_iter().enumerate() {
        let (mut here, mut spelled) = (Vec::new(), Vec::new());
        for (name, mut files) in part {
            if i > 0 {
                files.retain(|e| !held.contains(&storage::fold_rel(&e.rel_path)));
                files.iter_mut().for_each(|e| e.folder = i);
            }
            if files.is_empty() {
                continue;
            }
            here.extend(files.iter().map(|e| storage::fold_rel(&e.rel_path)));
            let known = names.get(&storage::fold_rel(&name)).cloned();
            let known = known.unwrap_or_else(|| {
                spelled.push((storage::fold_rel(&name), name.clone()));
                name
            });
            all.entry(known).or_default().extend(files);
        }
        held.extend(here);
        names.extend(spelled);
    }
    all
}

/// The room on a Walkman over Wi-Fi. What a sync removes or replaces there goes
/// to a trash that still takes its space, so only what is free now counts.
struct WifiRoom<'a> {
    free: u64,
    on_player: Option<&'a DeviceScan>,
    record: Manifest,
    /// The songs on it that may be moved to another name instead of sent.
    movable: HashSet<&'a str>,
    /// Bytes that did not fit.
    left_out: u64,
}

impl<'a> WifiRoom<'a> {
    fn of(config: &AppConfig, dest: &str, on_player: Option<&'a DeviceScan>) -> Option<Self> {
        config.settings.wifi_route()?;
        let (_, free) = storage::disk_usage(dest)?;
        let movable = on_player.filter(|_| !config.keep_existing());
        let keys = movable.into_iter().flat_map(|s| s.content_keys.values());
        Some(Self {
            free: free.saturating_sub(crate::walkman::HEADROOM_BYTES),
            on_player,
            record: Manifest::load(dest),
            movable: keys.map(String::as_str).filter(|k| !k.is_empty()).collect(),
            left_out: 0,
        })
    }

    /// The bytes that have to be sent for a file.
    fn new_bytes(&self, file: &FileEntry) -> u64 {
        let there = self.on_player.is_some_and(|scan| {
            is_current(file, &file.rel_path, scan, &self.record)
                || (scan.lookup(&file.rel_path).is_none()
                    && self.movable.contains(file.content_key.as_str()))
        });
        match there {
            true => 0,
            false => file.size,
        }
    }

    /// Takes the room for all of these files, or for none.
    fn take(&mut self, files: &[&FileEntry]) -> bool {
        let new: u64 = files.iter().map(|f| self.new_bytes(f)).sum();
        match self.free.checked_sub(new) {
            Some(left) => self.free = left,
            None => {
                self.left_out += new;
                return false;
            }
        }
        true
    }
}

/// Whether files got into the plan.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Taken {
    Yes,
    OverBudget,
    /// Over Wi-Fi: not enough is free now. Those on the player stay as they are.
    NoRoom,
}

/// A plan while it is made: each step adds music while there is room.
struct Planning<'a> {
    config: &'a AppConfig,
    cat: &'a Catalog,
    folders: &'a Library,
    /// The library's music, by its top folders.
    library: &'a HashMap<String, Vec<FileEntry>>,
    selection: Selection,
    /// Where the music goes: the drive, and what to call it.
    dest: String,
    dest_label: &'static str,
    on_player: Option<&'a DeviceScan>,
    /// On a Zune, whether it gets lossless music as WMA Lossless.
    zune_lossless: Option<bool>,
    /// The room for music in bytes. 0: no limit.
    budget: u64,
    used: u64,
    /// The room there is besides the budget, over Wi-Fi.
    wifi: Option<WifiRoom<'a>>,
    plan: LibraryPlan,
    result: &'a mut SyncResult,
}

impl<'a> Planning<'a> {
    fn new(
        config: &'a AppConfig,
        cat: &'a Catalog,
        folders: &'a Library,
        library: &'a HashMap<String, Vec<FileEntry>>,
        on_player: Option<&'a DeviceScan>,
        result: &'a mut SyncResult,
    ) -> Self {
        let dest = config.dest_drive();
        let dest_label = if config.dest_is_internal() {
            "Internal"
        } else {
            "SD Card"
        };
        // Zune: its free space is the budget, and what is on it costs nothing (it
        // stores converted files, whose sizes the catalog doesn't know)
        let held = match on_player {
            Some(scan) if !config.is_zune() => scan.total_size(),
            _ => 0,
        };
        let wifi = WifiRoom::of(config, &dest, on_player);
        let budget = match &wifi {
            // only the user's limit: the free space counts by itself
            Some(_) => config.budget_bytes(config.dest_is_internal(), held, || None),
            None => config.dest_budget_bytes(held),
        };
        // podcasts have their space first
        let budget = crate::podcast::sync::music_budget(config, budget);
        let (room, what) = match &wifi {
            Some(wifi) if budget == 0 => (wifi.free, "room for new files"),
            Some(_) | None => (budget, "budget"),
        };
        result.log(format!(
            "Destination: {dest_label} ({dest}), {what} {}",
            format::human_size(room)
        ));
        Self {
            config,
            cat,
            folders,
            library,
            selection: config.selection(),
            wifi,
            dest,
            dest_label,
            on_player,
            zune_lossless: config.is_zune().then(|| config.zune_lossless()),
            budget,
            used: 0,
            plan: LibraryPlan {
                source_artists: library.keys().cloned().collect(),
                source_files: library.clone(),
                short_names: config.ipod_short_names(),
                ..LibraryPlan::default()
            },
            result,
        }
    }

    /// What a file takes on the player (a Zune's converted files are smaller).
    fn cost(&self, file: &FileEntry) -> u64 {
        match self.zune_lossless {
            Some(lossless) => zune_cost(self.cat, self.folders, file, self.on_player, lossless),
            None => file.size,
        }
    }

    fn fits(&self, size: u64) -> bool {
        self.budget == 0 || self.used + size <= self.budget
    }

    /// Takes the room for these files, which cost `size`: all of them or none.
    fn take(&mut self, files: &[&FileEntry], size: u64) -> Taken {
        if !self.fits(size) {
            return Taken::OverBudget;
        }
        if self.wifi.as_mut().is_none_or(|w| w.take(files)) {
            self.used += size;
            return Taken::Yes;
        }
        // to remove those there would make no room, only lose them
        for file in files {
            if self.is_there(file) {
                self.used += file.size;
                self.plan.desired_files.insert(file.rel_path.clone());
            }
        }
        Taken::NoRoom
    }

    fn is_there(&self, file: &FileEntry) -> bool {
        let scan = self.on_player;
        scan.is_some_and(|s| s.lookup(&file.rel_path).is_some())
    }

    /// The files planned so far (folded rels).
    fn planned(&self) -> HashSet<String> {
        let files = self.plan.desired_files.iter();
        files.map(|d| storage::fold_rel(d)).collect()
    }

    /// The music chosen for this player, else a sample of the library, else
    /// all of it.
    fn choose_music(&mut self) {
        let sample = self.config.sample_bytes();
        if !self.selection.is_default() {
            if sample > 0 {
                self.result
                    .log("sample_gb is not used while music is chosen for this player");
            }
            self.add_selection();
            return;
        }
        if sample > 0 {
            let cap = match self.budget {
                0 => sample,
                budget => sample.min(budget),
            };
            add_album_sample(
                self.library,
                cap,
                self.config.sample_seed(),
                &mut |album| self.wifi.as_mut().is_none_or(|w| w.take(album)),
                &mut self.used,
                &mut self.plan,
                self.result,
            );
        }
        if self.config.is_zune() {
            // on the Zune already, so they cost nothing (`zune_cost`)
            keep_zune_matched(
                self.config,
                self.cat,
                self.library,
                &mut self.plan,
                self.result,
            );
        }
        if sample == 0 {
            self.add_whole_library();
        }
    }

    /// The library by its top folders (artists), each whole or not at all.
    fn add_whole_library(&mut self) {
        let _span = crate::trace::span("sync.add_whole_library");
        let mut folders: Vec<(&String, &Vec<FileEntry>)> = self.library.iter().collect();
        folders.sort_by_cached_key(|(folder, _)| folder.to_ascii_lowercase());
        let label = self.dest_label;
        for (folder, files) in folders {
            let size: u64 = files.iter().map(|e| self.cost(e)).sum();
            let taken = self.take(&files.iter().collect::<Vec<_>>(), size);
            if taken != Taken::Yes {
                self.result.artists_skipped += 1;
                self.result.log(match taken {
                    Taken::NoRoom => {
                        format!("Nothing new of {folder}: no room now. What is on it stays.")
                    }
                    Taken::Yes | Taken::OverBudget => format!(
                        "Skipping {folder}: {} exceeds remaining {label} capacity.",
                        format::human_size(size)
                    ),
                });
                continue;
            }
            self.plan
                .assignments
                .insert(folder.clone(), self.dest.clone());
            if self.config.dest_is_internal() {
                self.result.artists_internal += 1;
            } else {
                self.result.artists_sd += 1;
            }
            self.result.log(format!(
                "{folder} -> {label} ({})",
                format::human_size(size)
            ));
            let rels = files.iter().map(|e| e.rel_path.clone());
            self.plan.desired_files.extend(rels);
        }
    }

    /// Walkman: the pictures and `.nfo` files that go with the planned
    /// songs. Those in a song's folder and in the folders that is in (the
    /// album's, the artist's), but not in the library folder itself. The music
    /// has its room first, then the small `.nfo` files, then the pictures that
    /// are on the player: a new one never takes the place of one synced before.
    fn add_companions(&mut self) {
        let mut folders: HashSet<String> = HashSet::new();
        for song in self.planned() {
            let mut at = song.as_str();
            while let Some((parent, _)) = at.rsplit_once('/') {
                if !folders.insert(parent.to_string()) {
                    break;
                }
                at = parent;
            }
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut found = Vec::new();
        for (i, src) in self.folders.folders().iter().enumerate() {
            for mut row in self.cat.companions(src) {
                let folded = storage::fold_rel(&row.rel);
                let wanted = folded
                    .rsplit_once('/')
                    .is_some_and(|(parent, _)| folders.contains(parent));
                // of a path in two library folders, the first one's file
                if !wanted || !seen.insert(folded) {
                    continue;
                }
                row.folder = i;
                found.push(file_row_to_entry(row));
            }
        }
        found.sort_by_cached_key(|e| {
            let nfo = storage::fold_rel(&e.rel_path).ends_with(".nfo");
            (!nfo, !self.is_there(e))
        });
        let mut left_out = 0usize;
        for entry in found {
            if self.take(&[&entry], entry.size) == Taken::Yes {
                self.plan.companions.push(entry);
            } else {
                left_out += 1;
            }
        }
        if !self.plan.companions.is_empty() {
            let bytes = self.plan.companions.iter().map(|e| e.size).sum();
            self.result.log(format!(
                "Pictures and .nfo files: {} file(s), {}",
                self.plan.companions.len(),
                format::human_size(bytes)
            ));
        }
        if left_out > 0 {
            self.result.log(format!(
                "  over budget: {left_out} picture(s) and .nfo file(s) left out"
            ));
        }
    }

    /// Zune: what is on it in the other format than it is set to now.
    fn convert_again(&mut self) {
        let room = match self.budget {
            0 => u64::MAX,
            budget => budget.saturating_sub(self.used),
        };
        self.plan.reconvert = zune_reconvert(
            self.config,
            self.cat,
            self.folders,
            &self.plan,
            room,
            self.result,
        );
    }

    /// The library playlists chosen for the player, with the songs `planned`
    /// for it (folded rels).
    fn match_library_playlists(
        &mut self,
        planned: &HashSet<String>,
        mut progress: Option<ProgressFn<'_>>,
    ) {
        let dir = self.config.playlist_dir();
        if !Path::new(&dir).is_dir() {
            return;
        }
        // an empty folder may be a drive that is not mounted: forget nothing
        self.plan.library_playlists_read = !library_playlist_files(&dir).is_empty();
        let lists: Vec<_> = fs::read_dir(&dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let lower = name.to_string_lossy().to_ascii_lowercase();
                storage::is_playlist(&lower)
                    && !MANAGED_PLAYLISTS.contains(&lower.as_str())
                    && self
                        .selection
                        .wants_library_playlist(&name.to_string_lossy())
            })
            .collect();
        let total = lists.len() as u64;
        let mut show = |done: u64| {
            if let Some(cb) = progress.as_mut() {
                cb("Planning: matching playlists", done, total.max(1));
            }
        };
        show(0);
        for (done, entry) in (1..).zip(&lists) {
            if done == 1 || done % 8 == 0 || done == total {
                show(done);
            }
            let mut tracks = playlist_tracks(&entry.path(), self.folders);
            tracks.retain(|t| planned.contains(&storage::fold_rel(t)));
            if tracks.is_empty() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            self.plan
                .playlist_drive
                .insert(name.clone(), self.dest.clone());
            self.plan.playlist.insert(name, tracks);
        }
    }

    /// The music chosen for this player (`selection` in its profile), most specific
    /// choices first so a budget cuts whole-artist choices before single tracks.
    fn add_selection(&mut self) {
        let _span = crate::trace::span("sync.add_selection");
        let selection = self.selection.clone();
        let (sel, folders, ipod) = (&selection, self.folders, self.config.is_ipod());
        let library: Vec<FileEntry> = self.library.values().flatten().cloned().collect();
        let playlist_dir = self.config.playlist_dir();
        let mut lists: Vec<LibraryPlaylist> = if Path::new(&playlist_dir).is_dir() {
            library_playlist_files(&playlist_dir)
                .into_iter()
                .map(|f| LibraryPlaylist {
                    name: f
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    tracks: playlist_tracks(&f, folders),
                    ..LibraryPlaylist::default()
                })
                .collect()
        } else {
            Vec::new()
        };
        lists.extend(crate::playlists::RemoteCache::load_matched(folders).resolver_lists());
        let mut liked: HashSet<String> = HashSet::new();
        if sel.likes {
            let index = crate::likes::LibraryIndex::from_catalog(folders);
            let state = crate::likes::State::load(&crate::paths::likes_state_path());
            let tracks = index.liked_tracks(&state);
            self.result.log(format!(
                "Liked songs: {} of {} found in the library",
                tracks.len(),
                state.liked.len()
            ));
            liked.extend(tracks.iter().map(|t| storage::fold_rel(t)));
            lists.push(LibraryPlaylist {
                origin: crate::selection::LIKES.into(),
                name: "Liked Songs".into(),
                tracks,
                ..LibraryPlaylist::default()
            });
        }
        let resolved = resolve(sel, &library, &lists);
        let (mut files, mut bytes) = (0usize, 0u64);
        let mut cut: Vec<(String, usize)> = Vec::new();
        for (entry, reason) in resolved.files {
            let size = self.cost(&entry);
            if self.take(&[&entry], size) != Taken::Yes {
                let label = reason.describe();
                match cut.iter_mut().find(|(l, _)| *l == label) {
                    Some((_, n)) => *n += 1,
                    None => cut.push((label, 1)),
                }
                continue;
            }
            bytes += size;
            files += 1;
            if reason != Reason::Library {
                self.plan
                    .why
                    .insert(storage::fold_rel(&entry.rel_path), reason.describe());
            }
            if ipod && liked.contains(&storage::fold_rel(&entry.rel_path)) {
                // the iPod's Liked Songs names it: a likes apply copies it at once
                let device = self.plan.device_rel(&entry.rel_path);
                self.plan.playlist_refs.insert(storage::fold_rel(&device));
            }
            self.plan.desired_files.insert(entry.rel_path.clone());
            self.plan.extra_files.push(entry);
        }
        self.result.log(format!(
            "Music on this player: {} — {files} file(s), {}",
            sel.summary(),
            format::human_size(bytes)
        ));
        for (rule, n) in &resolved.counts {
            if *n > 0 {
                self.result
                    .log(format!("  + {}: {n} file(s)", rule.describe()));
            }
        }
        for rule in &resolved.unresolved {
            self.result.log(format!(
                "  ! {}: matches nothing in the library (moved or deleted?)",
                rule.describe()
            ));
        }
        for rule in &resolved.deferred {
            self.result.log(format!(
                "  ~ {}: nothing cached from that source yet — press p in Choose music{}",
                rule.describe(),
                if ipod {
                    " (the iPod's playlist step still writes it when it reads the source)"
                } else {
                    ""
                }
            ));
        }
        for (label, n) in &cut {
            self.result.artists_skipped += 1;
            self.result
                .log(format!("  over budget: {n} file(s) from {label} left out"));
        }
    }

    /// iPod: the library tracks that playlists will reference on the device (the
    /// library playlists, `/Playlists`, and playlists in the music folder such as
    /// AudioMuse mixes) join the plan even when their folder was excluded or did
    /// not fit, so no playlist points at a missing file. Not Liked Songs: the likes
    /// sync writes it unasked, so liked tracks go on only when something else
    /// chooses them or the selection's `likes` is on (`add_selection`).
    fn add_playlist_tracks(&mut self, playlists_first: Option<&IpodPlan>) {
        let playlist_dir = self.config.playlist_dir();
        let mut refs: Vec<String> = Vec::new();
        // library playlists left out of this player's selection, by name: their
        // tracks are not pulled in, and their old copy on the iPod is removed
        let mut left_out: HashSet<String> = HashSet::new();
        if Path::new(&playlist_dir).is_dir() {
            for file in library_playlist_files(&playlist_dir) {
                let name = file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if self.selection.wants_library_playlist(&name) {
                    refs.extend(playlist_tracks(&file, self.folders));
                } else {
                    left_out.insert(playlist_stem(&name));
                }
            }
        }
        if let Some((root, folder)) = ipod_layout(&self.dest) {
            let skip = |file: &Path| {
                let name = file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                MANAGED_PLAYLISTS.contains(&name.to_lowercase().as_str())
                    || left_out.contains(&playlist_stem(&name))
            };
            refs.extend(device_playlist_refs(&root, &folder, playlists_first, &skip));
        }
        if refs.is_empty() {
            return;
        }
        let twins = self.folders.case_twins(self.cat);
        // library files by path, and by the short name they get on an iPod
        let parts = self.folders.folders().iter();
        let parts =
            parts.map(|src| source_files_from_catalog(self.cat, src, &resolve_source_folders(src)));
        let all: Vec<FileEntry> = as_one(parts).into_values().flatten().collect();
        let by_fold: HashMap<String, &FileEntry> = all
            .iter()
            .map(|e| (storage::fold_rel(&e.rel_path), e))
            .collect();
        let by_short: HashMap<String, &FileEntry> = if self.plan.short_names {
            all.iter()
                .map(|e| (storage::fold_rel(&self.plan.device_rel(&e.rel_path)), e))
                .collect()
        } else {
            HashMap::new()
        };
        let desired = self.planned();
        let mut seen = HashSet::new();
        let (mut added, mut absent, mut over) = (0usize, 0usize, 0usize);
        for r in &refs {
            let key = storage::fold_rel(r);
            let entry = by_fold
                .get(&key)
                .or_else(|| by_short.get(&key))
                .map(|e| (*e).clone())
                .or_else(|| {
                    // whether the disk has it now is chance in one of two twins
                    let known = !twins.iter().any(|t| t.holds(&key));
                    known.then(|| source_entry(self.folders, r)).flatten()
                });
            // the path a playlist will name on the device
            let device = match &entry {
                Some(e) => self.plan.device_rel(&e.rel_path),
                None if self.plan.short_names && !crate::ipod::is_short_layout(r) => {
                    crate::ipod::short_path(r)
                }
                None => r.clone(),
            };
            self.plan.playlist_refs.insert(storage::fold_rel(&device));
            if !seen.insert(key) {
                continue;
            }
            let Some(entry) = entry else {
                absent += 1;
                continue;
            };
            if desired.contains(&storage::fold_rel(&entry.rel_path)) {
                continue;
            }
            if !self.fits(entry.size) {
                over += 1;
                continue;
            }
            self.used += entry.size;
            self.plan.desired_files.insert(entry.rel_path.clone());
            self.plan.extra_files.push(entry);
            added += 1;
        }
        if added > 0 {
            self.result.log(format!(
                "Playlists: {added} track(s) from outside the synced folders"
            ));
        }
        if over > 0 {
            self.result.log(format!(
                "Playlists: {over} track(s) skipped, over the iPod's budget"
            ));
        }
        if absent > 0 {
            self.result.log(format!(
                "Playlists: {absent} track(s) are not in the library (kept as they are)"
            ));
        }
    }
}

/// Walkman: the Navidrome playlists its selection chose, from the playlist
/// cache, with only the tracks this sync puts on the player.
fn add_remote_playlists(
    selection: &Selection,
    folders: &Library,
    desired_fold: &HashSet<String>,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    use crate::playlists::{Hidden, Origin, RemoteCache};
    let cache = RemoteCache::load_matched(folders);
    let Some(cached) = cache.get(Origin::Navidrome) else {
        return;
    };
    // one per name, as Choose music shows them: the one with the most tracks
    // in the library (a name rule names every copy)
    let shown = crate::playlists::hidden(
        &cached
            .playlists
            .iter()
            .map(|p| {
                (
                    Origin::Navidrome,
                    p.name.as_str(),
                    p.tracks.len(),
                    p.missing.len(),
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut out = Vec::new();
    for (p, verdict) in cached.playlists.iter().zip(shown) {
        if !selection.includes_playlist("navidrome", &p.name, &p.id) {
            continue;
        }
        if verdict == Hidden::Duplicate {
            result.log(format!("Navidrome playlist “{}”: skipped, a copy with more tracks in the library has that name", p.name));
            continue;
        }
        let tracks: Vec<String> = p
            .tracks
            .iter()
            .filter(|t| desired_fold.contains(&storage::fold_rel(t)))
            .cloned()
            .collect();
        let stem = crate::playlists::file_stem(&p.name);
        if tracks.is_empty() {
            result.log(format!(
                "Navidrome playlist “{}”: none of its tracks are on this player",
                p.name
            ));
        } else {
            out.push(RemotePlaylist {
                name: p.name.clone(),
                id: p.id.clone(),
                file_name: format!("{stem}.m3u8"),
                tracks,
            });
        }
    }
    // a library and a Navidrome playlist with the same name (compared as the
    // iPod compares them): the one with more tracks on this player stays, the
    // library's on a tie, as on an iPod
    let mut library: Vec<String> = plan.playlist.keys().cloned().collect();
    library.sort();
    let stems: Vec<String> = library
        .iter()
        .map(|n| crate::playlists::strip_playlist_ext(n).to_string())
        .collect();
    let lists: Vec<(Origin, &str, usize, usize)> = library
        .iter()
        .zip(&stems)
        .map(|(n, stem)| (Origin::Library, stem.as_str(), plan.playlist[n].len(), 0))
        .chain(
            out.iter()
                .map(|r| (Origin::Navidrome, r.name.as_str(), r.tracks.len(), 0)),
        )
        .collect();
    let verdicts = crate::playlists::hidden(&lists);
    let (lib_verdicts, nav_verdicts) = verdicts.split_at(library.len());
    for (name, verdict) in library.iter().zip(lib_verdicts) {
        if *verdict == Hidden::Duplicate {
            result.log(format!("Library playlist “{name}”: skipped, a Navidrome playlist with that name has more tracks on this player"));
            plan.playlist.remove(name);
            plan.playlist_drive.remove(name);
        }
    }
    let mut verdicts = nav_verdicts.iter();
    out.retain(|r| {
        let lost = verdicts.next() == Some(&Hidden::Duplicate);
        if lost {
            result.log(format!("Navidrome playlist “{}”: skipped, a library playlist with that name has as many tracks or more", r.name));
        }
        !lost
    });
    if !out.is_empty() {
        result.log(format!(
            "Navidrome: {} playlist(s) chosen for this player (as of {})",
            out.len(),
            format::ago(cached.fetched_at as i64)
        ));
    }
    plan.remote_playlists = Some(out);
}

/// A random sample of whole albums (a file's folder) up to `cap` bytes. Albums
/// are ranked by a hash of the seed and their path, so the same seed picks the
/// same albums every sync, and a new album only takes the place it ranks into.
/// `take` says whether there is room for an album, and takes it.
fn add_album_sample(
    source_files: &HashMap<String, Vec<FileEntry>>,
    cap: u64,
    seed: u64,
    take: &mut dyn FnMut(&[&FileEntry]) -> bool,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let mut albums: HashMap<String, Vec<&FileEntry>> = HashMap::new();
    for entry in source_files.values().flatten() {
        let rel = entry.rel_path.replace('\\', "/");
        let album = rel
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        albums
            .entry(storage::fold_rel(&album))
            .or_default()
            .push(entry);
    }
    let total: u64 = albums.values().flatten().map(|e| e.size).sum();
    let mut ranked: Vec<(u64, &String)> = albums
        .keys()
        .map(|k| (fnv64(seed, k.as_bytes()), k))
        .collect();
    ranked.sort();
    let (mut picked, mut bytes) = (0usize, 0u64);
    for (_, key) in ranked {
        let files = &albums[key];
        let size: u64 = files.iter().map(|e| e.size).sum();
        if bytes + size > cap || !take(files) {
            continue;
        }
        bytes += size;
        picked += 1;
        for e in files {
            plan.desired_files.insert(e.rel_path.clone());
            plan.extra_files.push((*e).clone());
        }
    }
    *used += bytes;
    result.log(format!(
        "Sample: {picked} of {} albums, {} of {} (seed {seed})",
        albums.len(),
        format::human_size(bytes),
        format::human_size(total)
    ));
}

/// A playlist file name without its extension, case folded.
fn playlist_stem(name: &str) -> String {
    let lower = name.to_lowercase();
    lower
        .strip_suffix(".m3u8")
        .or_else(|| lower.strip_suffix(".m3u"))
        .unwrap_or(&lower)
        .to_string()
}

/// A library file found on disk (the catalog has not indexed it yet).
fn source_entry(library: &Library, rel: &str) -> Option<FileEntry> {
    let mut folders = library.folders().iter().enumerate();
    folders.find_map(|(i, src)| entry_in(src, i, rel))
}

fn entry_in(src: &str, folder: usize, rel: &str) -> Option<FileEntry> {
    let path = Path::new(src).join(rel.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR));
    let name = path.file_name()?.to_str()?;
    if !storage::is_audio(name) {
        return None;
    }
    let md = fs::metadata(storage::on_disk(&path))
        .ok()
        .filter(|m| m.is_file())?;
    let mtime = clock::modified(&md).as_secs_f64();
    Some(FileEntry {
        // as the catalog writes it
        rel_path: rel.replace('\\', "/"),
        size: md.len(),
        mtime,
        content_key: String::new(),
        folder,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::RefreshOpts;

    #[test]
    fn album_sample_is_stable_whole_albums_under_the_cap() {
        let mut files: HashMap<String, Vec<FileEntry>> = HashMap::new();
        for a in 0..40 {
            for t in 0..3 {
                files
                    .entry(format!("Artist{}", a % 7))
                    .or_default()
                    .push(FileEntry {
                        rel_path: format!("Artist{}/Album{a}/{t}.flac", a % 7),
                        size: 100,
                        ..FileEntry::default()
                    });
            }
        }
        let pick = |seed: u64| {
            let (mut plan, mut used, mut result) =
                (LibraryPlan::default(), 0u64, SyncResult::default());
            let mut take = |_: &[&FileEntry]| true;
            add_album_sample(
                &files,
                1_000,
                seed,
                &mut take,
                &mut used,
                &mut plan,
                &mut result,
            );
            let mut rels: Vec<String> = plan.desired_files.into_iter().collect();
            rels.sort();
            (rels, used)
        };
        let (a, used) = pick(7);
        assert_eq!(used, 900, "three whole 300-byte albums fit under 1000");
        assert_eq!(a.len(), 9);
        let albums: HashSet<&str> = a.iter().map(|r| r.rsplit_once('/').unwrap().0).collect();
        assert_eq!(albums.len(), 3);
        assert_eq!(pick(7).0, a, "same seed, same sample");
        assert_ne!(pick(8).0, a, "another seed draws another sample");
    }

    /// A playlist's track that the index lacks is looked for on the disk; in
    /// one of two twins that would find it on one scan and not the next.
    #[test]
    fn a_playlist_does_not_bring_a_song_from_a_case_twin_by_chance() {
        let share = storage::stand_in::TwinShare::new();
        let lists = share.path("lists");
        fs::create_dir_all(&lists).unwrap();
        fs::write(
            lists.join("Mix.m3u8"),
            "Mae/Morning/1.flac\nOther/Album/1.flac\n",
        )
        .unwrap();
        let mut config = AppConfig {
            settings: Default::default(),
            credentials: Default::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        };
        config.settings.playlist_dir = lists.to_string_lossy().into_owned();
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        cat.refresh_source(&share.root(), RefreshOpts::default(), None);
        for shown in ["one", "two"] {
            share.show(shown);
            let (src, mut result) = (Library::one(&share.root()), SyncResult::default());
            let library = HashMap::new();
            let mut planning = Planning::new(&config, &cat, &src, &library, None, &mut result);
            planning.selection.include = vec![crate::selection::Rule::Playlist {
                playlist: "library".into(),
                name: "Mix".into(),
                id: String::new(),
            }];
            planning.budget = 0;
            planning.add_playlist_tracks(None);
            let added = planning.plan.extra_files.iter().map(|e| &e.rel_path);
            let added: Vec<_> = added.collect();
            assert_eq!(added, ["Other/Album/1.flac"], "{shown}");
        }
    }
}
