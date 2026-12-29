//! Compares the library with the player: the plan, and what is on the player that
//! it no longer has.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::config::AppConfig;
use super::index::{case_twin_warnings, device_scan_from_catalog, index_zune, mark_drive};
use super::library_plan::build_library_plan;
use super::plan::{DeviceScan, FileEntry, LibraryPlan, ScanReport};
use super::result::SyncResult;
use crate::catalog::{self, Catalog, FileRow, RefreshOpts};
use crate::ipod::device::ipod_layout;
use crate::manifest::Manifest;
use crate::playlists::IpodPlan;
use crate::storage;
use crate::util::ProgressFn;

/// The files this report would remove that `confirmed` (the folded paths the
/// user was shown) does not have. Files the system makes, such as `._` ones,
/// don't count: new ones turn up at any time.
pub fn unconfirmed_removals(report: &ScanReport, confirmed: &HashSet<String>) -> Vec<String> {
    report
        .stale_files
        .iter()
        .filter(|rel| {
            let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
            !storage::is_ignored_name(name) && !confirmed.contains(&storage::fold_rel(rel))
        })
        .cloned()
        .collect()
}

/// Take out of `stale` the files that may still be in the library, in one of
/// two folders this computer cannot tell apart: the index not having them says
/// nothing. `names` has the library path of files with short names (iPod).
fn keep_case_twins(
    twins: &[storage::CaseTwins],
    config: &AppConfig,
    library: &HashSet<String>,
    names: &HashMap<String, String>,
    stale: &mut Vec<String>,
) -> HashSet<String> {
    let mut kept = HashSet::new();
    if twins.is_empty() {
        return kept;
    }
    let selection = config.selection();
    let excluded = config.excluded_albums();
    let wanted: Vec<&storage::CaseTwins> = twins
        .iter()
        .filter(|t| selection.may_choose_in(t))
        .filter(|t| !excluded.iter().any(|e| t.holds(&storage::fold_rel(e))))
        .collect();
    stale.retain(|rel| {
        let device = storage::fold_rel(rel);
        let song = names.get(&device).map(|name| storage::fold_rel(name));
        let song = song.unwrap_or_else(|| device.clone());
        let keep = !library.contains(&song) && wanted.iter().any(|t| t.holds(&song));
        if keep {
            kept.insert(device);
        }
        !keep
    });
    kept
}

/// What [`build_scan_report`] walks before planning from the catalog.
#[derive(Clone, Copy, Debug)]
pub struct ScanOpts {
    /// Walk the library (fast: only folders that changed). Without it the
    /// library walk happens only when the catalog has no library yet.
    pub library: bool,
    /// Walk the player even when the catalog already has it.
    pub dest: bool,
}

impl ScanOpts {
    /// Open from the catalog: what the app does on launch.
    pub const CATALOG: Self = Self {
        library: false,
        dest: false,
    };
    /// Before copying: the plan must match the disk.
    pub const BEFORE_SYNC: Self = Self {
        library: true,
        dest: true,
    };
}

/// Lists the active Zune into the catalog when `walk` asks for it or the
/// catalog has never seen it. True when it was listed now, and why when that
/// failed.
fn scan_zune(
    cat: &mut Catalog,
    config: &AppConfig,
    plugged_in: bool,
    walk: bool,
    result: &mut SyncResult,
    progress: ProgressFn,
) -> Result<bool, String> {
    let root = config.internal_drive();
    if !plugged_in {
        result.log("Zune: not plugged in — showing what the catalog knows");
        return Ok(false);
    }
    if !walk && cat.volume_for_root(catalog::KIND_INTERNAL, &root).is_some() {
        progress("Zune: using catalog", 0, 0);
        return Ok(false);
    }
    index_zune(cat, &config.library(), &root, result, progress).map(|()| true)
}

