//! What is in the library and on the player, by the catalog, and bringing that up
//! to date: Index library and Index player.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::config::AppConfig;
use super::plan::{DeviceScan, FileEntry, ScanReport};
use super::result::SyncResult;
use crate::catalog::{self, Catalog, FileRow, RefreshOpts};
use crate::library::Library;
use crate::playlists::{library_playlist_files, MANAGED_PLAYLISTS};
use crate::storage::{self, target};
use crate::util::{clock, format, ProgressFn};

pub fn device_scan_from_catalog(cat: &Catalog, kind: &str, root: &str) -> DeviceScan {
    let _span = crate::trace::span("sync.device_scan_from_catalog");
    let mut scan = DeviceScan {
        root: root.to_string(),
        ..DeviceScan::default()
    };
    if root.is_empty() {
        return scan;
    }
    for row in cat.files_for(kind, Some(root)) {
        let name = Path::new(&row.rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let parts: Vec<_> = Path::new(&row.rel).components().collect();
        if parts.len() == 1 {
            if storage::is_playlist(name) && !MANAGED_PLAYLISTS.contains(&lower.as_str()) {
                scan.playlists.insert(
                    Path::new(&row.rel)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            continue;
        }
        if !storage::is_audio(name) {
            continue;
        }
        let folded = storage::fold_rel(&row.rel);
        scan.files.insert(folded.clone(), (row.size, row.mtime));
        if !row.content_key.is_empty() {
            scan.content_keys.insert(folded, row.content_key.clone());
        }
        if let Some(folder) = Path::new(&row.rel).components().next() {
            scan.artist_files
                .entry(folder.as_os_str().to_string_lossy().into_owned())
                .or_default()
                .push(row.rel);
        }
    }
    scan
}

pub fn source_files_from_catalog(
    cat: &Catalog,
    source_dir: &str,
    folders: &HashSet<String>,
) -> HashMap<String, Vec<FileEntry>> {
    let _span = crate::trace::span("sync.source_files_from_catalog");
    let mut grouped: HashMap<String, Vec<FileEntry>> =
        folders.iter().map(|f| (f.clone(), Vec::new())).collect();
    // of folders whose names differ only in case, always the same one
    let mut fold_map: HashMap<String, String> = HashMap::new();
    for folder in folders {
        fold_map
            .entry(storage::fold_rel(folder))
            .and_modify(|held| {
                if folder < held {
                    *held = folder.clone();
                }
            })
            .or_insert_with(|| folder.clone());
    }
    for row in cat.files_for(catalog::KIND_SOURCE, Some(source_dir)) {
        let name = Path::new(&row.rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !storage::is_audio(name) {
            continue;
        }
        let Some(first) = Path::new(&row.rel).components().next() else {
            continue;
        };
        let folder_name = first.as_os_str().to_string_lossy();
        let Some(folder) = fold_map.get(&storage::fold_rel(&folder_name)) else {
            continue;
        };
        grouped.entry(folder.clone()).or_default().push(FileEntry {
            rel_path: row.rel,
            size: row.size,
            mtime: row.mtime,
            content_key: row.content_key,
            folder: 0,
        });
    }
    grouped
}

pub fn resolve_source_folders(source_dir: &str) -> HashSet<String> {
    let mut folders = HashSet::new();
    let Ok(read) = fs::read_dir(source_dir) else {
        return folders;
    };
    for entry in read.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = entry.file_name().to_string_lossy().into_owned();
            // a copy a sync made; only a folder of that name is looked into,
            // as each look is a request to a share
            if storage::is_ignored_dir(&name)
                || (name.eq_ignore_ascii_case("music") && storage::is_synced_copy(&entry.path()))
            {
                continue;
            }
            folders.insert(name);
        }
    }
    folders
}

/// Why nothing may be planned from the library now; `None` when it can be
/// read. A plan made anyway would remove the player's music.
pub fn library_problem(config: &AppConfig) -> Option<String> {
    if !config.settings.problem.is_empty() {
        return Some(config.settings.problem.clone());
    }
    let src = config.source_dir();
    if src.is_empty() {
        return Some("No library folder yet: set Music folder in Settings ▸ Library.".into());
    }
    // without one of its folders, all the music in it would look deleted
    let library = config.library();
    for src in library.folders() {
        if !Path::new(src).is_dir() {
            return Some(format!(
                "The library folder is not there: {src}. Is the drive connected?"
            ));
        }
        if resolve_source_folders(src).is_empty() {
            return Some(no_music(src));
        }
    }
    if let Some((a, b)) = library.overlap() {
        return Some(format!(
            "Two music folders may not be the same one, or one in the other: {a} and {b}. Change one in Settings ▸ Library."
        ));
    }
    let lists = config.playlist_dir();
    if config.selection().needs_library_playlists() && library_playlist_files(&lists).is_empty() {
        return Some(format!(
            "Playlists are chosen for this player, but the playlist folder has none: {}. Is the drive connected?",
            if lists.is_empty() { "not set" } else { &lists }
        ));
    }
    None
}

pub(super) fn no_music(src: &str) -> String {
    format!("The library folder has no music folders in it: {src}. Is the drive connected?")
}

/// What to say about songs that two of the library's folders have at the same
/// path (`Library::doubles`).
pub fn doubles_note(doubles: &[String]) -> Vec<String> {
    const SHOWN: usize = 5;
    if doubles.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "{} song(s) are at the same path in two of your music folders: the first folder's are used.",
        doubles.len()
    )];
    lines.extend(doubles.iter().take(SHOWN).map(|rel| format!("  {rel}")));
    if doubles.len() > SHOWN {
        lines.push(format!("  and {} more", doubles.len() - SHOWN));
    }
    lines
}

