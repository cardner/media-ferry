//! README screenshots: draws the real screens from a demo library and writes
//! each frame as an HTML page (one positioned cell per character), which
//! `scripts/readme-shots.sh` turns into the PNGs under `assets/screens/`.
//! The animations are written straight to GIFs, from the same widgets drawn
//! frame by frame.
//!
//! Ignored by `cargo test`; the script runs it with `SONY_SYNC_ROOT`,
//! `SONY_SYNC_CATALOG`, `SONY_SYNC_CREDENTIALS` and `README_SHOTS_OUT` set.

use super::task::{ProgressUnit, TaskKind};
use super::{App, Screen};
use crate::player::PlayerKind;
use crate::settings::{Job, SettingId};
use crate::walkman::DetectedDevice;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

const W: u16 = 140;
const H: u16 = 42;

fn css(color: Color, fallback: &str) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Reset => fallback.into(),
        Color::Black => "#000".into(),
        Color::White | Color::Gray => "#d7dde4".into(),
        Color::DarkGray => "#5b636d".into(),
        Color::Green | Color::LightGreen => "#4ade80".into(),
        Color::Red | Color::LightRed => "#ff8a8a".into(),
        Color::Yellow | Color::LightYellow => "#ffcf73".into(),
        Color::Cyan | Color::LightCyan => "#67e8f9".into(),
        Color::Blue | Color::LightBlue => "#7aa2f7".into(),
        Color::Magenta | Color::LightMagenta => "#c792ea".into(),
        _ => fallback.into(),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn shot(app: &mut App, name: &str) {
    app.drives.read_now(&app.config);
    let app = &*app;
    let out = std::env::var("README_SHOTS_OUT").expect("README_SHOTS_OUT");
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    super::pictures::PLACEMENTS.with_borrow_mut(Vec::clear);
    terminal.draw(|f| super::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer();
    let (cw, ch) = (9, 20);
    // Player pictures, laid over their cells the way iTerm2 shows them.
    let mut pictures = String::new();
    for (p, picture, connected) in super::pictures::PLACEMENTS.take() {
        let png = crate::sprites::png(picture, connected);
        let mut b64 = Vec::new();
        crate::termimg::base64(&mut b64, &png);
        let _ = write!(
            pictures,
            "<img style=\"left:{}px;top:{}px;width:{}px;height:{}px\" src=\"data:image/png;base64,{}\">",
            p.x as i32 * cw,
            p.y as i32 * ch,
            p.cols as i32 * cw,
            p.rows as i32 * ch,
            String::from_utf8(b64).unwrap()
        );
    }
    let mut bg = String::new();
    let mut fg = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            let (left, top) = (x as i32 * cw, y as i32 * ch);
            let back = css(cell.bg, "#0d1014");
            let _ = write!(
                bg,
                "<i style=\"left:{left}px;top:{top}px;background:{back}\"></i>"
            );
            let sym = cell.symbol();
            if sym.trim().is_empty() {
                continue;
            }
            let mut style = format!(
                "left:{left}px;top:{top}px;color:{}",
                css(cell.fg, "#d7dde4")
            );
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:700");
            }
            let class = if sym.chars().all(|c| ('\u{2500}'..='\u{259f}').contains(&c)) {
                " class=b"
            } else {
                ""
            };
            let _ = write!(fg, "<b{class} style=\"{style}\">{}</b>", escape(sym));
        }
    }
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:#0d1014}}\
         #t{{position:relative;width:{w}px;height:{h}px;font:15px/20px Menlo,monospace}}\
         i{{position:absolute;width:{cw}px;height:{ch}px}}\
         b{{position:absolute;height:{ch}px;font-weight:400;white-space:pre}}\
         b.b{{transform:scaleY(1.18);transform-origin:center}}\
         img{{position:absolute;object-fit:contain}}\
         </style></head><body><div id=t>{bg}{fg}{pictures}</div></body></html>",
        w = W as i32 * cw,
        h = H as i32 * ch,
    );
    std::fs::write(format!("{out}/{name}.html"), html).unwrap();
}

fn scanned() -> App {
    let mut app = App::new();
    let config = app.config.clone();
    let report = crate::sync::build_scan_report(
        &config,
        crate::sync::ScanOpts::BEFORE_SYNC,
        &mut |_, _, _| {},
    );
    let notes = super::PlayerNotes::read(&config, &report);
    app.apply_scan(super::Scanned::new(config, report), notes);
    app.plan_shown = true;
    app.rebuild_preview();
    app
}

