//! A Zune's part of a sync: what fits on it once converted, and the plan carried
//! out over MTP.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::config::AppConfig;
use super::copy::refresh_dest_usage;
use super::jobs::dest_relative;
use super::plan::{CopyJob, CopyOp, DeviceScan, FileEntry, LibraryPlan, ScanReport};
use super::result::SyncResult;
use crate::catalog::Catalog;
use crate::library::Library;
use crate::storage;
use crate::util::ProgressFn;

/// Zune: what a library file is converted to before it goes on, or None when
/// it goes as it is. An `.m4a` whose codec no Preview has read yet counts as
/// AAC.
fn zune_preset(
    cat: &Catalog,
    e: &FileEntry,
    lossless: bool,
) -> Option<crate::zune::convert::Preset> {
    let ext = crate::ipod::tags::ext_of(&e.rel_path);
    let converted = match ext.as_str() {
        ".mp3" | ".wma" => false,
        ".m4a" | ".mp4" => cat.codec(&e.content_key).as_deref() == Some("alac"),
        _ => true,
    };
    converted.then(|| crate::zune::convert::Preset::for_ext(&ext, lossless))
}

/// Zune: the size of a library file once converted with `preset`: the
/// converted file's own when it is in the cache, else one from its length
/// (read by a full index), else an estimate on the safe side.
fn zune_converted_size(
    cat: &Catalog,
    library: &Library,
    e: &FileEntry,
    preset: crate::zune::convert::Preset,
) -> u64 {
    use crate::zune::convert::{self, Preset, DSD_SIZE_RATIO, SIZE_RATIO};
    let src = PathBuf::from(library.path(e.folder, &e.rel_path));
    let cached = convert::cache_path(&convert::cache_dir(), &e.content_key, &src, preset);
    if let Ok(m) = fs::metadata(&cached) {
        if m.len() > 0 {
            return m.len();
        }
    }
    let ext = crate::ipod::tags::ext_of(&e.rel_path);
    let length = cat.length_ms(&e.content_key);
    if preset == Preset::Lossless {
        return convert::lossless_size(&ext, e.size, length.unwrap_or(0));
    }
    if let Some(ms) = length {
        return convert::estimated_size(ms).min(e.size);
    }
    let ratio = if matches!(ext.as_str(), ".dsf" | ".dff") {
        DSD_SIZE_RATIO
    } else {
        SIZE_RATIO
    };
    (e.size as f64 * ratio) as u64
}

/// Zune: what a library file takes on the Zune, for the plan's budget. Nothing
/// when it is there already: the budget is the Zune's free space.
pub(super) fn zune_cost(
    cat: &Catalog,
    library: &Library,
    e: &FileEntry,
    on_zune: Option<&DeviceScan>,
    lossless: bool,
) -> u64 {
    let rel = storage::fold_rel(&e.rel_path);
    // on the Zune already costs nothing, unless it goes again, converted
    if on_zune.is_some_and(|s| {
        s.files.contains_key(&rel)
            && s.content_keys.get(&rel).map(String::as_str)
                != Some(crate::zune::library::UNCONVERTED)
    }) {
        return 0;
    }
    match zune_preset(cat, e, lossless) {
        Some(preset) => zune_converted_size(cat, library, e, preset),
        None => e.size,
    }
}

/// Zune: planned files Media Ferry put on it converted to the other format
/// than the player is set to now. Going to lossless, only as many as fit in
/// `room` beside the rest of the plan: the others keep their AAC copy, so the
/// setting never takes music off. Going to AAC, all of them.
pub(super) fn zune_reconvert(
    config: &AppConfig,
    cat: &Catalog,
    library: &Library,
    plan: &LibraryPlan,
    mut room: u64,
    result: &mut SyncResult,
) -> HashSet<String> {
    use crate::zune::convert::{estimated_size, Preset};
    let mut out = HashSet::new();
    let root = config.internal_drive();
    let Some(serial) = crate::zune::device::serial_of(&root) else {
        return out;
    };
    let sent: HashMap<String, u16> = cat
        .zune_objects(serial)
        .into_values()
        .filter(|o| !o.adopted && o.format != 0)
        .map(|o| (storage::fold_rel(&o.rel), o.format))
        .collect();
    let desired: HashSet<String> = plan
        .desired_files
        .iter()
        .map(|d| storage::fold_rel(d))
        .collect();
    let mut files: Vec<(&FileEntry, String)> = plan
        .source_files
        .values()
        .flatten()
        .map(|e| (e, storage::fold_rel(&e.rel_path)))
        .filter(|(_, rel)| sent.contains_key(rel) && desired.contains(rel))
        .collect();
    files.sort_by(|a, b| a.1.cmp(&b.1));
    let lossless = config.zune_lossless();
    let mut kept = 0usize;
    for (e, rel) in files {
        let Some(preset) = zune_preset(cat, e, lossless) else {
            continue;
        };
        if sent[&rel] == preset.format() {
            continue;
        }
        if preset == Preset::Lossless {
            let now = cat.length_ms(&e.content_key).map_or(0, estimated_size);
            let more = zune_converted_size(cat, library, e, preset).saturating_sub(now);
            if more > room {
                kept += 1;
                continue;
            }
            room -= more;
        }
        out.insert(rel);
    }
    if !out.is_empty() {
        let to = Preset::for_ext("", lossless).label();
        result.log(format!(
            "Zune: {} tracks on it are sent again as {to}",
            out.len()
        ));
    }
    if kept > 0 {
        result.log(format!(
            "Zune: {kept} tracks stay as AAC — no room for them as WMA Lossless"
        ));
    }
    out
}

