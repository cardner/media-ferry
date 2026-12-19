//! README screenshots: draws the real screens from a demo library and writes
//! each frame as an HTML page (one positioned cell per character), which
//! `scripts/readme-shots.sh` turns into the PNGs under `assets/screens/`.
//!
//! Ignored by `cargo test`; the script runs it with `SONY_SYNC_ROOT`,
//! `SONY_SYNC_CATALOG`, `SONY_SYNC_CREDENTIALS` and `README_SHOTS_OUT` set.

use super::{App, ProgressUnit, Screen};
use crate::walkman::{DetectedDevice, KIND_IPOD, KIND_STOCK};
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

fn shot(app: &App, name: &str) {
    let out = std::env::var("README_SHOTS_OUT").expect("README_SHOTS_OUT");
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    terminal.draw(|f| super::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer();
    let (cw, ch) = (9, 20);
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
         </style></head><body><div id=t>{bg}{fg}</div></body></html>",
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
    app.apply_scan(config, report);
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
    shot(&app, "home");

    // Preview: the changes, grouped by why.
    app.do_plan();
    shot(&app, "preview");

    // Choose music.
    let (held, budget) = crate::picker::Picker::inputs(&app.config, app.report.as_ref());
    app.picker = Some(crate::picker::Picker::load(&app.config, &held, budget));
    app.screen = Screen::Picker;
    shot(&app, "choose-music");

    // Settings.
    app.screen = Screen::Settings;
    app.settings_idx = 3;
    shot(&app, "settings");

    // A sync under way.
    let mut app = scanned();
    app.begin("Syncing");
    {
        let mut p = app.progress.lock().unwrap();
        p.message = "Copying Static Gardens/Overgrown/03 Feedback Flowers.mp3".into();
        p.lines = vec![
            "Plan: 16 to copy, 4 to remove".into(),
            "Removed Neon Orchard/Fruit Machine (4 files)".into(),
            "Copied Aurora Vale/Night Ferry (4 files)".into(),
            "Copied Mira Okonkwo/Field Notes (4 files)".into(),
            "Copying Static Gardens/Overgrown/03 Feedback Flowers.mp3".into(),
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
    shot(&app, "syncing");

    // Devices: two plugged in, one saved.
    let mut app = scanned();
    let internal = app.config.internal_drive();
    app.config.detected = vec![
        DetectedDevice {
            internal: internal.clone(),
            kind: KIND_STOCK.into(),
            model: "NW-WM1A".into(),
            label: "WALKMAN".into(),
            internal_serial: "demo0001".into(),
            total: 64 << 30,
            free: 23 << 30,
            ..DetectedDevice::default()
        },
        DetectedDevice {
            internal: "/Volumes/IPOD/Music".into(),
            kind: KIND_IPOD.into(),
            label: "IPOD".into(),
            internal_serial: "demo0003".into(),
            total: 160 << 30,
            free: 90 << 30,
            ..DetectedDevice::default()
        },
    ];
    app.screen = Screen::Devices;
    shot(&app, "devices");
}