/// Put the "before" albums on the demo player the way a real sync would, so
/// the screens show them as already synced (not on disk: the selection
/// change is never saved).
fn seed_player() {
    use crate::selection::{Mode, Rule, Selection};
    let mut config = App::new().config;
    let albums = [
        "Aurora Vale/Glass Harbour",
        "The Copper Quartet/Blue Hours",
        "Neon Orchard/Fruit Machine",
    ];
    config.settings.active_profile_mut().selection = Selection {
        mode: Mode::Chosen,
        include: albums
            .iter()
            .map(|a| Rule::Album { album: (*a).into() })
            .collect(),
        exclude: vec![],
        likes: false,
    };
    let scan = |config: &crate::sync::AppConfig| {
        crate::sync::build_scan_report(
            config,
            crate::sync::ScanOpts::BEFORE_SYNC,
            &mut |_, _, _| {},
        )
    };
    let report = scan(&config);
    crate::sync::sync_library(&config, &report, false, &mut |_, _, _| {});
}

#[test]
#[ignore = "writes README screenshots; run by scripts/readme-shots.sh"]
fn readme_shots() {
    seed_player();
    // Home: the active player, its space, and what a sync would change.
    let mut app = scanned();
    shot(&mut app, "home");

    // Preview: the changes, grouped by why.
    app.do_plan();
    shot(&mut app, "preview");

    // Choose music.
    let (held, budget) = crate::picker::Picker::inputs(&app.config, app.report.as_ref());
    app.picker = Some(crate::picker::Picker::load(&app.config, &held, budget));
    app.screen = Screen::Picker;
    shot(&mut app, "choose-music");

    // Settings.
    app.page.go_to(SettingId::Job(Job::ChooseMusic));
    app.open_settings();
    app.load_settings();
    shot(&mut app, "settings");

    // A sync under way.
    let mut app = scanned();
    app.begin(TaskKind::Sync);
    // Overgrown is mid-copy: two tracks landed, the third half there.
    let album = "Static Gardens/Overgrown";
    let tracks = [
        "01 Weeds",
        "02 Bloom",
        "03 Feedback Flowers",
        "04 Root System",
        "05 Compost",
    ];
    let files: Vec<(String, u64)> = tracks
        .iter()
        .map(|t| (format!("{album}/{t}.mp3"), 10 << 20))
        .collect();
    app.progress.lock().unwrap().copy_plan =
        std::sync::Arc::new(crate::rain::CopyPlan::from_files(files));
    let file = format!("+ {album}/03 Feedback Flowers.mp3");
    super::task::note(
        &app.progress,
        &format!("+ {album}/01 Weeds.mp3"),
        67 << 20,
        150 << 20,
    );
    super::task::note(
        &app.progress,
        &format!("+ {album}/02 Bloom.mp3"),
        77 << 20,
        150 << 20,
    );
    super::task::note(&app.progress, &file, 87 << 20, 150 << 20);
    {
        let mut p = app.progress.lock().unwrap();
        p.message = file.clone();
        p.lines = vec![
            "Plan: 16 to copy, 4 to remove".into(),
            "Removed Neon Orchard/Fruit Machine (4 files)".into(),
            "Copied Aurora Vale/Night Ferry (4 files)".into(),
            "Copied Mira Okonkwo/Field Notes (4 files)".into(),
            file,
        ];
        p.unit = ProgressUnit::Bytes;
        p.total = 150 << 20;
        p.done = 92 << 20;
        p.ticks = 12;
        p.started = Some(Instant::now() - Duration::from_secs(38));
        p.bps = Some(6.6 * 1024.0 * 1024.0);
        p.eta_secs = Some(9.0);
        p.eta_at = Some(Instant::now());
    }
    app.busy = true;
    app.screen = Screen::Loading;
    shot(&mut app, "syncing");

    // Devices, with the player pictures a terminal like iTerm2 shows.
    super::pictures::IMAGE_PROTOCOL.set(Some(crate::termimg::Protocol::Iterm));
    super::pictures::CELL_ASPECT.set(9.0 / 20.0);

    // Devices: two plugged in, one saved.
    let mut app = scanned();
    let internal = app.config.internal_drive();
    app.config.detected = vec![
        DetectedDevice {
            internal: internal.clone(),
            kind: PlayerKind::Stock,
            model: "NW-WM1A".into(),
            label: "WALKMAN".into(),
            internal_serial: "demo0001".into(),
            total: 64 << 30,
            free: 23 << 30,
            ..DetectedDevice::default()
        },
        DetectedDevice {
            internal: "/Volumes/IPOD/Music".into(),
            kind: PlayerKind::Ipod,
            label: "IPOD".into(),
            internal_serial: "demo0003".into(),
            total: 160 << 30,
            free: 90 << 30,
            ..DetectedDevice::default()
        },
    ];
    app.screen = Screen::Devices;
    shot(&mut app, "devices");
    super::pictures::IMAGE_PROTOCOL.set(None);

    gifs(&app);
}