/// What to say about library folders this computer cannot tell apart.
pub(super) fn case_twin_warnings(cat: &Catalog, src: &str) -> Vec<String> {
    let twins = cat.case_twins(src);
    if twins.is_empty() {
        return Vec::new();
    }
    let mut songs = vec![0usize; twins.len()];
    for row in cat.files_for(catalog::KIND_SOURCE, Some(src)) {
        let folded = storage::fold_rel(&row.rel);
        if let Some(i) = twins.iter().position(|t| t.holds(&folded)) {
            songs[i] += 1;
        }
    }
    let mut lines = vec![
        "Warning: these library folders have names that differ only in capitals. This computer opens only one of each, and which one changes:".to_string(),
    ];
    for (twin, songs) in twins.iter().zip(songs) {
        lines.push(format!("  {twin} ({songs} song(s) indexed)"));
    }
    lines.push(
        "  They are not read. Songs indexed from them before are kept, but may fail to copy; new ones are not found. Rename or merge them on the server, then index the library again."
            .into(),
    );
    lines
}

/// Re-index the library. `full` reads every file; otherwise files are read only
/// in folders whose modified time changed since the last walk.
pub fn index_library(config: &AppConfig, full: bool, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    if let Some(why) = library_problem(config) {
        result.log(why);
        return result;
    }
    let mut cat = Catalog::open(None).expect("catalog");
    let library = config.library();
    for src in library.folders() {
        let name = match library.folders().len() {
            1 => String::new(),
            _ => format!(" of {src}"),
        };
        index_folder(&mut cat, src, &name, full, &mut result, progress);
    }
    for line in doubles_note(&library.doubles(&cat)) {
        result.log(line);
    }
    result
}

fn index_folder(
    cat: &mut Catalog,
    src: &str,
    name: &str,
    full: bool,
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let stats = cat.refresh_source(
        src,
        RefreshOpts {
            walk: true,
            enrich: true,
            fast: !full,
        },
        Some(&mut |folder, i, t| {
            progress(&format!("library: {folder}"), i as u64, t as u64);
        }),
    );
    if stats.nothing_found {
        result.log(no_music(src));
        result.log("What was indexed before is kept.");
        for line in case_twin_warnings(cat, src) {
            result.log(line);
        }
        return;
    }
    for line in target::synced_copy_warnings(src) {
        result.log(line);
    }
    for line in case_twin_warnings(cat, src) {
        result.log(line);
    }
    result.log(format!(
        "Library index{name}{}: +{} updated {} unchanged {} removed {} keyed {}",
        if full { " (full)" } else { "" },
        stats.added,
        stats.updated,
        stats.unchanged,
        stats.removed,
        stats.keyed
    ));
}

