//! Checks against a real Zune. Ignored by default; run with a Zune plugged in:
//!
//! ```text
//! cargo test --test zune_hardware -- --ignored --nocapture --test-threads=1
//! ```
//!
//! One test at a time: only one can hold the Zune. They read the device and run
//! the MTPZ handshake with `~/.mtpz-data`; none writes to it.

use media_ferry::player::PlayerKind;
use media_ferry::storage::target::{Guard, Target};
use media_ferry::sync::AppConfig;
use media_ferry::zune::device;

/// The Zune at `root`, for a test that writes to it.
fn checked(root: &str) -> Target {
    Guard::default().check(root).expect("a Zune's address")
}

#[test]
#[ignore = "needs a Zune on USB"]
fn plugged_in_zunes_are_found_sized_and_unlocked() {
    let zunes = device::list();
    assert!(!zunes.is_empty(), "no Zune on USB");

    let detected: Vec<_> = AppConfig::load_without_detect()
        .detect_devices()
        .into_iter()
        .filter(|d| d.kind == PlayerKind::Zune)
        .collect();
    assert_eq!(
        detected.len(),
        zunes.len(),
        "every Zune is listed as a player"
    );

    for d in &detected {
        println!(
            "{} {} serial {} · {:.1} GB, {:.1} GB free",
            d.label,
            d.model,
            d.internal_serial,
            d.total as f64 / 1e9,
            d.free as f64 / 1e9
        );
        assert!(d.internal_serial.starts_with(device::SERIAL_PREFIX));
        assert!(
            d.label.starts_with("Zune"),
            "named from the device: {}",
            d.label
        );
        assert!(
            d.total > 0 && d.free <= d.total,
            "space read from the device"
        );

        let report = device::check(&d.internal, "").expect("handshake with ~/.mtpz-data");
        println!("  {}", report.summary());
        assert!(report.unlocked || !report.asks_for_mtpz);
    }
}

/// Reads only: the kept list, checked for changes, is what a full listing gives.
#[test]
#[ignore = "needs a Zune on USB"]
fn a_second_listing_is_quick_and_the_same() {
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let read = |what: &str, full: bool| {
        // a session each, as the steps of a sync do
        let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
        let started = std::time::Instant::now();
        let got = if full {
            s.music_tracks(&mut |_| {})
        } else {
            s.tracks(&mut |step| println!("  {step}"))
        };
        let got = got.expect("list tracks");
        let secs = started.elapsed().as_secs_f64();
        println!("{what}: {} tracks in {secs:.1}s", got.len());
        (got, secs)
    };
    let (first, _) = read("first", false);
    let (second, quick) = read("second", false);
    let (full, slow) = read("full", true);
    assert!(first == full && second == full, "the lists differ");
    assert!(quick < slow, "{quick:.1}s is no quicker than {slow:.1}s");
}

#[test]
#[ignore = "needs a Zune on USB"]
fn music_tracks_are_listed_with_tags() {
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut session = device::Session::open(&zune.serial, None).expect("open the Zune");
    let started = std::time::Instant::now();
    let tracks = session
        .music_tracks(&mut |step| println!("  {step} ({:.1}s)", started.elapsed().as_secs_f64()))
        .expect("list tracks");
    let secs = started.elapsed().as_secs_f64();
    let tagged = tracks
        .iter()
        .filter(|t| !t.title.is_empty() && !t.album.is_empty())
        .count();
    let numbered = tracks.iter().filter(|t| t.track_no > 0).count();
    let bytes: u64 = tracks.iter().map(|t| t.size).sum();
    println!(
        "{} tracks ({:.1} GB) in {secs:.1}s — {tagged} with title and album, {numbered} with a track number",
        tracks.len(),
        bytes as f64 / 1e9
    );
    for format in media_ferry::zune::library::MUSIC_FORMATS {
        let n = tracks.iter().filter(|t| t.format == format.0).count();
        println!("  {}: {n}", format.1);
    }
    assert!(!tracks.is_empty());
    // Podcasts carry no album; music does.
    assert!(tagged * 2 >= tracks.len(), "most tracks carry their tags");
}

/// Indexes the Zune into the catalog and plans a sync to it. Run with
/// SONY_SYNC_ROOT pointing at a copy of your data folder (sync.json and
/// .sony-sync/catalog.sqlite): it writes the Zune's rows into that catalog.
#[test]
#[ignore = "needs a Zune on USB and a copied data folder"]
fn zune_preview_plans_from_its_tracks() {
    use media_ferry::sync::{self, ScanOpts};
    assert!(
        std::env::var_os("SONY_SYNC_ROOT").is_some(),
        "set SONY_SYNC_ROOT to a copy"
    );
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut config = AppConfig::load_without_detect();
    let key = format!("{}{}", device::SERIAL_PREFIX, zune.serial);
    config.settings.devices.insert(
        key.clone(),
        media_ferry::walkman::DeviceProfile {
            name: "Zune".into(),
            internal_serial: key.clone(),
            internal_drive: zune.uri(),
            device_kind: PlayerKind::Zune,
            ..Default::default()
        },
    );
    config.settings.active_device = key;
    assert!(config.is_zune());

    let started = std::time::Instant::now();
    let opts = ScanOpts {
        library: false,
        dest: true,
    };
    let report = sync::build_scan_report(&config, opts, &mut |_, _, _| {});
    println!("scan took {:.1}s", started.elapsed().as_secs_f64());
    for line in &report.result.logs {
        println!("  {line}");
    }
    assert!(report.dest_walked, "the Zune was listed");
    let plan = report.plan.as_ref().expect("a plan");
    let scan = &report.device_scans[&config.dest_drive()];
    let jobs = sync::build_copy_jobs(&config, plan, &report.device_scans);
    let fold = media_ferry::storage::fold_rel;
    let wanted: std::collections::HashSet<String> =
        plan.desired_files.iter().map(|f| fold(f)).collect();
    let kept = wanted
        .iter()
        .filter(|f| scan.files.contains_key(*f))
        .count();
    let unwanted = scan.files.keys().filter(|f| !wanted.contains(*f)).count();
    println!(
        "library wants {} files; {kept} already on the Zune; {} to copy; {unwanted} on the Zune not wanted; {} stale",
        plan.desired_files.len(),
        jobs.len(),
        report.stale_files.len()
    );
    if config.selection().is_default() {
        assert_eq!(
            unwanted, 0,
            "matched tracks stay on a Zune with no music chosen"
        );
    }
    // matched tracks are not copied again, except unconverted copies, replaced
    let replaced = jobs
        .iter()
        .filter(|j| j.op == sync::CopyOp::Replace)
        .count();
    println!("{replaced} replaced (on the Zune, but not playable as they are)");
    assert_eq!(
        jobs.len() + kept,
        wanted.len() + replaced,
        "adopted tracks are not copied again"
    );
}

/// The album the write test uses, so its track is easy to find and remove.
const TEST_ALBUM: &str = "media-ferry test";

fn open_trusted() -> (device::Session, u32) {
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let keys = media_ferry::zune::keys::load("").expect("key file");
    let session = device::Session::open(&zune.serial, Some(&keys)).expect("open the Zune");
    assert!(session.trusted || !session.asks_for_mtpz(), "handshake");
    let storage = session.storages[0];
    (session, storage)
}

/// WRITES TO THE ZUNE, step 1 of 2: puts one track on it under the album
/// "media-ferry test" and leaves it there, so you can unplug the Zune and
/// check Music ▸ Albums shows it with its cover and that it plays.
/// Needs the key file, and ZUNE_TEST_TRACK set to a music file. With
/// ZUNE_TEST_LOSSLESS set, a FLAC, ALAC or WAV goes as WMA Lossless.
#[test]
#[ignore = "writes to a Zune on USB"]
fn write_test_1_add() {
    use media_ferry::zune::objects::{Link, Writer};
    use media_ferry::zune::upload;
    let path =
        std::path::PathBuf::from(std::env::var("ZUNE_TEST_TRACK").expect("set ZUNE_TEST_TRACK"));
    let (mut track, file) = match upload::prepare(&path, "", None) {
        upload::Ready::Track(t) => (t, path.clone()),
        upload::Ready::Convert {
            mut track,
            what,
            shape,
        } => {
            use media_ferry::zune::convert::Preset;
            let lossless = std::env::var_os("ZUNE_TEST_LOSSLESS").is_some();
            let preset = Preset::for_ext(
                &media_ferry::ipod::tags::ext_of(&path.to_string_lossy()),
                lossless,
            );
            upload::as_preset(&mut track, preset);
            let ff = media_ferry::zune::convert::find("").expect("ffmpeg");
            let cache = std::env::temp_dir().join("media-ferry-zune-test");
            let started = std::time::Instant::now();
            let out = media_ferry::zune::convert::converted(&ff, &cache, &path, "", shape, preset)
                .expect("convert");
            println!(
                "{what} at {} Hz converted to {} in {:.1}s: {:.1} MB → {:.1} MB",
                shape.rate,
                preset.label(),
                started.elapsed().as_secs_f64(),
                std::fs::metadata(&path).unwrap().len() as f64 / 1e6,
                std::fs::metadata(&out).unwrap().len() as f64 / 1e6
            );
            (track, out)
        }
    };
    track.album = TEST_ALBUM.into();
    track.album_artist = TEST_ALBUM.into();
    let bytes = std::fs::read(&file).unwrap();
    let cover = upload::cover_jpeg(&path);
    println!(
        "{:?} — {:.1} MB, cover {}",
        track.title,
        bytes.len() as f64 / 1e6,
        cover
            .as_ref()
            .map(|c| format!("{} bytes", c.len()))
            .unwrap_or("none".into())
    );

    let (mut session, storage) = open_trusted();
    let before = session.music_tracks(&mut |_| {}).unwrap();
    assert!(
        !before.iter().any(|t| t.album == TEST_ALBUM),
        "a test track is on the Zune already: run write_test_2_remove first"
    );
    let started = std::time::Instant::now();
    let pushed = Writer::new(&mut session, storage)
        .push(&track, &bytes, cover.as_deref(), &mut |_| {})
        .expect("upload");
    let secs = started.elapsed().as_secs_f64();
    println!(
        "sent in {secs:.1}s ({:.1} MB/s), cover set: {}",
        bytes.len() as f64 / 1e6 / secs,
        pushed.cover_set
    );
    let listed = session.music_tracks(&mut |_| {}).unwrap();
    let ours = listed
        .iter()
        .find(|t| t.handle == pushed.handle)
        .expect("the Zune lists the new track");
    assert_eq!(
        (ours.album.as_str(), ours.title.as_str()),
        (TEST_ALBUM, track.title.as_str())
    );
    assert_eq!(
        Link::references(&mut session, pushed.album).unwrap(),
        [pushed.handle]
    );
    assert_eq!(listed.len(), before.len() + 1);
    println!(
        "on the Zune: {} tracks (was {})",
        listed.len(),
        before.len()
    );
}