/// The pictures and `.nfo` files of these, by folded rel.
fn companions_among<'a>(files: impl Iterator<Item = (&'a String, u64)>) -> HashMap<String, u64> {
    let name = |rel: &'a str| rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    files
        .filter(|(rel, _)| storage::is_companion(name(rel)))
        .map(|(rel, size)| (storage::fold_rel(rel), size))
        .collect()
}

pub fn build_scan_report(config: &AppConfig, opts: ScanOpts, progress: ProgressFn) -> ScanReport {
    build_scan_report_with(config, None, opts, progress)
}

/// [`build_scan_report`] for an iPod that gets `playlists` before its music.
pub(super) fn build_scan_report_with(
    config: &AppConfig,
    playlists: Option<&IpodPlan>,
    opts: ScanOpts,
    progress: ProgressFn,
) -> ScanReport {
    let _span = crate::trace::span("sync.build_scan_report");
    let dest_walk = opts.dest;
    let mut report = ScanReport::default();
    let mut cat = match Catalog::open(None) {
        Ok(c) => c,
        Err(e) => {
            report.result.log(format!("catalog: {e}"));
            return report;
        }
    };
    let library = config.library();
    let library_known = library.is_indexed(&cat);
    if opts.library || !library_known {
        progress("Indexing library...", 0, 0);
        let _ = library.refresh(
            &mut cat,
            RefreshOpts {
                walk: true,
                // a folder just added: without tags, its songs that are on a
                // Zune already would not be known there, and be sent again
                enrich: !library_known && library.folders().len() > 1,
                fast: true,
            },
            &mut |folder, i, t| {
                progress(&format!("library: {folder}"), i as u64, t as u64);
            },
        );
        report.library_walked = true;
    } else {
        progress("library: using catalog", 0, 0);
    }
    for src in library.folders() {
        report.twin_warnings.extend(case_twin_warnings(&cat, src));
    }
    report.doubles = library.doubles(&cat);

    let mut dest_walked = false;
    let mut dest_refreshed = false;
    let mut unlisted = None;
    // A Zune has no files to walk: its tracks are listed over MTP instead.
    let player_roots = if config.is_zune() {
        let plugged_in = storage::isdir(&config.internal_drive());
        match scan_zune(
            &mut cat,
            config,
            plugged_in,
            dest_walk,
            &mut report.result,
            progress,
        ) {
            Ok(listed) => dest_walked = listed,
            Err(why) => unlisted = Some(why),
        }
        Vec::new()
    } else {
        vec![
            ("internal", config.internal_drive(), catalog::KIND_INTERNAL),
            ("sd", config.sd_drive(), catalog::KIND_SD),
        ]
    };
    for (label, root, kind) in player_roots {
        if root.is_empty() {
            continue;
        }
        if let Some(why) = config.refusal_for(&root) {
            report.result.log(format!("{label}: {why}"));
            continue;
        }
        let (ok, reason) = cat.confirm_live(kind, &root);
        if !ok {
            report.result.log(format!("{label}: {reason}"));
            continue;
        }
        let skip = !dest_walk && cat.should_skip_dest_walk(kind, &root);
        if skip {
            progress(&format!("{label}: using catalog"), 0, 0);
            continue;
        }
        progress(&format!("Indexing Walkman {label}..."), 0, 0);
        let stats = cat.refresh_dest(
            &root,
            kind,
            RefreshOpts {
                walk: true,
                enrich: false,
                fast: false,
            },
            Some(&mut |folder, i, t| {
                progress(&format!("{label}: {folder}"), i as u64, t as u64);
            }),
        );
        if let Some(why) = stats.failed {
            let why = format!("The player could not be listed: {why}.");
            report.result.log(format!("{label}: {why}"));
            unlisted = Some(why);
            continue;
        }
        mark_drive(config, &root);
        if storage::fold_path(&root) == storage::fold_path(&config.dest_drive()) {
            dest_walked = true;
            dest_refreshed = true;
        }
    }
    if unlisted.is_none() {
        // before anything is compared with it
        let record = storage::know_record(&config.dest_drive());
        unlisted = record.err().map(|e| format!("Nothing is planned: {e}."));
    }
    report.dest_walked = dest_walked || (dest_walk && unlisted.is_none());
    report.catalog_coverage = cat.coverage(&config.internal_drive(), &config.sd_drive());
    report
        .catalog_coverage
        .insert(catalog::KIND_SOURCE.to_string(), library.volume(&cat));
    report.device_scans.insert(
        config.internal_drive(),
        device_scan_from_catalog(&cat, catalog::KIND_INTERNAL, &config.internal_drive()),
    );
    report.device_scans.insert(
        config.sd_drive(),
        device_scan_from_catalog(&cat, catalog::KIND_SD, &config.sd_drive()),
    );
    let leftovers = match dest_refreshed {
        true => storage::walk_dest_unwanted(&config.dest_drive()),
        false => Vec::new(),
    };
    if config.kind().is_walkman() {
        let dest = config.dest_drive();
        if let Some(scan) = report.device_scans.get_mut(&dest) {
            scan.companions = match dest_refreshed {
                true => companions_among(leftovers.iter().map(|(rel, size)| (rel, *size))),
                // not walked now: those a sync put there
                false => companions_among(
                    Manifest::load(&dest)
                        .records()
                        .map(|(rel, record)| (rel, record.copy_size)),
                ),
            };
        }
    }
    // a plan made without the songs on it would send them all again
    if let Some(why) = unlisted {
        report.blocked = why;
        return report;
    }
    // a plan for a place that may not be written to would only mislead. One
    // for no player at all shows what is in the library
    if let Some(why) = config.refusal_for(&config.dest_drive()) {
        report.result.log(why.clone());
        report.blocked = why;
        return report;
    }
    progress("Planning from catalog...", 0, 0);
    report.plan = build_library_plan(
        config,
        playlists,
        &mut report.result,
        &report.device_scans,
        &cat,
        Some(progress),
    );
    if report.plan.is_none() {
        report.blocked = report.result.logs.last().cloned().unwrap_or_default();
    }
    if let Some(plan) = &report.plan {
        report.source_total_bytes = plan.source_files.values().flatten().map(|e| e.size).sum();
        let dest = config.dest_drive();
        if let Some(scan) = report.device_scans.get(&dest) {
            // iPod: a short-named file is this app's when the manifest records
            // copying it, or it is the short name of a library file
            let (manifest, short_names) = if config.ipod_short_names() {
                let shorts: HashMap<String, String> = library
                    .rows(&cat)
                    .into_iter()
                    .map(|r| (storage::fold_rel(&crate::ipod::short_path(&r.rel)), r.rel))
                    .collect();
                (Manifest::load(&dest), shorts)
            } else {
                (Manifest::default(), HashMap::new())
            };
            let owned = |folded: &str| {
                short_names.contains_key(folded) || manifest.lookup(folded).is_some()
            };
            collect_stale_files(plan, scan, &owned, &mut report.stale_files, progress);
            let in_library: HashMap<String, FileRow> = library
                .rows(&cat)
                .into_iter()
                .map(|r| (storage::fold_rel(&r.rel), r))
                .collect();
            let tags = if config.is_ipod() {
                name_orphans(
                    &dest,
                    &report.stale_files,
                    &short_names,
                    &mut report.device_names,
                )
            } else {
                HashMap::new()
            };
            let mut song_names = report.device_names.clone();
            song_names.extend(short_names.clone());
            report.kept_twins = keep_case_twins(
                &library.case_twins(&cat),
                config,
                &in_library.keys().cloned().collect(),
                &song_names,
                &mut report.stale_files,
            );
            if config.is_ipod() {
                let moves = match_moved_files(
                    config,
                    plan,
                    scan,
                    &report.stale_files,
                    &short_names,
                    &tags,
                    &in_library,
                    &manifest,
                );
                report.device_names.extend(short_names);
                if let Some(plan) = report.plan.as_mut() {
                    plan.moves = moves;
                }
            }
        }
        if !leftovers.is_empty() {
            // with the folders they are in, for the artist's pictures
            let kept_albums: HashSet<String> = report
                .kept_twins
                .iter()
                .flat_map(|r| {
                    std::iter::successors(Some(parent_folder(r)), |f| Some(parent_folder(f)))
                        .take_while(|f| !f.is_empty())
                })
                .collect();
            let planned: HashSet<String> = (report.plan.iter())
                .flat_map(|plan| {
                    let new = plan.companions.iter().map(|e| &e.rel_path);
                    // and older ones that stay, for want of room
                    new.chain(&plan.desired_files)
                })
                .map(|rel| storage::fold_rel(rel))
                .collect();
            let already: HashSet<String> = report
                .stale_files
                .iter()
                .map(|s| storage::fold_rel(s))
                .collect();
            // without the library's, those on the player cannot be told to be
            // left over
            let known = (library.folders().iter()).all(|src| cat.knows_companions(src));
            for (rel, _) in leftovers {
                let name = rel.rsplit(['/', '\\']).next().unwrap_or(&rel);
                if !known && config.kind().is_walkman() && storage::is_companion(name) {
                    continue;
                }
                if planned.contains(&storage::fold_rel(&rel)) {
                    continue;
                }
                // the cover art and such of an album that is kept
                let album = parent_folder(&rel);
                if !album.is_empty() && kept_albums.contains(&album) {
                    continue;
                }
                if already.contains(&storage::fold_rel(&rel)) {
                    continue;
                }
                report.stale_files.push(rel);
            }
        }
        if config.keep_existing() && !report.stale_files.is_empty() {
            report.result.log(format!(
                "Keeping {} file(s) not in the plan (keep_existing)",
                report.stale_files.len()
            ));
            report.stale_files.clear();
        }
    }
    report
}