/// Zune: tracks that were on the Zune before Media Ferry and match a library
/// file stay on it, unless music is chosen for the player. They go in the plan
/// first; being on the Zune, they take none of the budget.
pub(super) fn keep_zune_matched(
    config: &AppConfig,
    cat: &Catalog,
    source_files: &HashMap<String, Vec<FileEntry>>,
    plan: &mut LibraryPlan,
    result: &mut SyncResult,
) {
    let root = config.internal_drive();
    let Some(serial) = crate::zune::device::serial_of(&root) else {
        return;
    };
    let matched: HashSet<String> = cat
        .zune_objects(serial)
        .into_values()
        .filter(|o| o.adopted)
        .map(|o| storage::fold_rel(&o.rel))
        .collect();
    if matched.is_empty() {
        return;
    }
    let mut count = 0usize;
    for files in source_files.values() {
        for e in files
            .iter()
            .filter(|e| matched.contains(&storage::fold_rel(&e.rel_path)))
        {
            if plan.desired_files.insert(e.rel_path.clone()) {
                count += 1;
            }
        }
    }
    if count > 0 {
        result.log(format!(
            "Zune: keeping {count} tracks that were on it already"
        ));
    }
}

/// How many of the copies are converted first and with what, for the Preview.
pub(super) fn conversion_line(
    config: &AppConfig,
    jobs: &[CopyJob],
    progress: ProgressFn,
) -> Option<String> {
    let cat = Catalog::open(None).ok();
    let total = jobs.len() as u64;
    let mut convert = 0;
    for (i, j) in jobs.iter().enumerate() {
        if i % 64 == 0 {
            progress("Zune: checking formats", i as u64, total);
        }
        let path = Path::new(&j.src);
        let needs = match &cat {
            Some(cat) => crate::zune::upload::needs_converting(cat, path, &j.content_key),
            None => crate::zune::upload::zune_format(&crate::ipod::tags::ext_of(&j.src), "aac")
                .is_none(),
        };
        convert += usize::from(needs);
    }
    if convert == 0 {
        return None;
    }
    use crate::zune::convert;
    let setup = config.zune_setup();
    let to = convert::Preset::for_ext("", setup.lossless).label();
    Some(match convert::find(&setup.ffmpeg) {
        Ok(ff) => format!(
            "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first, with {}{}",
            convert::tool(&ff, setup.lossless),
            match setup.keep {
                0 => "",
                _ => "; converted files are kept for next time",
            }
        ),
        Err(why) if setup.ffmpeg.trim().is_empty() && convert::can_fetch() => format!(
            "Zune: {convert} of these (FLAC, ALAC and the like) are converted to {to} first; {why}, so the sync downloads one"
        ),
        Err(why) => format!(
            "Zune: {convert} of these (FLAC, ALAC and the like) need converting, and will be skipped: {why}"
        ),
    })
}

/// Zune: the tracks no longer planned, removed over MTP (`zune::upload`).
pub(super) fn cleanup_zune(
    config: &AppConfig,
    stale: &[String],
    dry_run: bool,
    progress: ProgressFn,
) -> SyncResult {
    if dry_run || stale.is_empty() {
        let mut r = SyncResult::default();
        r.log(format!("Zune: {} track(s) would be removed", stale.len()));
        for rel in stale {
            r.log(format!("- {rel}"));
        }
        return r;
    }
    let work = crate::zune::upload::Work {
        removals: stale.to_vec(),
        library: config.library(),
        ..Default::default()
    };
    run_on_zune(config, &work, progress)
}