pub fn index_walkman(config: &AppConfig, progress: ProgressFn) -> SyncResult {
    let mut result = SyncResult::default();
    let mut cat = Catalog::open(None).expect("catalog");
    if config.is_zune() {
        let root = config.internal_drive();
        if !storage::isdir(&root) {
            result.log("Zune not connected — plug it in and try again.");
        } else {
            // what went wrong is in the log
            let _ = index_zune(&mut cat, &config.library(), &root, &mut result, progress);
        }
        return result;
    }
    let mut mounted = false;
    for (label, root, kind) in [("sd", config.sd_drive(), catalog::KIND_SD)] {
        if root.is_empty() {
            result.log(format!("{label}: unplugged"));
            continue;
        }
        if let Some(why) = config.refusal_for(&root) {
            result.log(format!("{label}: {why}"));
            continue;
        }
        let (ok, reason) = cat.confirm_live(kind, &root);
        if !ok {
            result.log(format!("{label}: {reason}"));
            continue;
        }
        mounted = true;
        let stats = cat.refresh_dest(
            &root,
            kind,
            RefreshOpts {
                walk: true,
                enrich: true,
                fast: false,
            },
            Some(&mut |folder, i, t| {
                progress(&format!("{label}: {folder}"), i as u64, t as u64);
            }),
        );
        if let Some(why) = stats.failed {
            result.log(format!("{label}: could not be listed: {why}"));
            continue;
        }
        mark_drive(config, &root);
        result.log(format!(
            "{label} index: +{} updated {} unchanged {} removed {} keyed {}",
            stats.added, stats.updated, stats.unchanged, stats.removed, stats.keyed
        ));
    }
    if !mounted {
        result.log("Walkman not connected — plug it in and try again.");
    }
    result
}

/// Marks the drive of a player's folder that was just walked. That can take
/// long, so where it is is asked again.
pub(super) fn mark_drive(config: &AppConfig, root: &str) {
    if let Ok(on) = config.checked(root) {
        on.mark_drive();
    }
}

pub(super) fn index_zune(
    cat: &mut Catalog,
    library: &Library,
    root: &str,
    result: &mut SyncResult,
    progress: ProgressFn,
) -> Result<(), String> {
    let _span = crate::trace::span("sync.index_zune");
    progress("Indexing the Zune...", 0, 0);
    match crate::zune::library::index(cat, library, root, &mut |step| {
        progress(&format!("Zune: {step}"), 0, 0)
    }) {
        Ok(stats) => {
            result.log(stats.summary());
            Ok(())
        }
        Err(e) => {
            let why = format!("Zune: its songs could not be listed: {e}");
            result.log(why.clone());
            Err(why)
        }
    }
}

/// `connected` is `None` until the player was looked for.
pub fn catalog_index_line(
    report: &ScanReport,
    dest_is_internal: bool,
    connected: Option<bool>,
) -> String {
    let src = report
        .catalog_coverage
        .get(catalog::KIND_SOURCE)
        .and_then(|v| v.as_ref());
    let dest_kind = if dest_is_internal {
        catalog::KIND_INTERNAL
    } else {
        catalog::KIND_SD
    };
    let dest = report
        .catalog_coverage
        .get(dest_kind)
        .and_then(|v| v.as_ref());
    let lib_age = format::ago_short(src.map(|s| s.scanned_at).unwrap_or(0.0));
    let wm_age = format::ago_short(dest.map(|s| s.scanned_at).unwrap_or(0.0));
    let lib_cov = src
        .map(|s| format!("{}/{}", s.key_count, s.file_count))
        .unwrap_or_else(|| "0/0".into());
    let wm_cov = dest
        .map(|s| format!("{}/{}", s.key_count, s.file_count))
        .unwrap_or_else(|| "0/0".into());
    let plugged = match connected {
        Some(true) => "connected",
        Some(false) => "unplugged",
        None => "…",
    };
    let mut hints = Vec::new();
    // Say so once the library index is a day old: it is no longer walked on launch.
    let now = clock::now().as_secs_f64();
    let lib_old = src.is_none_or(|s| now - s.scanned_at > 24.0 * 3600.0);
    if !report.library_walked && lib_old {
        hints.push("i to re-index library");
    }
    if !report.dest_walked {
        hints.push("w to re-index Walkman");
    }
    let stale = if hints.is_empty() {
        String::new()
    } else {
        format!(" — press {}", hints.join(", "))
    };
    format!(
        "Library index {lib_age} ({lib_cov} keys) · Walkman index {wm_age} ({wm_cov}) {plugged}{stale}"
    )
}

pub fn file_row_to_entry(row: FileRow) -> FileEntry {
    FileEntry {
        rel_path: row.rel,
        size: row.size,
        mtime: row.mtime,
        content_key: row.content_key,
        folder: row.folder,
    }
}