/// The folder a file is in, folded; empty for one at the top.
fn parent_folder(rel: &str) -> String {
    let folded = storage::fold_rel(rel);
    folded
        .rsplit_once('/')
        .map(|(folder, _)| folder.to_string())
        .unwrap_or_default()
}

/// Library-style names for stale iPod `Fnn/` files that no library file
/// maps to (its library file was renamed or deleted): `Artist/Album/Title`
/// from the tags the iPod cache keeps, else under "Other files on the iPod".
/// Returns the cached tags of those files (folded device rel -> tags).
fn name_orphans(
    dest: &str,
    stale: &[String],
    library: &HashMap<String, String>,
    names: &mut HashMap<String, String>,
) -> HashMap<String, crate::ipod::tags::TagInfo> {
    let orphans: Vec<&String> = stale
        .iter()
        .filter(|r| {
            crate::ipod::is_short_layout(&r.replace('\\', "/"))
                && !library.contains_key(&storage::fold_rel(r))
        })
        .collect();
    if orphans.is_empty() {
        return HashMap::new();
    }
    let mut tagged: HashMap<String, crate::ipod::tags::TagInfo> = HashMap::new();
    if let Some((root, folder)) = ipod_layout(dest) {
        let path = root.join(crate::ipod::CACHE_PATH);
        // read only: the copy is dropped, never saved back
        if let Some(rows) = path
            .is_file()
            .then(|| crate::ipod::cache::Cache::open(&path).ok()?.rows().ok())
            .flatten()
        {
            let prefix = format!("{}/", storage::fold_rel(&folder));
            for row in rows.into_values() {
                let (Some(tags), Some(inner)) = (
                    row.tags,
                    storage::fold_rel(&row.path)
                        .strip_prefix(&prefix)
                        .map(str::to_string),
                ) else {
                    continue;
                };
                tagged.insert(inner, tags);
            }
        }
    }
    let clean = |s: &str| s.trim().replace(['/', '\\'], "-");
    for rel in orphans {
        let fold = storage::fold_rel(rel);
        let name = tagged
            .get(&fold)
            .and_then(|t| {
                let artist = if t.album_artist.trim().is_empty() {
                    &t.artist
                } else {
                    &t.album_artist
                };
                let (artist, album, title) = (clean(artist), clean(&t.album), clean(&t.title));
                (!artist.is_empty()).then(|| {
                    let album = if album.is_empty() {
                        "Unknown album".into()
                    } else {
                        album
                    };
                    let title = if title.is_empty() {
                        rel.rsplit(['/', '\\']).next().unwrap_or(rel).to_string()
                    } else {
                        title
                    };
                    format!("{artist}/{album}/{title}")
                })
            })
            .unwrap_or_else(|| format!("Other files on the iPod/{}", rel.replace('\\', "/")));
        names.insert(fold, name);
    }
    let wanted: HashSet<String> = names.keys().cloned().collect();
    tagged.retain(|k, _| wanted.contains(k));
    tagged
}