/// Carries out `work` on the active Zune.
fn run_on_zune(
    config: &AppConfig,
    work: &crate::zune::upload::Work,
    progress: ProgressFn,
) -> SyncResult {
    let ready = config.checked_target().and_then(|on| {
        let cat = Catalog::open(None).map_err(|e| format!("the catalog would not open: {e}"))?;
        Ok((on, cat))
    });
    let (on, mut cat) = match ready {
        Ok(ready) => ready,
        Err(why) => {
            let mut r = SyncResult::default();
            r.log(format!("Zune: nothing changed — {why}"));
            return r;
        }
    };
    let result = crate::zune::upload::run(
        &on,
        &config.settings.zune_key_file,
        &config.zune_setup(),
        &mut cat,
        work,
        progress,
    );
    refresh_dest_usage(config);
    result
}

/// Zune: the copy plan carried out over MTP (`zune::upload`).
pub(super) fn send_music(
    config: &AppConfig,
    report: &ScanReport,
    jobs: &[CopyJob],
    progress: ProgressFn,
) -> SyncResult {
    let mut work = zune_work(&config.dest_drive(), report, jobs);
    work.library = config.library();
    run_on_zune(config, &work, progress)
}

/// Zune: the playlists of the plan, and none that is no longer chosen.
pub(super) fn write_zune_playlists(
    config: &AppConfig,
    plan: &LibraryPlan,
    result: &mut SyncResult,
) {
    if let (Ok(on), Ok(mut cat)) = (config.checked_target(), Catalog::open(None)) {
        let (playlists, all) = plan.zune_playlists();
        crate::zune::playlists::sync(
            &on,
            &config.settings.zune_key_file,
            &playlists,
            all,
            &mut cat,
            result,
        );
    }
}

/// Zune: pictures for the artists on it, found online when that is switched on.
pub(super) fn send_artist_pictures(
    config: &AppConfig,
    result: &mut SyncResult,
    progress: ProgressFn,
) {
    let Ok(mut cat) = Catalog::open(None) else {
        return;
    };
    let finder = config.settings.sync_steps.artist_pictures.then(|| {
        let key = config.credentials.secret("fanart_key").unwrap_or_else(|e| {
            result.log(format!("fanart.tv key: {e}; looking without it"));
            String::new()
        });
        crate::zune::artist_find::Finder::new(&key)
    });
    let sent = config.checked_target().and_then(|on| {
        crate::zune::artists::sync(
            &on,
            &config.settings.zune_key_file,
            &config.library(),
            finder.as_ref(),
            &mut cat,
            progress,
        )
    });
    match sent {
        Ok(report) => {
            let lines = [report.download_summary(), report.summary()];
            for line in lines.into_iter().flatten() {
                result.log(line);
            }
        }
        Err(e) => result.log(format!("Zune: artist pictures not sent: {e}")),
    }
}

