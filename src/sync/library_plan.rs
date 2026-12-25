//! Which of the library's music goes on the player: makes a [`LibraryPlan`].

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::config::{fnv64, AppConfig};
use super::index::{library_problem, no_music, resolve_source_folders, source_files_from_catalog};
use super::ipod::device_playlist_refs;
use super::plan::{DeviceScan, FileEntry, LibraryPlan, RemotePlaylist};
use super::result::SyncResult;
use super::zune::{keep_zune_matched, zune_cost, zune_reconvert};
use crate::catalog::Catalog;
use crate::ipod::device::ipod_layout;
use crate::playlists::{library_playlist_files, playlist_tracks, IpodPlan, MANAGED_PLAYLISTS};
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
    let src = config.source_dir();
    let playlists = config.playlist_dir();
    if let Some(why) = library_problem(config) {
        result.log(why);
        return None;
    }
    if let Some(cb) = progress.as_mut() {
        cb("Planning: listing albums…", 0, 0);
    }
    let mut source_artists = resolve_source_folders(&src);
    let excluded = config.excluded_albums();
    source_artists.retain(|f| {
        !excluded
            .iter()
            .any(|e| storage::fold_rel(e) == storage::fold_rel(f))
    });
    let mut source_files = source_files_from_catalog(cat, &src, &source_artists);
    if source_artists
        .iter()
        .any(|f| source_files.get(f).map(|v| v.is_empty()).unwrap_or(true))
        && source_files.values().all(|v| v.is_empty())
    {
        // empty catalog: walk folders
        let twins = cat.case_twins(&src);
        let known = |f: &&String| !twins.iter().any(|t| t.holds(&storage::fold_rel(f)));
        for folder in source_artists.iter().filter(known) {
            let tree = storage::walk_files(&storage::join(&src, &[folder]), false);
            source_files.insert(
                folder.clone(),
                tree.into_iter()
                    .map(|(rel, size, mtime)| FileEntry {
                        rel_path: storage::join(folder, &[&rel]),
                        size,
                        mtime,
                        content_key: String::new(),
                    })
                    .collect(),
            );
        }
    }
    source_artists.retain(|f| source_files.get(f).is_some_and(|v| !v.is_empty()));
    // whatever is chosen, a library without music would clear the player
    if source_artists.is_empty() {
        result.log(no_music(&src));
        return None;
    }
    let dest_drive = config.dest_drive();
    let dest_label = if config.dest_is_internal() {
        "Internal"
    } else {
        "SD Card"
    };
    // Zune: its free space is the budget, and what is on it costs nothing (it
    // stores converted files, whose sizes the catalog doesn't know)
    let held = if config.is_zune() {
        0
    } else {
        device_scans
            .get(&dest_drive)
            .map(|s| s.total_size())
            .unwrap_or(0)
    };
    // podcasts have their space first
    let budget = crate::podcast::sync::music_budget(config, config.dest_budget_bytes(held));
    let lossless = config.zune_lossless();
    result.log(format!(
        "Destination: {dest_label} ({dest_drive}), budget {}",
        format::human_size(budget)
    ));
    let mut used = 0u64;
    let mut plan = LibraryPlan {
        source_artists: source_artists.clone(),
        source_files: source_files.clone(),
        short_names: config.ipod_short_names(),
        ..LibraryPlan::default()
    };
    let mut folder_sizes: Vec<(String, u64)> = source_artists
        .iter()
        .map(|f| {
            (
                f.clone(),
                source_files
                    .get(f)
                    .map(|v| v.iter().map(|e| e.size).sum())
                    .unwrap_or(0),
            )
        })
        .collect();
    if config.is_zune() {
        let _span = crate::trace::span("sync.zune_cost_folders");
        let on_zune = device_scans.get(&dest_drive);
        for (folder, size) in folder_sizes.iter_mut() {
            *size = source_files
                .get(folder)
                .map(|v| {
                    v.iter()
                        .map(|e| zune_cost(cat, &src, e, on_zune, lossless))
                        .sum()
                })
                .unwrap_or(0);
        }
    }
    folder_sizes.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    let sample = config.sample_bytes();
    let selection = config.selection();
    let selecting = !selection.is_default();
    if selecting {
        if sample > 0 {
            result.log("sample_gb is not used while music is chosen for this player");
        }
        let on_zune = device_scans.get(&dest_drive);
        let zune = config.is_zune();
        let cost = |e: &FileEntry| {
            if zune {
                zune_cost(cat, &src, e, on_zune, lossless)
            } else {
                e.size
            }
        };
        add_selection(
            &selection,
            &source_files,
            &playlists,
            &src,
            config.is_ipod(),
            budget,
            &cost,
            &mut used,
            &mut plan,
            result,
        );
    } else if sample > 0 {
        let cap = if budget > 0 {
            sample.min(budget)
        } else {
            sample
        };
        add_album_sample(
            &source_files,
            cap,
            config.sample_seed(),
            &mut used,
            &mut plan,
            result,
        );
    }
    if config.is_zune() && !selecting {
        // on the Zune already, so they cost nothing (`zune_cost`)
        keep_zune_matched(config, cat, &source_files, &mut plan, result);
    }
    for (folder, size) in folder_sizes
        .into_iter()
        .filter(|_| sample == 0 && !selecting)
    {
        if used + size > budget && budget > 0 {
            result.artists_skipped += 1;
            result.log(format!(
                "Skipping {folder}: {} exceeds remaining {dest_label} capacity.",
                format::human_size(size)
            ));
            continue;
        }
        used += size;
        plan.assignments.insert(folder.clone(), dest_drive.clone());
        if config.dest_is_internal() {
            result.artists_internal += 1;
        } else {
            result.artists_sd += 1;
        }
        result.log(format!(
            "{folder} -> {dest_label} ({})",
            format::human_size(size)
        ));
        if let Some(files) = source_files.get(&folder) {
            for e in files {
                plan.desired_files.insert(e.rel_path.clone());
            }
        }
    }
    if config.is_zune() {
        let room = if budget > 0 {
            budget.saturating_sub(used)
        } else {
            u64::MAX
        };
        plan.reconvert = zune_reconvert(config, cat, &src, &plan, room, result);
    }
    if config.is_ipod() {
        add_playlist_tracks(
            &selection,
            cat,
            &src,
            &playlists,
            playlists_first,
            &dest_drive,
            budget,
            &mut used,
            &mut plan,
            result,
        );
    }
    let desired_fold: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
    if Path::new(&playlists).is_dir() {
        // an empty folder may be a drive that is not mounted: forget nothing
        plan.library_playlists_read = !library_playlist_files(&playlists).is_empty();
        let playlist_files: Vec<_> = fs::read_dir(&playlists)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let lower = name.to_string_lossy().to_ascii_lowercase();
                storage::is_playlist(&lower)
                    && !MANAGED_PLAYLISTS.contains(&lower.as_str())
                    && selection.wants_library_playlist(&name.to_string_lossy())
            })
            .collect();
        let total = playlist_files.len() as u64;
        if let Some(cb) = progress.as_mut() {
            cb("Planning: matching playlists", 0, total.max(1));
        }
        for (index, entry) in playlist_files.iter().enumerate() {
            if let Some(cb) = progress.as_mut() {
                if index == 0 || (index + 1) % 8 == 0 || index + 1 == playlist_files.len() {
                    cb(
                        "Planning: matching playlists",
                        (index + 1) as u64,
                        total.max(1),
                    );
                }
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let tracks = playlist_tracks(&entry.path(), &src);
            let kept: Vec<String> = tracks
                .into_iter()
                .filter(|t| desired_fold.contains(&storage::fold_rel(t)))
                .collect();
            if kept.is_empty() {
                continue;
            }
            plan.playlist.insert(name.clone(), kept);
            plan.playlist_drive.insert(name, dest_drive.clone());
        }
    }
    if !config.is_ipod() {
        add_remote_playlists(&selection, &src, &desired_fold, &mut plan, result);
    }
    Some(plan)
}