/// iPod: pair library files the plan wants but the player lacks with stale
/// files this app copied whose library file is gone: the same song moved or
/// renamed in the library. Copies are byte for byte, so a pair has the same
/// size and type and, where both are known, the same content key, or title
/// and album. Only one-to-one pairs count. Returns folded library rel ->
/// device rel.
#[allow(clippy::too_many_arguments)]
fn match_moved_files(
    config: &AppConfig,
    plan: &LibraryPlan,
    scan: &DeviceScan,
    stale: &[String],
    library_names: &HashMap<String, String>,
    orphan_tags: &HashMap<String, crate::ipod::tags::TagInfo>,
    library: &HashMap<String, FileRow>,
    manifest: &Manifest,
) -> HashMap<String, String> {
    let mut moves = HashMap::new();
    if config.keep_existing() {
        return moves;
    }
    let ext = |rel: &str| {
        rel.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let fold = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    // (size, type) -> orphans on the player
    let mut orphans: HashMap<(u64, String), Vec<&String>> = HashMap::new();
    for rel in stale {
        let key = storage::fold_rel(rel);
        if !crate::ipod::is_short_layout(&rel.replace('\\', "/"))
            || library_names.contains_key(&key)
        {
            continue;
        }
        if let Some((size, _)) = scan.lookup(rel) {
            orphans.entry((size, ext(rel))).or_default().push(rel);
        }
    }
    if orphans.is_empty() {
        return moves;
    }
    let dest = storage::fold_path(&config.dest_drive());
    let mut wanted: Vec<&FileEntry> = plan
        .assignments
        .iter()
        .filter(|(_, drive)| storage::fold_path(drive) == dest)
        .filter_map(|(folder, _)| plan.source_files.get(folder))
        .flatten()
        .chain(&plan.extra_files)
        .filter(|e| scan.lookup(&plan.device_rel(&e.rel_path)).is_none())
        .collect();
    wanted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let mut by_kind: HashMap<(u64, String), Vec<&FileEntry>> = HashMap::new();
    for e in wanted {
        by_kind
            .entry((e.size, ext(&e.rel_path)))
            .or_default()
            .push(e);
    }
    let same = |e: &FileEntry, rel: &str| -> Option<bool> {
        let held = manifest
            .lookup(rel)
            .map(|r| r.content_key.as_str())
            .unwrap_or("");
        let held = scan
            .content_keys
            .get(&storage::fold_rel(rel))
            .map(String::as_str)
            .unwrap_or(held);
        if !e.content_key.is_empty() && !held.is_empty() {
            return Some(e.content_key == held);
        }
        let row = library.get(&storage::fold_rel(&e.rel_path))?;
        let tags = orphan_tags.get(&storage::fold_rel(rel))?;
        let (title, album) = (fold(&row.title), fold(&row.album));
        if title.is_empty() {
            return None;
        }
        Some(title == fold(&tags.title) && album == fold(&tags.album))
    };
    for (kind, held) in &orphans {
        let Some(entries) = by_kind.get(kind) else {
            continue;
        };
        if held.len() == 1 && entries.len() == 1 {
            // the only song of this exact size and type on each side
            if same(entries[0], held[0]) != Some(false) {
                moves.insert(storage::fold_rel(&entries[0].rel_path), held[0].clone());
            }
            continue;
        }
        // several of one size: only a pair that is each other's sole match
        let pairs: Vec<(&FileEntry, &String)> = entries
            .iter()
            .flat_map(|e| held.iter().map(move |h| (*e, *h)))
            .filter(|(e, h)| same(e, h) == Some(true))
            .collect();
        for (e, h) in &pairs {
            let unique = pairs
                .iter()
                .filter(|(e2, h2)| std::ptr::eq(*e2, *e) || h2 == h)
                .count()
                == 1;
            if unique {
                moves.insert(storage::fold_rel(&e.rel_path), (*h).clone());
            }
        }
    }
    moves
}

/// `app_owned` says whether an iPod `Fnn/` file was copied there by this app
/// (others, such as Finder's, are never swept).
pub(super) fn collect_stale_files(
    plan: &LibraryPlan,
    scan: &DeviceScan,
    app_owned: &dyn Fn(&str) -> bool,
    stale: &mut Vec<String>,
    progress: ProgressFn,
) {
    let desired_fold: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(&plan.device_rel(d)))
        .collect();
    let mut orig_by_fold: HashMap<String, String> = HashMap::new();
    for rels in scan.artist_files.values() {
        for rel in rels {
            orig_by_fold
                .entry(storage::fold_rel(rel))
                .or_insert_with(|| rel.clone());
        }
    }
    let total = scan.files.len() as u64;
    progress("Planning: stale files", 0, total.max(1));
    for (index, folded) in scan.files.keys().enumerate() {
        if index == 0 || (index + 1) % 1024 == 0 || index + 1 == scan.files.len() {
            progress("Planning: stale files", (index + 1) as u64, total.max(1));
        }
        // a playlist on the device still names it (iPod): keep it
        if desired_fold.contains(folded) || plan.playlist_refs.contains(folded) {
            continue;
        }
        // `Fnn/` songs may be Finder's: only sweep the ones this app copied
        if crate::ipod::is_short_layout(&folded.replace('\\', "/")) && !app_owned(folded) {
            continue;
        }
        let orig = orig_by_fold
            .get(folded)
            .cloned()
            .unwrap_or_else(|| folded.clone());
        let name = Path::new(&orig)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let nested = Path::new(&orig).components().count() > 1;
        if storage::is_playlist(name) && !nested {
            continue;
        }
        stale.push(orig);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::diff::classify_plan_diff;
    use crate::sync::jobs::build_copy_jobs;
    use crate::sync::plan::CopyOp;
    use crate::sync::tests::{sep, test_config};

    #[test]
    fn a_zune_that_cannot_be_listed_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&tmp.path().join("c.sqlite"))).unwrap();
        // on no USB port, so listing it fails
        let config = test_config("zune://no-such-zune", PlayerKind::Zune);
        let mut scan = |plugged_in, walk| {
            let mut result = SyncResult::default();
            let listed = scan_zune(
                &mut cat,
                &config,
                plugged_in,
                walk,
                &mut result,
                &mut |_, _, _| {},
            );
            (listed, result.logs)
        };
        for walk in [true, false] {
            let (listed, logs) = scan(true, walk);
            let why = listed.unwrap_err();
            assert!(why.contains("could not be listed"), "{why}");
            assert_eq!(logs, [why]);
            // unplugged, the Preview still shows what the catalog knows
            assert_eq!(scan(false, walk).0, Ok(false));
        }
    }

    #[test]
    fn ipod_moved_library_files_pair_with_their_old_copies() {
        use crate::ipod::{short_path, tags::TagInfo};
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("ipod");
        let dest_s = dest.to_string_lossy().into_owned();
        let config = test_config(&dest_s, PlayerKind::Ipod);
        let entry = |rel: &str, size: u64| FileEntry {
            rel_path: rel.into(),
            size,
            ..FileEntry::default()
        };
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("New".into(), dest_s.clone());
        plan.source_files.insert(
            "New".into(),
            vec![
                entry("New/A/solo.flac", 111), // the only 111-byte flac
                entry("New/A/one.flac", 222),  // two of 222 bytes: tags decide
                entry("New/A/two.flac", 222),
                entry("New/A/fresh.flac", 333), // nothing like it on the player
                entry("New/A/other.mp3", 444),  // type differs from the copy
            ],
        );
        let held = |rel: &str| short_path(rel);
        let (solo, one, two, mp3) = (
            held("Old/A/solo.flac"),
            held("Old/A/1.flac"),
            held("Old/A/2.flac"),
            held("Old/A/other.flac"),
        );
        let mut scan = DeviceScan::default();
        for (rel, size) in [(&solo, 111), (&one, 222), (&two, 222), (&mp3, 444)] {
            scan.files.insert(storage::fold_rel(rel), (size, 0.0));
        }
        let stale = vec![solo.clone(), one.clone(), two.clone(), mp3.clone()];
        let tag = |title: &str| TagInfo {
            title: title.into(),
            album: "A".into(),
            ..TagInfo::default()
        };
        let orphan_tags: HashMap<String, TagInfo> = [(&one, tag("One")), (&two, tag("Two"))]
            .into_iter()
            .map(|(k, t)| (storage::fold_rel(k), t))
            .collect();
        let row = |rel: &str, title: &str| {
            (
                storage::fold_rel(rel),
                FileRow {
                    rel: rel.into(),
                    title: title.into(),
                    album: "A".into(),
                    ..FileRow::default()
                },
            )
        };
        let library: HashMap<String, FileRow> =
            [row("New/A/one.flac", "One"), row("New/A/two.flac", "Two")]
                .into_iter()
                .collect();

        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &HashMap::new(),
            &orphan_tags,
            &library,
            &Manifest::default(),
        );
        let mut got: Vec<(String, String)> =
            moves.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        got.sort();
        let mut want = vec![
            ("new/a/one.flac".to_string(), one.clone()),
            ("new/a/solo.flac".to_string(), solo.clone()),
            ("new/a/two.flac".to_string(), two.clone()),
        ];
        want.sort();
        assert_eq!(got, want);

        // the copy job renames the old copy into place
        plan.moves = moves;
        let jobs = build_copy_jobs(
            &config,
            &plan,
            &HashMap::from([(config.dest_drive(), scan.clone())]),
        );
        let solo_job = jobs
            .iter()
            .find(|j| j.source_rel == "New/A/solo.flac")
            .unwrap();
        assert_eq!(solo_job.op, CopyOp::Adopt);
        assert_eq!(solo_job.adopt_from, storage::join(&dest_s, &[&solo]));
        assert_eq!(
            jobs.iter().filter(|j| j.op == CopyOp::Add).count(),
            2,
            "fresh and other.mp3 are copied"
        );

        // Preview: moved, not added and removed
        let diff = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            &dest_s,
            &jobs,
            &stale,
            &HashMap::new(),
        );
        assert_eq!(diff.moved, 3);
        assert_eq!(diff.add_files(), 2);
        assert_eq!(
            diff.remove_files(),
            1,
            "only the mp3-type orphan goes: {diff:?}"
        );
    }

    #[test]
    fn ipod_moves_need_agreeing_content_keys() {
        use crate::ipod::short_path;
        let config = test_config("/nowhere/ipod", PlayerKind::Ipod);
        let mut plan = LibraryPlan {
            short_names: true,
            ..LibraryPlan::default()
        };
        plan.assignments.insert("New".into(), config.dest_drive());
        plan.source_files.insert(
            "New".into(),
            vec![FileEntry {
                rel_path: "New/x.flac".into(),
                size: 5,
                content_key: "k1".into(),
                ..FileEntry::default()
            }],
        );
        let old = short_path("Old/x.flac");
        let mut scan = DeviceScan::default();
        scan.files.insert(storage::fold_rel(&old), (5, 0.0));
        scan.content_keys
            .insert(storage::fold_rel(&old), "k2".into());
        let stale = vec![old.clone()];
        let none = HashMap::new();
        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &none,
            &HashMap::new(),
            &HashMap::new(),
            &Manifest::default(),
        );
        assert!(moves.is_empty(), "same size, different song");
        scan.content_keys
            .insert(storage::fold_rel(&old), "k1".into());
        let moves = match_moved_files(
            &config,
            &plan,
            &scan,
            &stale,
            &none,
            &HashMap::new(),
            &HashMap::new(),
            &Manifest::default(),
        );
        assert_eq!(moves.get("new/x.flac"), Some(&old));
    }

    #[test]
    fn stale_pass_is_hashset_lookup() {
        let mut plan = LibraryPlan::default();
        plan.desired_files.insert(sep(&["Artist", "keep.flac"]));
        let mut scan = DeviceScan::default();
        let keep = sep(&["Artist", "Keep.flac"]);
        let drop = sep(&["Artist", "gone.flac"]);
        let playlist = sep(&["Playlists", "mood.m3u8"]);
        let root_list = "Mix.m3u8".to_string();
        scan.files.insert(storage::fold_rel(&keep), (1, 0.0));
        scan.files.insert(storage::fold_rel(&drop), (1, 0.0));
        scan.files.insert(storage::fold_rel(&playlist), (1, 0.0));
        scan.files.insert(storage::fold_rel(&root_list), (1, 0.0));
        scan.artist_files
            .insert("Artist".into(), vec![keep.clone(), drop.clone()]);
        scan.artist_files
            .insert("Playlists".into(), vec![playlist.clone()]);
        let mut stale = Vec::new();
        let mut notes = Vec::new();
        collect_stale_files(&plan, &scan, &|_| false, &mut stale, &mut |s, _, _| {
            notes.push(s.to_string())
        });
        let stale_set: HashSet<String> = stale.into_iter().collect();
        assert_eq!(
            stale_set,
            HashSet::from([drop, playlist]),
            "nested playlists are stale; root Mix.m3u8 is not"
        );
        assert!(notes.iter().any(|n| n.contains("Planning: stale files")));
    }

    #[test]
    fn an_ipod_keeps_songs_named_as_a_case_twin() {
        let twins = [storage::CaseTwins {
            names: vec!["CAKE".into(), "Cake".into()],
        }];
        let config = test_config("/nowhere/ipod", PlayerKind::Ipod);
        let names: HashMap<String, String> = [
            ("f00/aaaaaa.flac", "Cake/Fashion Nugget/Frank Sinatra"),
            ("f00/bbbbbb.flac", "Cakewalk/Album/Song"),
            ("f00/cccccc.flac", "CAKE/Comfort Eagle/1.flac"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let library = HashSet::from(["cake/comfort eagle/1.flac".to_string()]);
        let mut stale: Vec<String> = ["F00/AAAAAA.flac", "F00/BBBBBB.flac", "F00/CCCCCC.flac"]
            .map(String::from)
            .into();
        let kept = keep_case_twins(&twins, &config, &library, &names, &mut stale);
        assert_eq!(kept, HashSet::from(["f00/aaaaaa.flac".to_string()]));
        // the last is in the index, so the plan knows it is not wanted
        assert_eq!(stale, ["F00/BBBBBB.flac", "F00/CCCCCC.flac"]);
    }
}