/// The copy plan as what to send, move and remove on the Zune at `dest`. A
/// library file renamed since it went on the Zune is a move, which changes
/// only the catalog.
pub(super) fn zune_work(
    dest: &str,
    report: &ScanReport,
    jobs: &[CopyJob],
) -> crate::zune::upload::Work {
    use crate::zune::upload::{Upload, Work};
    let upload = |j: &CopyJob| Upload {
        src: storage::on_disk(Path::new(&j.src))
            .to_string_lossy()
            .into_owned(),
        rel: j.library_rel().to_string(),
        content_key: j.content_key.clone(),
        size: j.transfer_bytes,
        label: j.progress_label(),
    };
    let mut work = Work::default();
    let mut held = HashSet::new();
    for j in jobs {
        if j.op == CopyOp::Adopt {
            if let Some(old) = dest_relative(&j.adopt_from, dest) {
                held.insert(storage::fold_rel(&old));
                work.moves.push((old, upload(j)));
                continue;
            }
        }
        work.uploads.push(upload(j));
    }
    work.removals = report
        .stale_files
        .iter()
        .filter(|r| !held.contains(&storage::fold_rel(r)))
        .cloned()
        .collect();
    work
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::jobs::build_copy_jobs;
    use crate::sync::library_plan::build_library_plan;
    use crate::sync::tests::test_config;

    #[test]
    fn a_zune_keeps_matched_tracks_before_filling_by_artist() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        for rel in ["A/x/1.flac", "B/y/1.flac", "Z/z/1.flac"] {
            fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            fs::write(lib.join(rel), [0u8; 100]).unwrap();
        }
        let mut config = test_config("zune://test-serial", PlayerKind::Zune);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = tmp.path().join("none").to_string_lossy().into_owned();
        // A 100-byte FLAC is counted at 50 (converted to AAC); room for one.
        config.settings.active_profile_mut().internal_max_gb = 75.0 / (1024.0 * 1024.0 * 1024.0);
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let matched = crate::catalog::ZuneObject {
            handle: 7,
            rel: "Z/z/1.flac".into(),
            adopted: true,
            ..Default::default()
        };
        cat.set_zune_objects("test-serial", &[matched]).unwrap();

        // Z is on the Zune, so it takes none of the budget
        let mut on_zune = DeviceScan::default();
        on_zune
            .files
            .insert(storage::fold_rel("Z/z/1.flac"), (100, 0.0));
        let scans = HashMap::from([("zune://test-serial".to_string(), on_zune)]);
        let plan_now = |config: &AppConfig, cat: &Catalog| {
            let mut result = SyncResult::default();
            let plan = build_library_plan(config, None, &mut result, &scans, cat, None).unwrap();
            let mut wanted: Vec<String> = plan
                .desired_files
                .iter()
                .map(|d| d.replace('\\', "/"))
                .collect();
            wanted.sort();
            (wanted, result.logs)
        };
        let (wanted, logs) = plan_now(&config, &cat);
        // Z was on the Zune already and stays; A fills the rest; B does not fit.
        assert_eq!(wanted, ["A/x/1.flac", "Z/z/1.flac"], "{logs:?}");
        assert!(
            logs.iter().any(|l| l.starts_with("Zune: keeping 1 tracks")),
            "{logs:?}"
        );

        // Music chosen for the player: only the choice counts.
        use crate::selection::{Mode, Rule, Selection};
        config.settings.active_profile_mut().selection = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Artist { artist: "B".into() }],
            ..Selection::default()
        };
        let (wanted, logs) = plan_now(&config, &cat);
        assert_eq!(wanted, ["B/y/1.flac"], "{logs:?}");
    }

    #[test]
    fn a_zune_set_to_lossless_upgrades_only_what_fits() {
        use crate::zune::objects::format::{M4A, MP3, WMA};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let files = ["A/x/1.flac", "A/x/2.flac", "A/x/3.flac", "A/x/4.mp3"];
        fs::create_dir_all(lib.join("A/x")).unwrap();
        for rel in files {
            fs::write(lib.join(rel), vec![0u8; 100_000]).unwrap();
        }
        let mut config = test_config("zune://test-serial", PlayerKind::Zune);
        config.settings.source_dir = lib.to_string_lossy().into_owned();
        config.settings.playlist_dir = tmp.path().join("none").to_string_lossy().into_owned();
        // each FLAC is counted at 110,000 + 65,536 bytes as WMA Lossless
        config.settings.active_profile_mut().internal_max_gb =
            400_000.0 / (1024.0 * 1024.0 * 1024.0);
        let mut cat = Catalog::open(Some(&tmp.path().join("cat.sqlite"))).unwrap();
        let mut on_zune = DeviceScan::default();
        let mut objects = Vec::new();
        for (i, (rel, format)) in files.iter().zip([M4A, M4A, M4A, MP3]).enumerate() {
            on_zune.files.insert(storage::fold_rel(rel), (100_000, 0.0));
            objects.push(crate::catalog::ZuneObject {
                handle: i as u32 + 1,
                rel: rel.to_string(),
                size: 100_000,
                format,
                ..Default::default()
            });
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        let scans = HashMap::from([("zune://test-serial".to_string(), on_zune)]);
        let plan_now = |config: &AppConfig, cat: &Catalog| {
            let mut result = SyncResult::default();
            let plan = build_library_plan(config, None, &mut result, &scans, cat, None).unwrap();
            let jobs: Vec<(String, CopyOp)> = build_copy_jobs(config, &plan, &scans)
                .into_iter()
                .map(|j| (j.rel_path.replace('\\', "/"), j.op))
                .collect();
            (plan.desired_files.len(), jobs, result.logs)
        };
        let (wanted, jobs, logs) = plan_now(&config, &cat);
        assert_eq!((wanted, jobs.len()), (4, 0), "AAC is wanted: {logs:?}");

        config.settings.active_profile_mut().zune_lossless = true;
        let (wanted, mut jobs, logs) = plan_now(&config, &cat);
        assert_eq!(wanted, 4, "nothing comes off for want of room");
        jobs.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            jobs,
            [
                ("A/x/1.flac".to_string(), CopyOp::Replace),
                ("A/x/2.flac".to_string(), CopyOp::Replace)
            ],
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|l| l.contains("1 tracks stay as AAC")),
            "{logs:?}"
        );

        // once they are lossless they stay, and go back when it is turned off
        for o in &mut objects[..3] {
            o.format = WMA;
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        assert!(plan_now(&config, &cat).1.is_empty());
        config.settings.active_profile_mut().zune_lossless = false;
        assert_eq!(
            plan_now(&config, &cat).1.len(),
            3,
            "all three, never the MP3"
        );
        // tracks other software put on are left as they are
        for o in &mut objects {
            o.adopted = true;
        }
        cat.set_zune_objects("test-serial", &objects).unwrap();
        assert!(plan_now(&config, &cat).1.is_empty());
    }
}