/// WRITES TO THE ZUNE, step 2 of 2: deletes the track step 1 put on, and
/// checks its album object and folders went too. Then unplug the Zune and
/// check "media-ferry test" is gone from Music ▸ Albums. ZUNE_TEST_ALBUM names
/// another test album ("media-ferry lossless").
#[test]
#[ignore = "writes to a Zune on USB"]
fn write_test_2_remove() {
    use media_ferry::zune::objects::{Link, Writer, ROOT};
    let test_album = std::env::var("ZUNE_TEST_ALBUM").unwrap_or(TEST_ALBUM.into());
    let test_album = test_album.as_str();
    assert!(test_album.starts_with("media-ferry "), "only a test album");
    let (mut session, storage) = open_trusted();
    let before = session.music_tracks(&mut |_| {}).unwrap();
    let ours: Vec<u32> = before
        .iter()
        .filter(|t| t.album == test_album)
        .map(|t| t.handle)
        .collect();
    assert!(
        !ours.is_empty(),
        "no test track on the Zune: run write_test_1_add first"
    );
    for t in before.iter().filter(|t| t.album == test_album) {
        println!("removing {:?} by {:?}", t.title, t.artist);
    }
    let gone = Writer::new(&mut session, storage).delete_tracks(&ours);
    println!("deleted: {gone:?} of {ours:?}");
    assert_eq!(gone, ours);

    let named = |s: &mut device::Session, parent: u32, name: &str| {
        Link::children(s, storage, parent)
            .unwrap()
            .into_iter()
            .find(|(_, n)| n == name)
            .map(|(h, _)| h)
    };
    let after = session.music_tracks(&mut |_| {}).unwrap();
    println!("{} tracks (was {})", after.len(), before.len());
    assert_eq!(after.len(), before.len() - ours.len());
    assert!(
        !after.iter().any(|t| t.album == test_album),
        "the test track is still listed"
    );
    let music = named(&mut session, ROOT, "Music").expect("Music folder");
    assert!(
        named(&mut session, music, test_album).is_none(),
        "the test folder is left"
    );

    // The Zune removes an album object left with no tracks itself, once the
    // session ends (checked on the classic): look again after reconnecting.
    drop(session);
    let (mut session, storage) = open_trusted();
    let named = |s: &mut device::Session, parent: u32, name: &str| {
        Link::children(s, storage, parent)
            .unwrap()
            .into_iter()
            .find(|(_, n)| n == name)
            .map(|(h, _)| h)
    };
    let albums = named(&mut session, ROOT, "Albums").expect("Albums folder");
    let alb = format!("{test_album}--{test_album}.alb");
    assert!(
        named(&mut session, albums, &alb).is_none(),
        "the test album object is left after reconnecting"
    );
    println!("removed {} track(s); the Zune is as it was", ours.len());
}