/// Walkman: the Navidrome playlists its selection chose, from the playlist
/// cache, with only the tracks this sync puts on the player.
fn add_remote_playlists(
    selection: &crate::selection::Selection,
    src: &str,
    desired_fold: &HashSet<String>,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    use crate::playlists::{Hidden, Origin, RemoteCache};
    let cache = RemoteCache::load_matched(src);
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
fn add_album_sample(
    source_files: &HashMap<String, Vec<FileEntry>>,
    cap: u64,
    seed: u64,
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
        if bytes + size > cap {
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

/// The music chosen for this player (`selection` in its profile), most specific
/// choices first so a budget cuts whole-artist choices before single tracks.
#[allow(clippy::too_many_arguments)]
fn add_selection(
    sel: &crate::selection::Selection,
    source_files: &HashMap<String, Vec<FileEntry>>,
    playlist_dir: &str,
    src: &str,
    ipod: bool,
    budget: u64,
    // what a file takes on the player (a Zune's converted files are smaller)
    cost: &dyn Fn(&FileEntry) -> u64,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let _span = crate::trace::span("sync.add_selection");
    use crate::selection::{resolve, LibraryPlaylist, Reason};
    let library: Vec<FileEntry> = source_files.values().flatten().cloned().collect();
    let lists: Vec<LibraryPlaylist> = if Path::new(playlist_dir).is_dir() {
        library_playlist_files(playlist_dir)
            .into_iter()
            .map(|f| LibraryPlaylist {
                name: f
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                tracks: playlist_tracks(&f, src),
                ..LibraryPlaylist::default()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut lists = lists;
    lists.extend(crate::playlists::RemoteCache::load_matched(src).resolver_lists());
    let mut liked: HashSet<String> = HashSet::new();
    if sel.likes {
        let index = crate::likes::LibraryIndex::from_catalog(src);
        let state = crate::likes::State::load(&crate::paths::likes_state_path());
        let tracks = index.liked_tracks(&state);
        result.log(format!(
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
        let size = cost(&entry);
        if budget > 0 && *used + size > budget {
            let label = reason.describe();
            match cut.iter_mut().find(|(l, _)| *l == label) {
                Some((_, n)) => *n += 1,
                None => cut.push((label, 1)),
            }
            continue;
        }
        *used += size;
        bytes += size;
        files += 1;
        if reason != Reason::Library {
            plan.why
                .insert(storage::fold_rel(&entry.rel_path), reason.describe());
        }
        if ipod && liked.contains(&storage::fold_rel(&entry.rel_path)) {
            // the iPod's Liked Songs names it: a likes apply copies it at once
            let device = plan.device_rel(&entry.rel_path);
            plan.playlist_refs.insert(storage::fold_rel(&device));
        }
        plan.desired_files.insert(entry.rel_path.clone());
        plan.extra_files.push(entry);
    }
    result.log(format!(
        "Music on this player: {} — {files} file(s), {}",
        sel.summary(),
        format::human_size(bytes)
    ));
    for (rule, n) in &resolved.counts {
        if *n > 0 {
            result.log(format!("  + {}: {n} file(s)", rule.describe()));
        }
    }
    for rule in &resolved.unresolved {
        result.log(format!(
            "  ! {}: matches nothing in the library (moved or deleted?)",
            rule.describe()
        ));
    }
    for rule in &resolved.deferred {
        result.log(format!(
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
        result.artists_skipped += 1;
        result.log(format!("  over budget: {n} file(s) from {label} left out"));
    }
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

/// iPod: the library tracks that playlists will reference on the device (the
/// library playlists, `/Playlists`, and playlists in the music folder such as
/// AudioMuse mixes) join the plan even when their folder was excluded or did
/// not fit, so no playlist points at a missing file. Not Liked Songs: the likes
/// sync writes it unasked, so liked tracks go on only when something else
/// chooses them or the selection's `likes` is on (`add_selection`).
#[allow(clippy::too_many_arguments)]
fn add_playlist_tracks(
    selection: &crate::selection::Selection,
    cat: &Catalog,
    src: &str,
    playlist_dir: &str,
    playlists_first: Option<&IpodPlan>,
    dest: &str,
    budget: u64,
    used: &mut u64,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let mut refs: Vec<String> = Vec::new();
    // library playlists left out of this player's selection, by name: their
    // tracks are not pulled in, and their old copy on the iPod is removed
    let mut left_out: HashSet<String> = HashSet::new();
    if Path::new(playlist_dir).is_dir() {
        for file in library_playlist_files(playlist_dir) {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if selection.wants_library_playlist(&name) {
                refs.extend(playlist_tracks(&file, src));
            } else {
                left_out.insert(playlist_stem(&name));
            }
        }
    }
    if let Some((root, folder)) = ipod_layout(dest) {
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
    let twins = cat.case_twins(src);
    // library files by path, and by the short name they get on an iPod
    let all: Vec<FileEntry> = source_files_from_catalog(cat, src, &resolve_source_folders(src))
        .into_values()
        .flatten()
        .collect();
    let by_fold: HashMap<String, &FileEntry> = all
        .iter()
        .map(|e| (storage::fold_rel(&e.rel_path), e))
        .collect();
    let by_short: HashMap<String, &FileEntry> = if plan.short_names {
        all.iter()
            .map(|e| (storage::fold_rel(&plan.device_rel(&e.rel_path)), e))
            .collect()
    } else {
        HashMap::new()
    };
    let desired: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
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
                known.then(|| source_entry(src, r)).flatten()
            });
        // the path a playlist will name on the device
        let device = match &entry {
            Some(e) => plan.device_rel(&e.rel_path),
            None if plan.short_names && !crate::ipod::is_short_layout(r) => {
                crate::ipod::short_path(r)
            }
            None => r.clone(),
        };
        plan.playlist_refs.insert(storage::fold_rel(&device));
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
        if budget > 0 && *used + entry.size > budget {
            over += 1;
            continue;
        }
        *used += entry.size;
        plan.desired_files.insert(entry.rel_path.clone());
        plan.extra_files.push(entry);
        added += 1;
    }
    if added > 0 {
        result.log(format!(
            "Playlists: {added} track(s) from outside the synced folders"
        ));
    }
    if over > 0 {
        result.log(format!(
            "Playlists: {over} track(s) skipped, over the iPod's budget"
        ));
    }
    if absent > 0 {
        result.log(format!(
            "Playlists: {absent} track(s) are not in the library (kept as they are)"
        ));
    }
}

/// A library file found on disk (the catalog has not indexed it yet).
fn source_entry(src: &str, rel: &str) -> Option<FileEntry> {
    let path = Path::new(src).join(rel.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR));
    let name = path.file_name()?.to_str()?;
    if !storage::is_audio(name) {
        return None;
    }
    let md = fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let mtime = clock::modified(&md).as_secs_f64();
    Some(FileEntry {
        // as the catalog writes it
        rel_path: rel.replace('\\', "/"),
        size: md.len(),
        mtime,
        content_key: String::new(),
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
            add_album_sample(&files, 1_000, seed, &mut used, &mut plan, &mut result);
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
        let mut selection = crate::selection::Selection::default();
        selection.include = vec![crate::selection::Rule::Playlist {
            playlist: "library".into(),
            name: "Mix".into(),
            id: String::new(),
        }];
        let mut cat = Catalog::open(Some(&share.path("cat.sqlite"))).unwrap();
        cat.refresh_source(&share.root(), RefreshOpts::default(), None);
        for shown in ["one", "two"] {
            share.show(shown);
            let mut plan = LibraryPlan::default();
            add_playlist_tracks(
                &selection,
                &cat,
                &share.root(),
                &lists.to_string_lossy(),
                None,
                "",
                0,
                &mut 0,
                &mut plan,
                &mut SyncResult::default(),
            );
            let added: Vec<_> = plan.extra_files.iter().map(|e| &e.rel_path).collect();
            assert_eq!(added, ["Other/Album/1.flac"], "{shown}");
        }
    }
}