/// A widget's square pixels (two to a cell, `▀`/`▄`), `scale` times over.
fn pixels(buf: &ratatui::buffer::Buffer, scale: u32) -> image::RgbaImage {
    let ink = image::Rgba([13, 16, 20, 255]);
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => image::Rgba([r, g, b, 255]),
        _ => ink,
    };
    let (w, h) = (buf.area.width as u32, buf.area.height as u32 * 2);
    let mut img = image::RgbaImage::from_pixel(w * scale, h * scale, ink);
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            let (top, bottom) = match cell.symbol() {
                "▀" => (rgb(cell.fg), rgb(cell.bg)),
                "▄" => (rgb(cell.bg), rgb(cell.fg)),
                _ => (rgb(cell.bg), rgb(cell.bg)),
            };
            for (half, col) in [(0, top), (1, bottom)] {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let py = (y as u32 * 2 + half) * scale + dy;
                        img.put_pixel(x as u32 * scale + dx, py, col);
                    }
                }
            }
        }
    }
    img
}

/// Draw `frames` frames, `ms` apart, of a `cols`×`rows` widget into `name.gif`.
fn gif(
    name: &str,
    cols: u16,
    rows: u16,
    scale: u32,
    frames: u64,
    ms: u64,
    mut draw: impl FnMut(u64, &mut ratatui::buffer::Buffer),
) {
    use image::codecs::gif::{GifEncoder, Repeat};
    let out = std::env::var("README_SHOTS_OUT").expect("README_SHOTS_OUT");
    let file = std::fs::File::create(format!("{out}/{name}.gif")).unwrap();
    let mut enc = GifEncoder::new_with_speed(file, 10);
    enc.set_repeat(Repeat::Infinite).unwrap();
    let delay = image::Delay::from_numer_denom_ms(ms as u32, 1);
    for i in 0..frames {
        let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, cols, rows));
        draw(i * ms, &mut buf);
        enc.encode_frame(image::Frame::from_parts(pixels(&buf, scale), 0, 0, delay))
            .unwrap();
    }
}

/// The animations, as GIFs.
fn gifs(app: &App) {
    use ratatui::widgets::Widget;
    let source = app.config.source_dir();
    let cover = |album: &str| {
        let path = crate::storage::join(&source, &[&format!("{album}/cover.jpg")]);
        crate::art::load_album_art(std::path::Path::new(&path)).expect("demo cover")
    };

    // Track rain: one album of five tracks landing band by band, then the
    // next album's cover takes over as the old one falls away.
    let (cols, rows) = (40u16, 20u16);
    let first = crate::art::rasterize(&cover("Static Gardens/Overgrown"), cols, rows);
    let second = crate::art::rasterize(&cover("Mira Okonkwo/Field Notes"), cols, rows);
    let (per_album, rest) = (90u64, 14u64);
    gif(
        "track-rain",
        cols,
        rows,
        8,
        per_album + rest + 30,
        70,
        |ms, buf| {
            let i = ms / 70;
            let shown = if i < per_album + rest {
                let done = (i.min(per_album) as f32 / per_album as f32) * 5.0;
                let landing = crate::rain::Landing {
                    tracks: 5,
                    done: done.min(4.999),
                };
                crate::rain::frame(&first, None, Some(landing), u64::MAX, 11)
            } else {
                let j = i - per_album - rest;
                let landing = crate::rain::Landing {
                    tracks: 4,
                    done: j as f32 / 60.0,
                };
                crate::rain::frame(&second, Some(&first), Some(landing), j * 70, 12)
            };
            super::progress::ArtView {
                raster: Some(&shown),
            }
            .render(buf.area, buf);
        },
    );

    // Night music: a task with a total, from an empty sky to done.
    gif("night-music", 40, 20, 8, 160, 80, |ms, buf| {
        let run = 11_000u64;
        let done = (ms.min(run) * 40 / run).min(40);
        let scene = crate::night::Scene {
            ms: ms + 1200,
            done,
            total: 40,
            steps: done,
            step_age: (ms % 275) * 2,
            seed: 7,
        };
        crate::night::NightMusic { scene }.render(buf.area, buf);
    });

    // The likes ferry, carrying the covers of the albums being liked.
    let covers: Vec<crate::ferry::Cover> = [
        "Aurora Vale/Glass Harbour",
        "Aurora Vale/Night Ferry",
        "The Copper Quartet/Blue Hours",
        "Static Gardens/Overgrown",
        "Juniper Lane/Small Hours",
        "Mira Okonkwo/Field Notes",
        "Neon Orchard/Fruit Machine",
        "The Copper Quartet/Live at the Lantern",
    ]
    .iter()
    .map(|a| crate::ferry::cover_from(&cover(a)))
    .collect();
    gif(
        "likes-ferry",
        64,
        crate::ferry::ROWS,
        5,
        crate::ferry::LOOP_MS / 100,
        100,
        |ms, buf| {
            crate::ferry::Ferry {
                ms,
                cargo: crate::ferry::Cargo::Covers(&covers),
            }
            .render(buf.area, buf);
        },
    );

    // The header ferry: one loop of its smoke.
    gif(
        "header-ferry",
        crate::badge::WIDTH,
        crate::badge::ROWS,
        12,
        30,
        68,
        |ms, buf| {
            crate::badge::Badge { ms }.render(buf.area, buf);
        },
    );
}