#[test]
#[ignore = "needs a Zune on USB"]
fn print_supported_formats() {
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let hex = |v: &[u16]| {
        v.iter()
            .map(|f| format!("{f:#06x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    println!("playback: {}", hex(&s.info.playback_formats));
    println!("capture: {}", hex(&s.info.capture_formats));
    for f in [0xBA03u16, 0x3009, 0xB218] {
        match s.props_supported(f) {
            Ok(p) => println!("{f:#06x} props: {}", hex(&p)),
            Err(e) => println!("{f:#06x} props: {e}"),
        }
    }
}

#[test]
#[ignore = "needs a Zune on USB"]
fn print_top_folders() {
    use media_ferry::zune::objects::{Link, ROOT};
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let storage = s.storages[0];
    for (h, name) in Link::children(&mut s, storage, ROOT).unwrap() {
        let n = Link::children(&mut s, storage, h)
            .map(|k| k.len())
            .unwrap_or(0);
        println!("{name}: {n} item(s)");
    }
}

#[test]
#[ignore = "needs a Zune on USB"]
fn print_test_leftovers() {
    use media_ferry::zune::objects::{Link, ROOT};
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let storage = s.storages[0];
    let tracks = s.music_tracks(&mut |_| {}).unwrap();
    println!(
        "tracks: {}, test tracks: {}",
        tracks.len(),
        tracks.iter().filter(|t| t.album == TEST_ALBUM).count()
    );
    for top in ["Music", "Albums"] {
        let h = Link::children(&mut s, storage, ROOT)
            .unwrap()
            .into_iter()
            .find(|(_, n)| n == top)
            .unwrap()
            .0;
        let hits: Vec<String> = Link::children(&mut s, storage, h)
            .unwrap()
            .into_iter()
            .map(|(_, n)| n)
            .filter(|n| n.contains(TEST_ALBUM))
            .collect();
        println!("{top}: {hits:?}");
    }
}

/// What a full sync to the Zune would do, without doing it. Run with
/// SONY_SYNC_ROOT pointing at a copy of your data folder.
#[test]
#[ignore = "needs a Zune on USB and a copied data folder"]
fn zune_sync_dry_run() {
    use media_ferry::sync::{self, ScanOpts};
    use media_ferry::zune::upload::zune_format;
    assert!(
        std::env::var_os("SONY_SYNC_ROOT").is_some(),
        "set SONY_SYNC_ROOT to a copy"
    );
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut config = AppConfig::load_without_detect();
    let key = format!("{}{}", device::SERIAL_PREFIX, zune.serial);
    if !config.settings.devices.contains_key(&key) {
        config.settings.devices.insert(
            key.clone(),
            media_ferry::walkman::DeviceProfile {
                name: "Zune".into(),
                internal_serial: key.clone(),
                internal_drive: zune.uri(),
                device_kind: PlayerKind::Zune,
                ..Default::default()
            },
        );
    }
    config.settings.active_device = key;
    let report = sync::build_scan_report(
        &config,
        ScanOpts {
            library: false,
            dest: true,
        },
        &mut |_, _, _| {},
    );
    let plan = report.plan.as_ref().expect("a plan");
    let jobs = sync::build_copy_jobs(&config, plan, &report.device_scans);
    let ext = |j: &sync::CopyJob| media_ferry::ipod::tags::ext_of(&j.src);
    let sendable: Vec<_> = jobs
        .iter()
        .filter(|j| zune_format(&ext(j), "aac").is_some())
        .collect();
    let mut by_ext: std::collections::BTreeMap<String, (usize, u64)> = Default::default();
    for j in &jobs {
        let e = by_ext.entry(ext(j)).or_default();
        e.0 += 1;
        e.1 += j.transfer_bytes;
    }
    for pass in ["first (empty codec cache)", "second (cached)"] {
        let started = std::time::Instant::now();
        let preview = sync::sync_library(&config, &report, true, &mut |_, _, _| {});
        let line = preview
            .logs
            .iter()
            .find(|l| l.starts_with("Zune:"))
            .cloned()
            .unwrap_or_default();
        println!(
            "preview, {pass}: {:.1}s — {line}",
            started.elapsed().as_secs_f64()
        );
    }
    println!("selection: {}", config.selection().summary());
    let cat = media_ferry::catalog::Catalog::open(None).unwrap();
    let on_zune: std::collections::HashMap<String, u32> = cat
        .zune_objects(&zune.serial)
        .into_values()
        .map(|o| (media_ferry::storage::fold_rel(&o.rel), o.handle))
        .collect();
    let wanted = media_ferry::zune::playlists::wanted(&plan.playlist, &on_zune);
    println!(
        "playlists in the plan: {}; on the Zune with tracks: {}",
        plan.playlist.len(),
        wanted.len()
    );
    for (t, h) in &wanted {
        println!("  playlist {t}: {} track(s)", h.len());
    }
    println!("copy jobs: {}", jobs.len());
    for (e, (n, b)) in &by_ext {
        println!("  {e}: {n} files, {:.2} GB", *b as f64 / 1e9);
    }
    let bytes: u64 = sendable.iter().map(|j| j.transfer_bytes).sum();
    println!(
        "would send {} files, {:.2} GB (m4a counted as AAC; ALAC ones are skipped at send time)",
        sendable.len(),
        bytes as f64 / 1e9
    );
    println!("would remove {}", report.stale_files.len());
    for r in report.stale_files.iter().take(10) {
        println!("  - {r}");
    }
    for j in sendable.iter().filter(|j| ext(j) == ".mp3") {
        println!("  still to send: {}", j.library_rel());
    }
    let mut artists: Vec<&str> = sendable
        .iter()
        .filter_map(|j| j.library_rel().split(['/', '\\']).next())
        .collect();
    artists.dedup();
    println!(
        "artists sent: {} — {:?}…",
        artists.len(),
        &artists[..artists.len().min(12)]
    );
}

#[test]
#[ignore = "reads the library"]
fn m4a_codecs_in_the_plan() {
    let list = std::env::var("M4A_LIST").expect("M4A_LIST");
    let (mut aac, mut alac, mut other) = (0, 0, 0);
    for line in std::fs::read_to_string(list).unwrap().lines() {
        match media_ferry::ipod::tags::read(std::path::Path::new(line)).map(|t| t.codec) {
            Ok(c) if c == "aac" => aac += 1,
            Ok(c) if c == "alac" => alac += 1,
            _ => other += 1,
        }
    }
    println!("aac {aac}, alac {alac}, other {other}");
}

#[test]
#[ignore = "needs a Zune on USB"]
fn print_non_ascii_sent_tags() {
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let artists = ["Anti-Flag", "Alkaline Trio", "2 Mello", "Bouncing Souls"];
    for t in s.music_tracks(&mut |_| {}).unwrap() {
        if !artists.contains(&t.album_artist.as_str()) {
            continue;
        }
        for (what, v) in [
            ("title", &t.title),
            ("artist", &t.artist),
            ("album", &t.album),
            ("album artist", &t.album_artist),
        ] {
            if !v.is_ascii() {
                let odd: Vec<String> = v
                    .chars()
                    .filter(|c| !c.is_ascii())
                    .map(|c| format!("{c} U+{:04X}", c as u32))
                    .collect();
                println!("{what}: {v:?}  [{}]", odd.join(", "));
            }
        }
    }
}

/// WRITES TO THE ZUNE: rewrites the title, artist, album and album artist of
/// tracks this app sent (the catalog's `zune_objects`, not matched ones) whose
/// text the Zune can't show, using `objects::zune_text`. With FIX_DRY_RUN set,
/// only lists them. Uses the real catalog (or SONY_SYNC_ROOT's).
#[test]
#[ignore = "writes to a Zune on USB"]
fn fix_text_the_zune_cannot_show() {
    use media_ferry::zune::objects::{zune_text, Link};
    let dry = std::env::var_os("FIX_DRY_RUN").is_some();
    let cat = media_ferry::catalog::Catalog::open(None).expect("catalog");
    let (mut session, _) = open_trusted();
    let ours = cat.zune_objects(&session.found.serial);
    let props = [
        (0xDC44u16, "title"),
        (0xDC46, "artist"),
        (0xDC9A, "album"),
        (0xDC9B, "album artist"),
    ];
    let mut fixed = 0;
    for t in session.music_tracks(&mut |_| {}).unwrap() {
        if ours.get(&t.handle).is_none_or(|o| o.adopted) {
            continue;
        }
        for ((code, what), v) in props
            .iter()
            .zip([&t.title, &t.artist, &t.album, &t.album_artist])
        {
            let clean = zune_text(v);
            if clean == *v {
                continue;
            }
            println!("{:#x} {what}: {v:?} -> {clean:?}", t.handle);
            if !dry {
                Link::set_prop(
                    &mut session,
                    t.handle,
                    *code,
                    &squirt_mtp::dataset::encode_string(&clean),
                )
                .expect("set the property");
                fixed += 1;
            }
        }
    }
    println!(
        "{fixed} propert(ies) rewritten{}",
        if dry { " (dry run)" } else { "" }
    );
}

/// WRITES TO THE ZUNE: deletes the tracks this app sent whose library path
/// starts with RESEND_PREFIX (never matched tracks), then lists the Zune into
/// the real catalog, so the next sync sends them again.
#[test]
#[ignore = "writes to a Zune on USB"]
fn remove_for_resend() {
    use media_ferry::zune::objects::Writer;
    let prefix = std::env::var("RESEND_PREFIX").expect("set RESEND_PREFIX, e.g. Anti-Flag/");
    let mut cat = media_ferry::catalog::Catalog::open(None).expect("catalog");
    let (mut session, storage) = open_trusted();
    let serial = session.found.serial.clone();
    let root = session.found.uri();
    let mut doomed: Vec<u32> = cat
        .zune_objects(&serial)
        .into_values()
        .filter(|o| !o.adopted && o.rel.starts_with(&prefix))
        .map(|o| o.handle)
        .collect();
    doomed.sort();
    println!("removing {} track(s) under {prefix:?}", doomed.len());
    assert!(!doomed.is_empty());
    let before = session.music_tracks(&mut |_| {}).unwrap().len();
    let gone = Writer::new(&mut session, storage).delete_tracks(&doomed);
    assert_eq!(gone.len(), doomed.len(), "all deleted");
    let after = session.music_tracks(&mut |_| {}).unwrap().len();
    println!("{after} tracks on the Zune (was {before})");
    assert_eq!(after, before - doomed.len());
    drop(session);
    let library = AppConfig::load_without_detect().library();
    let stats = media_ferry::zune::library::index(&mut cat, &library, &root, &mut |_| {})
        .expect("list the Zune");
    println!("{}", stats.summary());
}

#[test]
#[ignore = "needs a Zune on USB"]
fn print_names_with() {
    use media_ferry::zune::objects::{Link, ROOT};
    let needle = std::env::var("NAME_HAS").expect("NAME_HAS");
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let storage = s.storages[0];
    for top in ["Music", "Albums", "Artists"] {
        let Some(h) = Link::children(&mut s, storage, ROOT)
            .unwrap()
            .into_iter()
            .find(|(_, n)| n == top)
        else {
            continue;
        };
        let hits: Vec<String> = Link::children(&mut s, storage, h.0)
            .unwrap()
            .into_iter()
            .map(|(_, n)| n)
            .filter(|n| n.contains(&needle))
            .collect();
        println!("{top}: {hits:?}");
    }
}

/// One album per kind of file in the library (DSD aside), none of them on
/// the Zune yet. Override with ZUNE_SYNC_ONLY: library folders, `;` between.
const SYNC_TEST_FOLDERS: &[(&str, &str)] = &[
    ("FLAC", "American Football/[1999] American Football"),
    ("ALAC", "Johnny Cash/Songs Of Our Soil"),
    ("AAC", "Doughboys/Crush"),
    ("MP3", "With the Punches/Keep It Going"),
    ("WAV", "Oasis/(What's The Story) Morning Glory_"),
];

/// WRITES TO THE ZUNE (unless ZUNE_SYNC_DRY is set): a real sync of a few
/// album folders ([`SYNC_TEST_FOLDERS`]), taken straight from the library
/// (not the plan, which leaves out what doesn't fit). It sends every file in
/// them through `zune::upload::run`, converting as needed, with the real
/// catalog, then checks the catalog records each one as on the Zune, so a
/// sync of them sends nothing. Removes nothing; a later full sync removes
/// them if they aren't in its plan.
#[test]
#[ignore = "needs a Zune on USB; writes to it"]
fn sync_one_folder() {
    use media_ferry::catalog::{Catalog, KIND_SOURCE};
    use media_ferry::zune::upload::{self, Upload, Work};
    let folders: Vec<String> = match std::env::var("ZUNE_SYNC_ONLY") {
        Ok(v) => v.split(';').map(str::to_string).collect(),
        Err(_) => SYNC_TEST_FOLDERS
            .iter()
            .map(|(_, f)| f.to_string())
            .collect(),
    };
    let folders: Vec<String> = folders
        .iter()
        .map(|f| f.trim().trim_end_matches('/').replace('\\', "/") + "/")
        .collect();
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let config = AppConfig::load_without_detect();
    // the plugged-in Zune, whether or not it is the active device
    let root = if config.dest_drive().contains(&zune.serial) {
        config.dest_drive()
    } else {
        zune.uri()
    };
    println!("syncing to {root}");
    let mut cat = Catalog::open(None).expect("catalog");
    let src_root = std::path::PathBuf::from(config.source_dir());
    let mut uploads = Vec::new();
    for folder in &folders {
        let mut rows: Vec<_> = cat
            .files_for(KIND_SOURCE, None)
            .into_iter()
            .filter(|r| r.rel.replace('\\', "/").starts_with(folder.as_str()))
            .collect();
        rows.sort_by(|a, b| a.rel.cmp(&b.rel));
        let mb: u64 = rows.iter().map(|r| r.size).sum::<u64>() / 1_000_000;
        let mut kinds: Vec<String> = rows
            .iter()
            .map(|r| media_ferry::ipod::tags::ext_of(&r.rel))
            .collect();
        kinds.dedup();
        println!(
            "{folder}: {} file(s), {mb} MB, {}",
            rows.len(),
            kinds.join(" ")
        );
        assert!(!rows.is_empty(), "no library files under {folder}");
        for r in rows {
            let src = src_root.join(&r.rel);
            uploads.push(Upload {
                src: src.to_string_lossy().into_owned(),
                label: format!("+ {}", r.rel),
                rel: r.rel,
                content_key: r.content_key,
                size: r.size,
            });
        }
    }
    let on_zune = cat.zune_objects(&zune.serial);
    let fold = |s: &str| s.replace('\\', "/").to_lowercase();
    let there: std::collections::HashSet<String> = on_zune.values().map(|o| fold(&o.rel)).collect();
    let already: Vec<&str> = uploads
        .iter()
        .filter(|u| there.contains(&fold(&u.rel)))
        .map(|u| u.rel.as_str())
        .collect();
    assert!(already.is_empty(), "on the Zune already: {already:?}");
    if std::env::var_os("ZUNE_SYNC_DRY").is_some() {
        return;
    }
    let work = Work {
        uploads,
        library: config.library(),
        ..Work::default()
    };
    let mut setup = config.zune_setup();
    setup.lossless |= std::env::var_os("ZUNE_TEST_LOSSLESS").is_some();
    let started = std::time::Instant::now();
    let result = upload::run(
        &checked(&root),
        &config.settings.zune_key_file,
        &setup,
        &mut cat,
        &work,
        &mut |_, _, _| {},
    );
    println!("--- sync log ({:.0}s) ---", started.elapsed().as_secs_f64());
    for l in &result.logs {
        println!("{l}");
    }
    println!(
        "sent {}, skipped {}, failed {}",
        result.copied, result.skipped, result.failed
    );
    // what a sync compares against: each file on the Zune, unchanged
    let table = cat.zune_objects(&zune.serial);
    let missing: Vec<&str> = work
        .uploads
        .iter()
        .filter(|u| {
            !table
                .values()
                .any(|o| fold(&o.rel) == fold(&u.rel) && o.content_key == u.content_key)
        })
        .map(|u| u.rel.as_str())
        .collect();
    println!(
        "recorded as on the Zune: {} of {}",
        work.uploads.len() - missing.len(),
        work.uploads.len()
    );
    assert!(
        missing.is_empty() && result.failed == 0,
        "not recorded: {missing:?}"
    );
}

/// WRITES TO THE ZUNE: one album, "media-ferry lossless", of the files in
/// ZUNE_TEST_TRACKS (one path a line) as WMA Lossless, each titled with its
/// bitrate, and leaves it there to play. Refuses when the album is on it
/// already, and deletes nothing.
#[test]
#[ignore = "writes to a Zune on USB"]
fn write_lossless_album() {
    use media_ferry::zune::convert::{self, Preset};
    use media_ferry::zune::objects::{Link, Writer};
    use media_ferry::zune::upload;
    const ALBUM: &str = "media-ferry lossless";
    let paths = std::env::var("ZUNE_TEST_TRACKS").expect("set ZUNE_TEST_TRACKS");
    let ff = convert::find("").expect("ffmpeg");
    let tmp = tempfile::tempdir().unwrap();
    let mut ready = Vec::new();
    for (i, path) in paths.lines().filter(|l| !l.is_empty()).enumerate() {
        let path = std::path::PathBuf::from(path);
        let upload::Ready::Convert {
            mut track, shape, ..
        } = upload::prepare(&path, "", None)
        else {
            panic!("{path:?} goes as it is");
        };
        upload::as_preset(&mut track, Preset::Lossless);
        let key = i.to_string();
        let out = convert::converted(&ff, tmp.path(), &path, &key, shape, Preset::Lossless)
            .expect("convert");
        let bytes = std::fs::read(&out).unwrap();
        let kbps = bytes.len() as u64 * 8 / track.duration_ms.max(1) as u64;
        track.title = format!("{} kbps from {} kHz", kbps, shape.rate as f64 / 1000.0);
        track.album = ALBUM.into();
        track.album_artist = ALBUM.into();
        track.artist = ALBUM.into();
        track.track_no = i as u16 + 1;
        track.disc = 1;
        println!(
            "{}. {:?}: {:.1} MB",
            i + 1,
            track.title,
            bytes.len() as f64 / 1e6
        );
        ready.push((track, bytes));
    }

    let (mut session, storage) = open_trusted();
    let before = session.music_tracks(&mut |_| {}).unwrap();
    assert!(
        !before.iter().any(|t| t.album == ALBUM),
        "the test album is on the Zune already"
    );
    let mut sent = Vec::new();
    let mut album = 0;
    for (track, bytes) in &ready {
        let t = std::time::Instant::now();
        let pushed = Writer::new(&mut session, storage)
            .push(track, bytes, None, &mut |_| {})
            .expect("upload");
        let mb = bytes.len() as f64 / 1e6;
        println!(
            "sent {:?} at {:.1} MB/s",
            track.title,
            mb / t.elapsed().as_secs_f64()
        );
        sent.push(pushed.handle);
        album = pushed.album;
    }
    let after = session.music_tracks(&mut |_| {}).unwrap();
    assert_eq!(after.len(), before.len() + sent.len());
    for (handle, (_, bytes)) in sent.iter().zip(&ready) {
        let t = after.iter().find(|t| t.handle == *handle).expect("listed");
        assert_eq!((t.format, t.size), (0xB901, bytes.len() as u64));
    }
    assert_eq!(Link::references(&mut session, album).unwrap(), sent);
    println!("{} tracks (was {})", after.len(), before.len());
}

/// Reads the library only: a few files spread over it (LOSSLESS_FILES, default
/// 12) as WMA Lossless. Prints each one's size against its source and the
/// plan's guess, and checks a 16-bit one decodes to exactly its source.
#[test]
#[ignore = "reads the library"]
fn lossless_copies_of_real_files() {
    use media_ferry::catalog::{Catalog, KIND_SOURCE};
    use media_ferry::ipod::tags;
    use media_ferry::zune::convert::{self, Preset, Shape};
    use rayon::prelude::*;
    let want: usize = std::env::var("LOSSLESS_FILES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let ff = convert::find("").expect("ffmpeg");
    let root = std::path::PathBuf::from(AppConfig::load_without_detect().source_dir());
    let cat = Catalog::open(None).expect("catalog");
    let mut rows: Vec<_> = cat
        .files_for(KIND_SOURCE, None)
        .into_iter()
        .filter(|r| {
            let ext = tags::ext_of(&r.rel);
            ext == ".flac" || ext == ".wav" || cat.codec(&r.content_key).as_deref() == Some("alac")
        })
        .collect();
    rows.sort_by(|a, b| a.rel.cmp(&b.rel));
    let step = (rows.len() / want).max(1);
    let picked: Vec<_> = rows.into_iter().step_by(step).take(want).collect();
    let tmp = tempfile::tempdir().unwrap();
    let pcm = |p: &std::path::Path| {
        let out = std::process::Command::new(&ff.path)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(p)
            .args(["-map", "0:a:0", "-f", "s16le", "-"])
            .output()
            .unwrap();
        out.stdout
    };
    picked.par_iter().for_each(|r| {
        // copied first, so the network isn't in the timing
        let ext = tags::ext_of(&r.rel);
        let src = tmp.path().join(format!("{}{ext}", r.content_key.replace([':', '/'], "_")));
        std::fs::copy(root.join(r.rel.replace('\\', "/")), &src).expect("copy");
        let info = tags::read(&src).unwrap_or_default();
        let shape = Shape {
            rate: info.samplerate,
            channels: info.channels,
        };
        let t = std::time::Instant::now();
        let out = convert::converted(&ff, tmp.path(), &src, "", shape, Preset::Lossless).unwrap();
        let secs = t.elapsed().as_secs_f64();
        let (from, to) = (r.size as f64, std::fs::metadata(&out).unwrap().len());
        let guess = convert::lossless_size(&ext, r.size, info.length_ms);
        let exact = info.bits == 16 && matches!(info.samplerate, 44_100 | 48_000) && info.channels == 2;
        println!(
            "{ext} {}/{} {:>4.0}s: {:.1} → {:.1} MB ({:.2}×, {:.2} of the guess, {:.0} kb/s) in {secs:.1}s{}",
            info.bits,
            info.samplerate,
            info.length_ms as f64 / 1000.0,
            from / 1e6,
            to as f64 / 1e6,
            to as f64 / from,
            to as f64 / guess as f64,
            to as f64 * 8.0 / info.length_ms.max(1) as f64,
            if exact { ", exact" } else { "" }
        );
        assert!(!exact || pcm(&src) == pcm(&out), "{} differs", r.rel);
        assert!(to <= guess, "{}: bigger than the plan counts it", r.rel);
    });
}

/// Read-only: the smallest album folders still to send, per file type (an
/// m4a folder's type is its first file's codec), for picking `sync_one_folder`
/// folders.
#[test]
#[ignore = "needs a Zune on USB; reads the library"]
fn print_folders_by_type() {
    use media_ferry::sync::{self, ScanOpts};
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut config = AppConfig::load_without_detect();
    let key = format!("{}{}", device::SERIAL_PREFIX, zune.serial);
    if !config.settings.devices.contains_key(&key) {
        config.settings.devices.insert(
            key.clone(),
            media_ferry::walkman::DeviceProfile {
                name: "Zune".into(),
                internal_serial: key.clone(),
                internal_drive: zune.uri(),
                device_kind: PlayerKind::Zune,
                ..Default::default()
            },
        );
    }
    config.settings.active_device = key;
    let report = sync::build_scan_report(
        &config,
        ScanOpts {
            library: false,
            dest: true,
        },
        &mut |_, _, _| {},
    );
    let jobs = sync::build_copy_jobs(
        &config,
        report.plan.as_ref().expect("a plan"),
        &report.device_scans,
    );
    // folder -> (exts seen, files, bytes, first src)
    let mut folders: std::collections::BTreeMap<
        String,
        (std::collections::BTreeSet<String>, usize, u64, String),
    > = Default::default();
    for j in &jobs {
        let rel = j.library_rel().replace('\\', "/");
        let folder = rel
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let e = folders
            .entry(folder)
            .or_insert_with(|| (Default::default(), 0, 0, j.src.clone()));
        e.0.insert(media_ferry::ipod::tags::ext_of(&j.src));
        e.1 += 1;
        e.2 += j.transfer_bytes;
    }
    let mut by_type: std::collections::BTreeMap<String, Vec<(u64, usize, String, String)>> =
        Default::default();
    for (folder, (exts, n, bytes, first)) in &folders {
        let mut kinds: Vec<String> = exts
            .iter()
            .map(|e| e.trim_start_matches('.').to_string())
            .collect();
        if exts.contains(".m4a") {
            let codec = media_ferry::zune::upload::mp4_codec(std::path::Path::new(first));
            kinds = kinds
                .into_iter()
                .map(|k| {
                    if k == "m4a" {
                        format!("m4a/{codec}")
                    } else {
                        k
                    }
                })
                .collect();
        }
        let all = kinds.join("+");
        by_type
            .entry(all.clone())
            .or_default()
            .push((*bytes, *n, folder.clone(), all));
    }
    for (kind, mut v) in by_type {
        v.sort();
        println!("{kind}: {} folder(s)", v.len());
        for (bytes, n, folder, _) in v.iter().take(4) {
            println!("  {n} files, {:.0} MB — {folder}", *bytes as f64 / 1e6);
        }
    }
}

/// Read-only: device operations, and, per music format, every property the
/// Zune keeps on tracks with how its values spread (how many tracks have a
/// non-zero/non-empty value, and a few examples). For finding play counts
/// and hearts.
#[test]
#[ignore = "needs a Zune on USB"]
fn print_track_props() {
    use squirt_mtp::device::AnyValue;
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let hex = |v: &[u16]| {
        v.iter()
            .map(|f| format!("{f:#06x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    println!("operations: {}", hex(&s.info.operations));
    println!("device props: {}", hex(&s.info.device_properties));
    println!("events: {}", hex(&s.info.events));
    for f in [0xBA05u16, 0xB215, 0xB901] {
        println!(
            "{f:#06x} props supported: {}",
            s.props_supported(f)
                .map(|p| hex(&p))
                .unwrap_or_else(|e| e.to_string())
        );
    }
    for (name, f) in [
        ("MP3", 0x3009u16),
        ("WMA", 0xB901),
        ("M4A", 0xB215),
        ("playlist", 0xBA05),
    ] {
        let objs = match s.prop_list(0xFFFF_FFFF, f, 0) {
            Ok(o) => o,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        println!("== {name}: {} objects", objs.len());
        let mut by: std::collections::BTreeMap<u16, (usize, usize, Vec<String>)> =
            Default::default();
        for props in objs.values() {
            for (code, v) in props {
                let e = by.entry(*code).or_default();
                e.0 += 1;
                let shown = format!("{v:?}");
                let blank = matches!(v, AnyValue::Str(s) if s.is_empty())
                    || shown.ends_with("(0)")
                    || shown == "None";
                if !blank {
                    e.1 += 1;
                    if e.2.len() < 4 && !e.2.contains(&shown) {
                        e.2.push(shown.chars().take(60).collect());
                    }
                }
            }
        }
        for (code, (n, set, ex)) in by {
            println!("  {code:#06x}: {set}/{n} set  e.g. {}", ex.join(" | "));
        }
    }
}

/// Read-only: every music track's properties, one line per (handle, property),
/// written to PROPS_OUT, to diff before and after changing something on the
/// device (a heart, a play).
#[test]
#[ignore = "needs a Zune on USB"]
fn dump_track_props() {
    use std::io::Write;
    let out = std::env::var("PROPS_OUT").expect("PROPS_OUT");
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
    let mut n = 0;
    for fmt in [0x3009u16, 0xB901, 0xB215, 0xBA03, 0xBA05, 0xB218] {
        let objs = s.prop_list(0xFFFF_FFFF, fmt, 0).unwrap();
        let mut handles: Vec<_> = objs.keys().copied().collect();
        handles.sort();
        for h in handles {
            let props = &objs[&h];
            let name = format!("{:?}", props.get(&0xDC44));
            let mut codes: Vec<_> = props.keys().copied().collect();
            codes.sort();
            for c in codes {
                writeln!(f, "{fmt:#06x} {h:#010x} {c:#06x} {:?}  [{name}]", props[&c]).unwrap();
                n += 1;
            }
        }
    }
    println!("{n} lines to {out}");
}

/// Read-only: what a sync's plays and likes steps would do. Reads the Zune,
/// the catalog and your ListenBrainz loves; writes nothing.
#[test]
#[ignore = "needs a Zune on USB and ListenBrainz"]
fn zune_plays_and_likes_dry_run() {
    let config = AppConfig::load_without_detect();
    let root = config.internal_drive();
    let serial = device::serial_of(&root)
        .expect("the Zune is the active device")
        .to_string();
    let tracks = media_ferry::zune::stats::read_tracks(&root).expect("read the Zune");
    let cat = media_ferry::catalog::Catalog::open(None).unwrap();
    let seen = cat.zune_plays(&serial);
    let played: Vec<_> = tracks.iter().filter(|t| t.plays > 0).collect();
    println!(
        "{} tracks, {} with plays ({} plays), podcasts {}",
        tracks.len(),
        played.len(),
        played.iter().map(|t| t.plays).sum::<u32>(),
        tracks.iter().filter(|t| t.podcast).count()
    );
    match &seen {
        None => println!("plays: first read — would record the counts and send nothing"),
        Some(s) => {
            let e = media_ferry::zune::stats::new_plays(&tracks, Some(s), 0);
            println!("plays: {} would be queued", e.len());
        }
    }
    for t in tracks.iter().filter(|t| t.rating != 0) {
        println!("rated {}: {} — {}", t.rating, t.artist, t.title);
    }
    let mut session = media_ferry::likes::Session::new();
    let plan = session.refresh(&mut |_| {});
    for (name, v) in &plan.views {
        println!(
            "view {name}: {} track(s), available {}, {}",
            v.count(),
            v.available,
            v.note
        );
    }
    for (name, s) in &plan.sinks {
        println!(
            "sink {name}: +{} -{} enabled {} {}",
            s.add.len(),
            s.remove.len(),
            s.enabled,
            s.note
        );
        for k in s.add.iter().take(5) {
            println!("    + {}", plan.label(k));
        }
        for k in s.remove.iter().take(5) {
            println!("    - {}", plan.label(k));
        }
    }
    println!(
        "first run: {}, desired: {}",
        plan.first_run,
        plan.desired.len()
    );
    let applied = session.apply(true, &mut |_| {});
    for l in applied.logs {
        println!("dry run: {l}");
    }
}

/// WRITES TO THE ZUNE: sets the rating of the track titled HEART_TITLE (the
/// first one found) to HEART_RATING (default 8, a heart; 0 clears it), then
/// reads it back.
#[test]
#[ignore = "writes to a Zune on USB"]
fn heart_one_track() {
    use media_ferry::zune::stats;
    let title = std::env::var("HEART_TITLE").expect("HEART_TITLE");
    let rating: u8 = std::env::var("HEART_RATING")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(stats::HEART);
    let config = AppConfig::load_without_detect();
    let root = config.internal_drive();
    let tracks = stats::read_tracks(&root).expect("read the Zune");
    let artist = std::env::var("HEART_ARTIST").unwrap_or_default();
    let t = tracks
        .iter()
        .find(|t| t.title == title && (artist.is_empty() || t.artist == artist))
        .unwrap_or_else(|| panic!("no track titled {title:?} by {artist:?}"));
    println!(
        "{} — {} ({:#x}): rating {} → {rating}",
        t.artist, t.title, t.handle, t.rating
    );
    let n = stats::set_ratings(
        &checked(&root),
        &config.settings.zune_key_file,
        &[(t.handle, rating)],
    )
    .expect("set the rating");
    assert_eq!(n, 1);
    let after = stats::read_tracks(&root).expect("read the Zune again");
    let now = after
        .iter()
        .find(|x| x.handle == t.handle)
        .expect("still there")
        .rating;
    println!("read back: {now}");
    assert_eq!(now, rating);
}

/// WRITES TO THE ZUNE: a playlist "media-ferry test" of the first five AFI
/// tracks Media Ferry knows are on the Zune (album order), through the same
/// code a sync uses. With PLAYLIST_REMOVE set, removes it instead. Uses the
/// real catalog's `zune_playlists`, so a sync manages it after.
#[test]
#[ignore = "writes to a Zune on USB"]
fn playlist_test() {
    use media_ferry::zune::{objects::Writer, playlists};
    use std::collections::BTreeMap;
    let mut cat = media_ferry::catalog::Catalog::open(None).expect("catalog");
    let (mut session, storage) = open_trusted();
    let serial = session.found.serial.clone();
    let mut afi: Vec<_> = cat
        .zune_objects(&serial)
        .into_values()
        .filter(|o| o.rel.starts_with("AFI/"))
        .collect();
    afi.sort_by(|a, b| a.rel.cmp(&b.rel));
    let wanted: BTreeMap<String, Vec<u32>> = if std::env::var_os("PLAYLIST_REMOVE").is_some() {
        BTreeMap::new()
    } else {
        for o in afi.iter().take(5) {
            println!("  {}", o.rel);
        }
        BTreeMap::from([(
            "media-ferry test".to_string(),
            afi.iter().take(5).map(|o| o.handle).collect(),
        )])
    };
    let made: std::collections::HashMap<String, u32> = cat
        .zune_playlists(&serial)
        .into_iter()
        .filter(|(t, _)| t == "media-ferry test")
        .collect();
    let mut result = media_ferry::sync::SyncResult::default();
    let now = playlists::apply(
        &mut Writer::new(&mut session, storage),
        &wanted,
        &made,
        &mut result,
    );
    for l in &result.logs {
        println!("{l}");
    }
    let mut all = cat.zune_playlists(&serial);
    all.remove("media-ferry test");
    all.extend(now.clone());
    cat.set_zune_playlists(&serial, &all).unwrap();
    use media_ferry::zune::objects::Link;
    if let Some(&h) = now.get("media-ferry test") {
        let refs = session.references(h).unwrap();
        println!("on the Zune: playlist {h:#x} with {} track(s)", refs.len());
        assert_eq!(refs.len(), wanted["media-ferry test"].len());
    } else {
        println!("removed");
    }
    assert!(
        !result.logs.iter().any(|l| l.starts_with('!')),
        "{:?}",
        result.logs
    );
}

/// Read-only: records a dozen of the Zune's tracks, as the raw
/// GetObjectPropList bytes it sends, for the replay tests. Names, file names,
/// genres and IDs are replaced; numbers, dates and the shape of each value are
/// kept byte for byte. Writes `tests/fixtures/zune/classic-tracks.mtp`, and
/// refuses if any original text is still in it.
#[test]
#[ignore = "needs a Zune on USB"]
fn record_tracks_for_replay() {
    use media_ferry::zune::device::{join_prop_list, split_prop_list, RawProp};
    use squirt_mtp::dataset::encode_string;
    use squirt_mtp::device::AnyValue;
    use std::collections::{BTreeMap, HashMap};

    let zune = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&zune.serial, None).expect("open the Zune");
    let mut all: BTreeMap<u32, HashMap<u16, AnyValue>> = BTreeMap::new();
    for fmt in [0x3009u16, 0xB901, 0xB215] {
        all.extend(s.prop_list(0xFFFF_FFFF, fmt, 0).expect("read tracks"));
    }
    fn int(p: &HashMap<u16, AnyValue>, c: u16) -> i128 {
        match p.get(&c) {
            Some(AnyValue::Int(v)) => *v,
            _ => 0,
        }
    }
    fn text(p: &HashMap<u16, AnyValue>, c: u16) -> String {
        match p.get(&c) {
            Some(AnyValue::Str(v)) => v.clone(),
            _ => String::new(),
        }
    }
    // what the replay needs to see, each picked once where the Zune has it
    type Want = Box<dyn Fn(&HashMap<u16, AnyValue>) -> bool>;
    let wants: Vec<(&str, Want)> = vec![
        ("mp3", Box::new(|p| int(p, 0xDC02) == 0x3009)),
        ("mp3", Box::new(|p| int(p, 0xDC02) == 0x3009)),
        ("wma", Box::new(|p| int(p, 0xDC02) == 0xB901)),
        ("aac", Box::new(|p| int(p, 0xDC02) == 0xB215)),
        (
            "played",
            Box::new(|p| int(p, 0xDC91) > 0 && int(p, 0xDA9E) == 0),
        ),
        (
            "played",
            Box::new(|p| int(p, 0xDC91) > 2 && int(p, 0xDA9E) == 0),
        ),
        ("heart", Box::new(|p| int(p, 0xDC8A) == 8)),
        ("broken heart", Box::new(|p| int(p, 0xDC8A) == 3)),
        ("podcast", Box::new(|p| int(p, 0xDA9E) != 0)),
        ("size 0", Box::new(|p| int(p, 0xDC04) == 0)),
        (
            "no track number",
            Box::new(|p| int(p, 0xDC8B) == 0 && int(p, 0xDA9E) == 0),
        ),
        ("not ASCII", Box::new(|p| !text(p, 0xDC44).is_ascii())),
    ];
    let mut picked: Vec<u32> = Vec::new();
    for (why, want) in &wants {
        match all.iter().find(|(h, p)| !picked.contains(h) && want(p)) {
            Some((&h, _)) => {
                println!("{h:#010x}: {why}");
                picked.push(h);
            }
            None => println!("(none on this Zune: {why})"),
        }
    }
    // a second track from the album of the first, for album grouping
    if let Some(&first) = picked.first() {
        let album = text(&all[&first], 0xDC9A);
        if let Some((&h, _)) = all
            .iter()
            .find(|(h, p)| !picked.contains(h) && text(p, 0xDC9A) == album)
        {
            println!("{h:#010x}: same album as {first:#010x}");
            picked.push(h);
        }
    }

    // stand-ins: the same text always gets the same stand-in
    let mut names: HashMap<(u16, String), String> = HashMap::new();
    let mut stand_in = |code: u16, original: &str| -> String {
        let n = names.len() + 1;
        // an artist is the same person as artist and as album artist
        let key = if code == 0xDC9B { 0xDC46 } else { code };
        names
            .entry((key, original.to_string()))
            .or_insert_with(|| match code {
                0xDC46 | 0xDC9B => format!("Artist {n}"),
                0xDC9A => format!("Album {n}"),
                0xDC44 if original.is_ascii() => format!("Title {n}"),
                0xDC44 => format!("Títle {n} — ünïcode"),
                0xDC8C => format!("Genre {n}"),
                0xDC07 => {
                    let ext = original.rsplit_once('.').map(|(_, e)| e).unwrap_or("bin");
                    format!("File {n}.{ext}")
                }
                _ => format!("Text {n}"),
            })
            .clone()
    };
    let mut originals: Vec<String> = Vec::new();
    let mut items: Vec<RawProp> = Vec::new();
    for (i, &h) in picked.iter().enumerate() {
        let raw = s.prop_list_raw(h, 0, 0).expect("read one track");
        for mut p in split_prop_list(&raw).expect("a whole ObjectPropList") {
            match (p.datatype, p.code) {
                // dates stay: they are when the music came out or was added
                (0xFFFF, 0xDC47) => {}
                (0xFFFF, code) => {
                    let original = match all[&h].get(&code) {
                        Some(AnyValue::Str(v)) => v.clone(),
                        _ => String::new(),
                    };
                    if !original.is_empty() {
                        originals.push(original.clone());
                        p.value = encode_string(&stand_in(code, &original));
                    }
                }
                // persistent IDs
                (0x0009 | 0x000A, _) => p.value = [i as u8 + 1; 16].to_vec(),
                _ => {}
            }
            items.push(p);
        }
    }
    let out = join_prop_list(&items);
    for o in &originals {
        let needle = encode_string(o);
        // the length byte and terminator aside, the UTF-16 text itself
        let body = &needle[1..needle.len() - 2];
        assert!(
            body.len() < 4 || !out.windows(body.len()).any(|w| w == body),
            "original text left in the fixture"
        );
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/zune/classic-tracks.mtp");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &out).unwrap();
    println!(
        "{} tracks, {} properties, {} bytes to {}",
        picked.len(),
        items.len(),
        out.len(),
        path.display()
    );
}

/// Reads the library: a full index into the catalog behind SONY_SYNC_ROOT (a
/// copy), then how many files of each format have tags.
#[test]
#[ignore = "reads the library"]
fn full_library_index() {
    assert!(
        std::env::var_os("SONY_SYNC_ROOT").is_some(),
        "set SONY_SYNC_ROOT to a copy"
    );
    let config = AppConfig::load_without_detect();
    let started = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    let result = media_ferry::sync::index_library(&config, true, &mut |what, i, n| {
        if last.elapsed().as_secs() >= 30 {
            last = std::time::Instant::now();
            println!("  {i}/{n} {what}");
        }
    });
    println!("{:.0}s", started.elapsed().as_secs_f64());
    for l in &result.logs {
        println!("{l}");
    }
    let cat = media_ferry::catalog::Catalog::open(None).unwrap();
    let mut by: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    for r in cat.files_for(media_ferry::catalog::KIND_SOURCE, None) {
        let e = by.entry(r.suffix.clone()).or_default();
        e.0 += 1;
        if !r.artist.is_empty() && !r.album.is_empty() {
            e.1 += 1;
        }
    }
    for (suffix, (n, tagged)) in by {
        println!("{suffix}: {tagged} of {n} with artist and album");
    }
}

/// WRITES TO THE ZUNE: deletes every podcast episode on it (tracks with a
/// podcast reference), then lists what is left in Podcasts and the free space.
#[test]
#[ignore = "writes to a Zune on USB"]
fn remove_podcast_episodes() {
    use media_ferry::zune::objects::{Link, Writer};
    let (mut session, storage) = open_trusted();
    let free = |s: &mut device::Session| s.storage().unwrap().iter().map(|x| x.free).sum::<u64>();
    let before = free(&mut session);
    let episodes: Vec<_> = session
        .music_tracks(&mut |_| {})
        .unwrap()
        .into_iter()
        .filter(|t| t.podcast)
        .collect();
    let bytes: u64 = episodes.iter().map(|t| t.size).sum();
    println!(
        "{} episode(s), {:.1} GB",
        episodes.len(),
        bytes as f64 / 1e9
    );
    let mut w = Writer::new(&mut session, storage);
    let mut failed = 0;
    for t in &episodes {
        if let Err(e) = w.remove_object(t.handle) {
            failed += 1;
            println!("! {:#010x} {}: {e}", t.handle, t.title);
        }
    }
    let left = session
        .music_tracks(&mut |_| {})
        .unwrap()
        .into_iter()
        .filter(|t| t.podcast)
        .count();
    let after = free(&mut session);
    println!(
        "deleted {}, failed {failed}, episodes left {left}; free {:.2} GB -> {:.2} GB",
        episodes.len() - failed,
        before as f64 / 1e9,
        after as f64 / 1e9
    );
    let podcasts = session
        .children(storage, 0xFFFF_FFFF)
        .unwrap()
        .into_iter()
        .find(|(_, n)| n == "Podcasts")
        .map(|(h, _)| h);
    if let Some(h) = podcasts {
        for (c, name) in session.children(storage, h).unwrap() {
            println!("  Podcasts/{name} ({c:#010x})");
        }
    }
    assert_eq!((failed, left), (0, 0));
}

/// WRITES TO THE ZUNE: deletes the tracks of one album (REMOVE_ALBUM, its
/// exact name on the Zune) that this computer didn't send, with their album
/// object once empty. For taking off copies the Zune can't play before
/// sending them again with `sync_one_folder`.
#[test]
#[ignore = "writes to a Zune on USB"]
fn remove_album_tracks() {
    use media_ferry::zune::objects::Writer;
    let album = std::env::var("REMOVE_ALBUM").expect("set REMOVE_ALBUM");
    let cat = media_ferry::catalog::Catalog::open(None).expect("catalog");
    let (mut session, storage) = open_trusted();
    let serial = session.found.serial.clone();
    let ours = cat.zune_objects(&serial);
    let tracks = session.music_tracks(&mut |_| {}).unwrap();
    let doomed: Vec<_> = tracks
        .iter()
        .filter(|t| t.album == album && ours.get(&t.handle).is_none_or(|o| o.adopted))
        .collect();
    for t in &doomed {
        println!(
            "  {:#010x} {:02} {} ({:.1} MB)",
            t.handle,
            t.track_no,
            t.title,
            t.size as f64 / 1e6
        );
    }
    assert!(!doomed.is_empty(), "no tracks of {album:?}");
    let handles: Vec<u32> = doomed.iter().map(|t| t.handle).collect();
    let gone = Writer::new(&mut session, storage).delete_tracks(&handles);
    let left = session
        .music_tracks(&mut |_| {})
        .unwrap()
        .iter()
        .filter(|t| t.album == album)
        .count();
    println!(
        "deleted {} of {}; {left} left on the Zune",
        gone.len(),
        handles.len()
    );
    assert_eq!((gone.len(), left), (handles.len(), 0));
}

/// WRITES TO THE ZUNE: deletes the podcast series in Podcasts that have no
/// episodes left. Refuses while any episode is on the Zune; a series with
/// anything under it is kept, and the Podcasts folder itself is never touched.
#[test]
#[ignore = "writes to a Zune on USB"]
fn remove_empty_podcast_series() {
    use media_ferry::zune::objects::{Link, Writer};
    let (mut session, storage) = open_trusted();
    let episodes = session
        .music_tracks(&mut |_| {})
        .unwrap()
        .into_iter()
        .filter(|t| t.podcast)
        .count();
    assert_eq!(episodes, 0, "episodes are still on the Zune");
    let podcasts = session
        .children(storage, 0xFFFF_FFFF)
        .unwrap()
        .into_iter()
        .find(|(_, n)| n == "Podcasts")
        .map(|(h, _)| h)
        .expect("no Podcasts folder");
    let mut empty = Vec::new();
    for (h, name) in session.children(storage, podcasts).unwrap() {
        let inside = session.children(storage, h).unwrap().len();
        println!("  Podcasts/{name} ({h:#010x}): {inside} inside");
        if inside == 0 {
            empty.push((h, name));
        }
    }
    let mut w = Writer::new(&mut session, storage);
    let mut failed = 0;
    for (h, name) in &empty {
        if let Err(e) = w.remove_object(*h) {
            failed += 1;
            println!("! {h:#010x} {name}: {e}");
        }
    }
    let left: Vec<String> = session
        .children(storage, podcasts)
        .unwrap()
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    println!(
        "deleted {}, failed {failed}; left in Podcasts: {left:?}",
        empty.len() - failed
    );
    assert_eq!(failed, 0);
}

/// Every object on the Zune below the root, by format: (handle, format, name).
fn zune_inventory(session: &mut device::Session, storage: u32) -> Vec<(u32, u16, String)> {
    use media_ferry::zune::objects::{format, zprop, Link, ROOT};
    let mut out = Vec::new();
    let mut todo = vec![ROOT];
    while let Some(parent) = todo.pop() {
        for (h, name) in session.children(storage, parent).unwrap() {
            let f = session
                .prop_raw(h, zprop::OBJECT_FORMAT)
                .ok()
                .filter(|r| r.len() >= 2)
                .map(|r| u16::from_le_bytes([r[0], r[1]]))
                .unwrap_or(0);
            if f == format::FOLDER {
                todo.push(h);
            }
            out.push((h, f, name));
        }
    }
    out
}

/// WRITES TO THE ZUNE when CLEAR_ZUNE is its serial: deletes every track on it
/// (other software's too), then any album, artist and playlist objects left.
/// Folders stay. Without CLEAR_ZUNE it only counts what would go.
#[test]
#[ignore = "writes to a Zune on USB"]
fn clear_zune() {
    use media_ferry::zune::objects::{format, Writer};
    let (mut session, storage) = open_trusted();
    let serial = session.found.serial.clone();
    let tracks: Vec<u32> = session
        .music_tracks(&mut |_| {})
        .unwrap()
        .iter()
        .map(|t| t.handle)
        .collect();
    let count = |inv: &[(u32, u16, String)]| {
        let mut by: std::collections::BTreeMap<u16, usize> = Default::default();
        for (_, f, _) in inv {
            *by.entry(*f).or_default() += 1;
        }
        by.iter()
            .map(|(f, n)| format!("{f:#06x}×{n}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let free = |s: &mut device::Session| {
        s.storage().unwrap().iter().map(|x| x.free).sum::<u64>() as f64 / 1e9
    };
    let inv = zune_inventory(&mut session, storage);
    println!(
        "{serial}: {} tracks; objects {}; {:.2} GB free",
        tracks.len(),
        count(&inv),
        free(&mut session)
    );
    if std::env::var("CLEAR_ZUNE").ok().as_deref() != Some(serial.as_str()) {
        println!("set CLEAR_ZUNE={serial} to delete them");
        return;
    }
    let gone = Writer::new(&mut session, storage).delete_tracks(&tracks);
    println!("tracks deleted {} of {}", gone.len(), tracks.len());
    let rest: Vec<(u32, String)> = zune_inventory(&mut session, storage)
        .into_iter()
        .filter(|(_, f, _)| [format::ALBUM, format::ARTIST, format::PLAYLIST].contains(f))
        .map(|(h, _, n)| (h, n))
        .collect();
    let mut w = Writer::new(&mut session, storage);
    let mut failed = 0;
    for (h, n) in &rest {
        if let Err(e) = w.remove_object(*h) {
            failed += 1;
            println!("! {h:#010x} {n}: {e}");
        }
    }
    let left = session.music_tracks(&mut |_| {}).unwrap().len();
    let inv = zune_inventory(&mut session, storage);
    println!(
        "albums/artists/playlists deleted {}, failed {failed}; {left} tracks left; objects {}; {:.2} GB free",
        rest.len() - failed,
        count(&inv),
        free(&mut session)
    );
    assert_eq!((gone.len(), left, failed), (tracks.len(), 0, 0));
}

/// Resets the plugged-in Zune on USB (as a replug would; nothing on it
/// changes), then opens a trusted session and reads its space.
#[test]
#[ignore = "resets a Zune on USB"]
fn usb_reset_brings_the_zune_back() {
    let found = device::list().into_iter().next().expect("no Zune on USB");
    let t = std::time::Instant::now();
    assert!(device::usb_reset(&found.serial), "it did not come back");
    println!("back on the bus after {:.1}s", t.elapsed().as_secs_f64());
    let (mut session, _) = open_trusted();
    let free: u64 = session.storage().unwrap().iter().map(|s| s.free).sum();
    println!(
        "session open: {} · {:.2} GB free",
        session.found.serial,
        free as f64 / 1e9
    );
}

/// What the plugged-in Zune says it supports of what artist backgrounds need:
/// the operations of its USB network link, and an id on artist objects. Reads only.
#[test]
#[ignore = "needs a Zune on USB"]
fn print_artist_background_support() {
    let found = device::list().into_iter().next().expect("no Zune on USB");
    let mut s = device::Session::open(&found.serial, None).unwrap();
    println!("{} · firmware {}", found.model.name(), s.firmware());
    for op in [
        0x9217u16, 0x9218, 0x9219, 0x922B, 0x922C, 0x922D, 0x922F, 0x9230, 0x9231,
    ] {
        println!("{op:#06x}: {}", s.info.operations.contains(&op));
    }
    match s.props_supported(0xB218) {
        Ok(p) => println!(
            "artist props {p:04x?} · id (0xDA97): {}",
            p.contains(&0xDA97)
        ),
        Err(e) => println!("artist objects: {e}"),
    }
}

/// WRITES TO THE ZUNE: adds the MP3 in ZUNE_TEST_TRACK once for each artist in
/// ZUNE_ARTISTS ("AFI;Bob Dylan"; "Name=UUID" also
/// sets its id), in the album "media-ferry test", so the HD
/// counts them as just added. `write_test_2_remove` takes them off again.
#[test]
#[ignore = "writes to a Zune on USB"]
fn add_test_song_for_artists() {
    use media_ferry::zune::{objects::Writer, upload};
    let path = std::path::PathBuf::from(std::env::var("ZUNE_TEST_TRACK").unwrap());
    let upload::Ready::Track(track) = upload::prepare(&path, "", None) else {
        panic!("needs a file the Zune plays as it is");
    };
    let bytes = std::fs::read(&path).unwrap();
    let (mut session, storage) = open_trusted();
    let mut ids = Vec::new();
    let mut w = Writer::new(&mut session, storage);
    for artist in std::env::var("ZUNE_ARTISTS").unwrap().split(';') {
        let (artist, id) = artist.split_once('=').unwrap_or((artist, ""));
        ids.push((artist.to_string(), id.to_string()));
        let mut t = track.clone();
        t.title = format!("{artist} test");
        t.artist = artist.into();
        t.album_artist = artist.into();
        t.album = TEST_ALBUM.into();
        let p = w.push(&t, &bytes, None, &mut |_| {}).expect("upload");
        println!(
            "{artist}: track {:#010x}, album {:#010x}",
            p.handle, p.album
        );
    }
    for a in session.artists().unwrap() {
        if let Some((_, id)) = ids.iter().find(|(n, id)| *n == a.name && !id.is_empty()) {
            session.set_artist_id(a.handle, id).unwrap();
            println!("{}: id set on {:#010x}", a.name, a.handle);
        }
    }
}

/// WRITES TO THE ZUNE: the sync's artist picture step, with the music folder in
/// ZUNE_LIBRARY. Uses a catalog of its own, so nothing counts as sent already,
/// or the app's with ZUNE_APP_CATALOG set.
#[test]
#[ignore = "writes to a Zune on USB"]
fn send_artist_pictures() {
    let library = media_ferry::library::Library::one(&std::env::var("ZUNE_LIBRARY").unwrap());
    let root = device::first_plugged().expect("no Zune on USB");
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("c.sqlite");
    let key = AppConfig::load_without_detect().credentials.fanart_key;
    let finder = std::env::var_os("ZUNE_DOWNLOAD")
        .map(|_| media_ferry::zune::artist_find::Finder::new(&key));
    let app = std::env::var("ZUNE_APP_CATALOG").is_ok();
    let mut cat = media_ferry::catalog::Catalog::open((!app).then_some(own.as_path())).unwrap();
    let started = std::time::Instant::now();
    let report = media_ferry::zune::artists::sync(
        &checked(&root),
        "",
        &library,
        finder.as_ref(),
        &mut cat,
        &mut |l, _, _| println!("{:6.1}s {l}", started.elapsed().as_secs_f64()),
    )
    .expect("artist pictures");
    println!("{report:?} in {:.1}s", started.elapsed().as_secs_f64());
    println!("{:?}", report.summary());
}

/// The playlists the active Zune would get, with how many of their tracks are
/// on it. WRITES THEM TO THE ZUNE with PLAYLISTS_WRITE set, as a sync does.
/// Uses the real settings and catalog.
#[test]
#[ignore = "needs a Zune on USB and the library"]
fn planned_playlists() {
    use media_ferry::sync::{self, ScanOpts};
    let mut config = AppConfig::load_without_detect();
    let zune = device::list().into_iter().next().expect("no Zune on USB");
    config.settings.active_device = format!("{}{}", device::SERIAL_PREFIX, zune.serial);
    let opts = ScanOpts {
        library: false,
        dest: true,
    };
    let report = sync::build_scan_report(&config, opts, &mut |_, _, _| {});
    let plan = report.plan.as_ref().expect("a plan");
    let (playlists, all) = plan.zune_playlists();
    let mut cat = media_ferry::catalog::Catalog::open(None).unwrap();
    let on: std::collections::HashSet<String> = cat
        .zune_objects(&zune.serial)
        .into_values()
        .map(|o| media_ferry::storage::fold_rel(&o.rel))
        .collect();
    for (name, tracks) in &playlists {
        let missing: Vec<_> = tracks
            .iter()
            .filter(|t| !on.contains(&media_ferry::storage::fold_rel(t)))
            .collect();
        println!(
            "{name}: {} track(s), {} not on the Zune {:?}",
            tracks.len(),
            missing.len(),
            &missing[..missing.len().min(3)]
        );
    }
    println!("every source read: {all}");
    if std::env::var_os("PLAYLISTS_WRITE").is_some() {
        let mut result = sync::SyncResult::default();
        let keys = config.settings.zune_key_file.clone();
        media_ferry::zune::playlists::sync(
            &checked(&zune.uri()),
            &keys,
            &playlists,
            all,
            &mut cat,
            &mut result,
        );
        println!("{:#?}", result.logs);
    }
}

const TEST_PODCAST: &str = "Media Ferry test";

/// WRITES TO THE ZUNE, step 1 of 2: puts ZUNE_TEST_TRACK (an MP3 or AAC file)
/// on it as an episode of the podcast "Media Ferry test" and leaves it there,
/// to check under Podcasts that it shows, plays and resumes.
#[test]
#[ignore = "writes to a Zune on USB"]
fn write_podcast_1_add() {
    use media_ferry::zune::objects::{Episode, Show, Writer};
    use media_ferry::zune::{podcasts, upload};
    let path =
        std::path::PathBuf::from(std::env::var("ZUNE_TEST_TRACK").expect("set ZUNE_TEST_TRACK"));
    let upload::Ready::Track(track) = upload::prepare(&path, "", None) else {
        panic!("an MP3 or AAC file");
    };
    let show = Show {
        title: TEST_PODCAST.into(),
        author: "Media Ferry".into(),
        url: "https://example.com/media-ferry-test.xml".into(),
    };
    let episode = Episode {
        title: format!("Test episode: {}", track.extension),
        author: show.author.clone(),
        description: "A test from Media Ferry. It can be deleted.".into(),
        url: format!("https://example.com/test.{}", track.extension),
        published: "20261222T110000.0".into(),
        duration_ms: track.duration_ms,
        format: track.format,
        extension: track.extension,
    };
    let bytes = std::fs::read(&path).unwrap();
    let cover = upload::cover_jpeg(&path);
    let (mut session, storage) = open_trusted();
    let before = podcasts::list(&mut session).unwrap();
    let handle = Writer::new(&mut session, storage)
        .push_episode(&show, &episode, &bytes, cover.as_deref(), &mut |_| {})
        .expect("upload");
    let after = podcasts::list(&mut session).unwrap();
    let ours = after.iter().find(|e| e.handle == handle);
    println!("{ours:?}");
    assert_eq!(ours.expect("listed as an episode").show, TEST_PODCAST);
    assert_eq!(after.len(), before.len() + 1);
}

/// WRITES TO THE ZUNE, step 2 of 2: prints where the test episodes were left,
/// then deletes them.
#[test]
#[ignore = "writes to a Zune on USB"]
fn write_podcast_2_remove() {
    use media_ferry::zune::{objects::Writer, podcasts};
    let (mut session, storage) = open_trusted();
    let before = podcasts::list(&mut session).unwrap();
    let ours: Vec<_> = before.iter().filter(|e| e.show == TEST_PODCAST).collect();
    for e in &ours {
        println!(
            "{}: {} play(s), left at {} ms",
            e.title, e.plays, e.place_ms
        );
        Writer::new(&mut session, storage)
            .remove_episode(e.handle)
            .expect("delete");
    }
    let after = podcasts::list(&mut session).unwrap();
    assert_eq!(after.len(), before.len() - ours.len());
}
