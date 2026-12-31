//! The screen shown while a task runs: its log, its bars, and the picture
//! beside them (cover art, the ferry or night music).

use std::path::{Path, PathBuf};
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Gauge, Paragraph, Widget};
use ratatui::Frame;

use super::drives::DriveView;
use super::task::{
    elapsed_ms, elapsed_secs, eta_label, meter_label, spinner_frame, Progress, ProgressUnit,
    TaskKind,
};
use super::App;
use crate::art::{self, ArtRaster};
use crate::ferry;
use crate::library::Library;
use crate::likes;
use crate::musicos::player;
use crate::night;
use crate::rain;
use crate::secrets;
use crate::storage;
use crate::ui::theme::{self, bold, fg, AMBER, FAINT, GREEN, LINE, MUTED, RED, TEXT, YELLOW};
use crate::ui::widgets::{self, share};
use crate::util::{clock, format};

#[derive(Default)]
pub(super) struct ArtCache {
    /// The last message, and the song it names.
    song: (String, Option<PathBuf>),
    pub(super) key: Option<(String, u16, u16)>,
    pub(super) raster: Option<ArtRaster>,
    /// The last album's cover, falling away just after the album changed.
    pub(super) prev: Option<ArtRaster>,
    changed_at: Option<Instant>,
    pub(super) seed: u64,
}

pub(super) fn tagged_line(raw: &str) -> Line<'static> {
    let (mark, rest, color) = if let Some(rest) = raw.strip_prefix("+ ") {
        ("+", rest, GREEN)
    } else if let Some(rest) = raw.strip_prefix("- ") {
        ("-", rest, RED)
    } else if let Some(rest) = raw.strip_prefix("~ ") {
        ("~", rest, YELLOW)
    } else {
        return Line::from(raw.to_string());
    };
    Line::from(vec![
        Span::styled(format!("{mark} "), bold(color)),
        Span::raw(rest.to_string()),
    ])
}

fn live_dest_used(p: &Progress) -> u64 {
    let cap = if p.dest_total > 0 {
        p.dest_total
    } else {
        u64::MAX
    };
    let base = p.probe_used.saturating_sub(p.dest_freed);
    if p.unit != ProgressUnit::Bytes {
        return base.min(cap);
    }
    let extra = p.done.saturating_sub(p.probe_done);
    base.saturating_add(extra).min(cap)
}

/// What a task is doing. A store that is being opened may be asking the user
/// something, perhaps in a window behind this one.
fn doing(p: &Progress) -> String {
    match secrets::asking() {
        Some(store) => format!("Waiting for {}: approve it there if it asks", store.name()),
        None => p.message.clone(),
    }
}

const ART_MIN_LOGS: u16 = 42;

const ART_MIN_SIDE: u16 = 16;

/// Square art panel on the right of `body`. Terminal cells are ~1:2 and each
/// cell is two stacked pixels, so a square cover is `width ≈ 2 * height`.
fn art_panel_rect(body: Rect) -> Option<Rect> {
    if body.height < 8 {
        return None;
    }
    let max_w = body.width.saturating_sub(ART_MIN_LOGS);
    if max_w < ART_MIN_SIDE {
        return None;
    }
    let mut height = body.height;
    let mut width = height.saturating_mul(2).saturating_sub(2);
    if width > max_w {
        width = max_w;
        height = (width + 2) / 2;
    }
    if height < 8 || width < ART_MIN_SIDE || height > body.height {
        return None;
    }
    Some(Rect {
        x: body.x + body.width.saturating_sub(width),
        y: body.y,
        width,
        height,
    })
}

/// Albums the likes ferry carries, at most.
const FERRY_ALBUMS: usize = 24;

/// The covers of the albums with likes to write in `plan`, shrunk for the
/// ferry's barge. Albums without art are left out.
pub(super) fn liked_covers(library: &Library, plan: &likes::Plan) -> Vec<ferry::Cover> {
    plan.liked_albums(FERRY_ALBUMS)
        .iter()
        .filter_map(|rel| art::load_album_art(&library.locate(rel)))
        .map(|img| ferry::cover_from(&img))
        .collect()
}

/// The ferry's panel, right of `body` and as tall: as wide as the logs leave
/// room for, up to `ferry::MAX_WIDTH`, and tall enough for its rows.
fn ferry_panel_rect(body: Rect) -> Option<Rect> {
    let height = body.height;
    let width = body
        .width
        .saturating_sub(ART_MIN_LOGS)
        .min(ferry::MAX_WIDTH + 2);
    if height < ferry::ROWS + 2 || width < ferry::MIN_WIDTH + 2 {
        return None;
    }
    Some(Rect {
        x: body.x + body.width - width,
        y: body.y,
        width,
        height,
    })
}

fn meter_stack_height(show_dest: bool) -> u16 {
    3 + 3 + if show_dest { 3 } else { 0 }
}

fn current_audio_path(drives: &DriveView, message: &str) -> Option<PathBuf> {
    let sent = message
        .strip_prefix("+ ")
        .or_else(|| message.strip_prefix("~ "));
    let rel = sent.or_else(|| message.strip_prefix("- "))?;
    let name = Path::new(rel).file_name().and_then(|s| s.to_str())?;
    if !storage::is_audio(name) {
        return None;
    }
    Some(match sent {
        Some(rel) => drives.source.locate(rel),
        None => PathBuf::from(storage::join(&drives.dest, &[rel])),
    })
}

fn prepare_art(app: &App, path: &Path, width: u16, height: u16) {
    if width == 0 || height == 0 {
        return;
    }
    let album = path.parent().unwrap_or(path).to_string_lossy().into_owned();
    let key = (album, width, height);
    {
        let cache = app.caches.art.lock().unwrap();
        if cache.key.as_ref() == Some(&key) {
            return;
        }
    }
    let raster = art::load_album_art(path).map(|img| art::rasterize(&img, width, height));
    let mut cache = app.caches.art.lock().unwrap();
    let new_album = cache.key.as_ref().map(|k| &k.0) != Some(&key.0);
    let old = cache.raster.take();
    cache.prev = if new_album { old } else { None };
    cache.changed_at = new_album.then(Instant::now);
    cache.seed = rain::seed(&key.0);
    cache.key = Some(key);
    cache.raster = raster;
}

pub(super) struct ArtView<'a> {
    pub(super) raster: Option<&'a ArtRaster>,
}

impl Widget for ArtView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let Some(raster) = self.raster else {
            let msg = "no artwork";
            if area.width >= msg.len() as u16 && area.height > 0 {
                let x = area.x + (area.width.saturating_sub(msg.len() as u16)) / 2;
                let y = area.y + area.height / 2;
                buf.set_string(x, y, msg, fg(FAINT));
            }
            return;
        };
        let max_x = area.width.min(raster.width);
        let max_y = area.height.min(raster.height);
        let ox = area.x + (area.width.saturating_sub(max_x)) / 2;
        let oy = area.y + (area.height.saturating_sub(max_y)) / 2;
        for y in 0..max_y {
            for x in 0..max_x {
                let Some(cell) = raster.cell(x, y) else {
                    continue;
                };
                let dest = &mut buf[(ox + x, oy + y)];
                dest.set_char(cell.ch);
                dest.set_style(fg(theme::rgb(cell.fg)).bg(theme::rgb(cell.bg)));
            }
        }
    }
}

pub(super) fn draw_progress(frame: &mut Frame, area: Rect, app: &App) {
    let mut p = app.progress.lock().unwrap().clone();
    let route = app.config.settings.wifi_route();
    if route.is_some_and(|r| player::is_waited_for(&r.serial)) {
        p.message = "The Walkman went away; waiting for it to come back".into();
    }
    if app.stopping {
        p.message = "Stopping: telling the Walkman that the sync is over".into();
    }
    let show_dest = p.dest_total > 0;
    let top_h = meter_stack_height(show_dest).min(area.height.saturating_sub(8));
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(4)])
        .split(area);
    let meters = split[0];
    let body = split[1];
    let indexing = p.kind.is_indexing() || p.kind.is_likes();
    let art_area = if indexing {
        ferry_panel_rect(body)
    } else {
        art_panel_rect(body)
    };
    let logs_area = match art_area {
        Some(art) => Rect {
            x: body.x,
            y: body.y,
            width: body.width.saturating_sub(art.width),
            height: body.height,
        },
        None => body,
    };

    let meter_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if show_dest {
            vec![
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(3),
            ]
        } else {
            vec![Constraint::Length(3), Constraint::Min(3)]
        })
        .split(meters);
    draw_task_title(frame, meter_chunks[0], app, &p);
    let mut gauge_idx = 1;
    if show_dest {
        draw_dest_meter(frame, meter_chunks[1], &p);
        gauge_idx = 2;
    }
    draw_task_meter(frame, meter_chunks[gauge_idx], &p);
    // Newest first, so the current file stays under the bar that names it and
    // a short box cuts off the oldest.
    let block = widgets::feed(
        match (p.kind, app.stopping) {
            (TaskKind::Update, _) => "recent — esc cancel",
            (_, true) => "recent — q quit at once",
            (_, false) => "recent — q quit",
        },
        LINE,
    );
    let rows = block.inner(logs_area).height as usize;
    let recent: Vec<Line> = p
        .lines
        .iter()
        .rev()
        .take(rows)
        .map(|s| tagged_line(s))
        .collect();
    frame.render_widget(Paragraph::new(recent).block(block), logs_area);
    match art_area {
        Some(area) if indexing => draw_ferry(frame, area, &p),
        Some(area) => draw_art(frame, area, app, &p),
        None => {}
    }
}

/// What runs, for which player, for how long now and how much longer.
fn draw_task_title(frame: &mut Frame, area: Rect, app: &App, p: &Progress) {
    let eta = eta_label(p);
    let spin = spinner_frame(elapsed_ms(p));
    let mut title_spans = vec![
        Span::styled(format!(" {spin} "), bold(AMBER)),
        Span::raw(match p.kind == TaskKind::Update {
            true => format!("{}  ", p.kind.title()),
            false => format!("{}  →  {}  ", p.kind.title(), app.config.device_name()),
        }),
    ];
    title_spans.push(Span::styled(
        format!("{} elapsed", format::human_elapsed(elapsed_secs(p))),
        fg(MUTED),
    ));
    if let Some((text, color)) = &eta {
        title_spans.push(Span::raw("  "));
        title_spans.push(Span::styled(text.clone(), bold(*color)));
    }
    frame.render_widget(
        Paragraph::new(Line::from(title_spans)).block(widgets::border(AMBER)),
        area,
    );
}

/// How full the player is, and will be.
fn draw_dest_meter(frame: &mut Frame, area: Rect, p: &Progress) {
    let current = live_dest_used(p);
    let projected = p.dest_projected.min(p.dest_total);
    let inner_width = area.width.saturating_sub(2).max(8) as usize;
    let overflow = p.dest_projected > p.dest_total;
    let mut title = vec![
        Span::raw(" dest  "),
        Span::styled(format::human_size(current), bold(GREEN)),
    ];
    if p.dest_projected != current {
        title.push(Span::raw("  →  "));
        title.push(Span::styled(
            format::human_size(p.dest_projected.min(p.dest_total)),
            fg(if overflow { RED } else { theme::COMING }),
        ));
        title.push(Span::raw(" after"));
    }
    title.push(Span::raw("  /  "));
    title.push(Span::styled(format::human_size(p.dest_total), fg(FAINT)));
    if overflow {
        title.push(Span::styled("  OVERFLOW", bold(RED)));
    }
    frame.render_widget(
        Paragraph::new(Line::from(widgets::bar(
            &[
                (share(current, p.dest_total), GREEN),
                (
                    share(projected.saturating_sub(current), p.dest_total),
                    theme::COMING,
                ),
            ],
            inner_width,
            theme::TRACK_BG,
        )))
        .block(widgets::border(LINE).title(Line::from(title))),
        area,
    );
}

/// How far the task is, once it knows how much there is.
fn draw_task_meter(frame: &mut Frame, area: Rect, p: &Progress) {
    if p.total == 0 {
        let msg = match doing(p) {
            none if none.is_empty() => "please wait".to_string(),
            message => message,
        };
        let spin = spinner_frame(elapsed_ms(p));
        let loader = Line::from(vec![
            Span::styled(format!(" {spin}  {msg}  "), bold(AMBER)),
            Span::styled(
                format!("{} elapsed", format::human_elapsed(elapsed_secs(p))),
                fg(FAINT),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(loader).block(widgets::border(AMBER).title(" Loading ")),
            area,
        );
    } else {
        let ratio = (p.done as f64 / p.total as f64).clamp(0.0, 1.0);
        let label = meter_label(p);
        let gauge_title = if p.message.is_empty() {
            Line::from("")
        } else {
            tagged_line(&doing(p)).style(fg(TEXT))
        };
        frame.render_widget(
            Gauge::default()
                .block(widgets::border(LINE).title(gauge_title))
                .gauge_style(fg(AMBER).bg(theme::TRACK_BG))
                .ratio(ratio)
                .label(label),
            area,
        );
    }
}

fn draw_ferry(frame: &mut Frame, area: Rect, p: &Progress) {
    let block = widgets::border(LINE);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        ferry::Ferry {
            ms: elapsed_ms(p) as u64,
            cargo: if p.kind.is_likes() {
                ferry::Cargo::Covers(&p.covers)
            } else {
                ferry::Cargo::Crates
            },
        },
        inner,
    );
}

/// Album art while files go by; night music for anything else.
fn draw_art(frame: &mut Frame, area: Rect, app: &App, p: &Progress) {
    let path = {
        // a library of two folders is asked which has it: once for each song
        let mut cache = app.caches.art.lock().unwrap();
        if cache.song.0 != p.message {
            let path = current_audio_path(app.drives.view(), &p.message);
            cache.song = (p.message.clone(), path);
        }
        cache.song.1.clone()
    };
    let block = widgets::border(LINE);
    let block = if path.is_some() {
        block.title(" art ")
    } else {
        block
    };
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some(path) = path {
        prepare_art(app, &path, inner.width, inner.height);
        let cache = app.caches.art.lock().unwrap();
        let landing = p.album_run.landing(&p.copy_plan, p.done);
        let since = cache
            .changed_at
            .map(|t| clock::since(t).as_millis() as u64)
            .unwrap_or(u64::MAX);
        let shown = cache
            .raster
            .as_ref()
            .map(|art| rain::frame(art, cache.prev.as_ref(), landing, since, cache.seed));
        frame.render_widget(
            ArtView {
                raster: shown.as_ref(),
            },
            inner,
        );
    } else {
        frame.render_widget(
            night::NightMusic {
                scene: night_scene(p),
            },
            inner,
        );
    }
}

/// What the night music shows for the task in `p`.
fn night_scene(p: &Progress) -> night::Scene {
    night::Scene {
        ms: elapsed_ms(p) as u64,
        done: p.done,
        total: p.total,
        steps: p.steps,
        step_age: p
            .step_at
            .map(|t| clock::since(t).as_millis() as u64)
            .unwrap_or(u64::MAX),
        seed: rain::seed(p.kind.title()) ^ p.run_seed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::task::note;
    use crate::tui::{draw, Screen};

    #[test]
    fn dest_used_drops_after_planned_removals() {
        let p = Progress {
            dest_total: 100,
            dest_projected: 60,
            dest_freed: 20,
            probe_used: 80,
            probe_done: 0,
            done: 0,
            unit: ProgressUnit::Count,
            ..Progress::default()
        };
        assert_eq!(live_dest_used(&p), 60);
        let copying = Progress {
            dest_total: 100,
            dest_projected: 70,
            dest_freed: 20,
            probe_used: 80,
            probe_done: 0,
            done: 10,
            unit: ProgressUnit::Bytes,
            ..Progress::default()
        };
        assert_eq!(live_dest_used(&copying), 70);
    }

    #[test]
    fn art_panel_hidden_on_narrow_frame() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 50,
            height: 24,
        };
        assert!(art_panel_rect(area).is_none());
    }

    #[test]
    fn art_panel_uses_remaining_height_to_stay_square() {
        let body = Rect {
            x: 0,
            y: 9,
            width: 120,
            height: 21,
        };
        let art = art_panel_rect(body).expect("wide remaining area shows art");
        assert_eq!(art.height, 21);
        assert_eq!(art.width, 40, "outer square is 2*height - 2");
        assert_eq!(art.x + art.width, 120);
        assert_eq!(art.y, body.y);
        let inner_w = art.width.saturating_sub(2);
        let inner_h = art.height.saturating_sub(2);
        assert_eq!(inner_w, inner_h * 2);
    }

    #[test]
    fn art_panel_shrinks_height_when_width_is_tight() {
        let body = Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 30,
        };
        let art = art_panel_rect(body).expect("still room for a square");
        assert!(art.width + ART_MIN_LOGS <= body.width);
        assert_eq!(art.height, (art.width + 2) / 2);
        assert!(art.height < body.height);
    }

    #[test]
    fn loading_screen_shows_spinner_and_title() {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        {
            let mut p = app.progress.lock().unwrap();
            p.kind = TaskKind::Other("Scanning");
            p.message = "Detecting Walkman...".into();
            p.started = Some(Instant::now());
        }
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut body = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                body.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(body.contains("Loading"), "{body}");
        assert!(body.contains("Scanning"), "{body}");
        assert!(body.contains("Detecting Walkman"), "{body}");
    }

    /// The numbers of the files in the recent list, from the top, on a screen
    /// `height` rows tall after 60 files were removed.
    fn recent_files(height: u16) -> Vec<usize> {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        for i in 1..=60 {
            note(&app.progress, &format!("- file {i:02}"), i, 60);
        }
        let backend = ratatui::backend::TestBackend::new(60, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| -> String { (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect() })
            .skip_while(|row| !row.contains("recent"))
            .filter_map(|row| row.split_once("- file ")?.1.get(..2)?.parse().ok())
            .collect()
    }

    #[test]
    fn recent_files_are_newest_first_and_fill_the_box() {
        for height in [16, 24, 50] {
            let files = recent_files(height);
            let newest_first: Vec<usize> = (1..=60).rev().take(files.len()).collect();
            assert_eq!(files, newest_first, "{height} rows");
        }
        let (short, tall) = (recent_files(24).len(), recent_files(50).len());
        assert_eq!(tall - short, 50 - 24, "every added row shows a file");
        assert!(tall > 16);
    }

    #[test]
    fn a_blank_row_is_above_the_newest_file() {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        for i in 1..=60 {
            note(&app.progress, &format!("- file {i:02}"), i, 60);
        }
        for height in [16, 24, 50] {
            // too narrow for a picture beside the list
            let screen = crate::tui::testing::render(&app, 50, height);
            let rows: Vec<&str> = screen
                .lines()
                .skip_while(|row| !row.contains("recent"))
                .collect();
            assert_eq!(rows[1].trim_matches(['│', ' ']), "", "{screen}");
            assert!(rows[2].contains("- file 60"), "{screen}");
        }
    }

    fn indexing_screen(width: u16) -> String {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        {
            let mut p = app.progress.lock().unwrap();
            p.kind = TaskKind::IndexLibrary;
            p.message = "library: Talk Talk/Spirit of Eden".into();
            p.done = 12;
            p.total = 400;
            p.started = Some(Instant::now());
        }
        let backend = ratatui::backend::TestBackend::new(width, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut body = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                body.push_str(buf[(x, y)].symbol());
            }
        }
        body
    }

    #[test]
    fn indexing_shows_the_ferry_not_album_art() {
        let wide = indexing_screen(120);
        assert!(wide.matches('▀').count() > 48 * 10, "{wide}");
        assert!(!wide.contains("no artwork"), "{wide}");
        assert!(wide.contains("Talk Talk"), "{wide}");
        // Too narrow for the logs and the ferry: logs only.
        let narrow = indexing_screen(60);
        assert_eq!(narrow.matches('▀').count(), 0, "{narrow}");
    }

    #[test]
    fn copy_progress_moves_the_track_rain() {
        use std::sync::{Arc, Mutex};
        let progress = Arc::new(Mutex::new(Progress::default()));
        progress.lock().unwrap().copy_plan = Arc::new(rain::CopyPlan::from_files([
            ("Talk Talk/Spirit of Eden/01.flac".to_string(), 100),
            ("Talk Talk/Spirit of Eden/02.flac".to_string(), 100),
        ]));
        note(&progress, "+ Talk Talk/Spirit of Eden/01.flac", 0, 200);
        note(&progress, "+ Talk Talk/Spirit of Eden/01.flac", 100, 200);
        note(&progress, "+ Talk Talk/Spirit of Eden/02.flac", 100, 200);
        note(&progress, "+ Talk Talk/Spirit of Eden/02.flac", 150, 200);
        let p = progress.lock().unwrap();
        let landing = p.album_run.landing(&p.copy_plan, p.done).unwrap();
        assert_eq!((landing.tracks, landing.done), (2, 1.5));
    }

    #[test]
    fn applying_likes_shows_the_ferry_with_covers() {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        let cover = [(250, 1, 2); crate::ferry::COVER * crate::ferry::COVER];
        {
            let mut p = app.progress.lock().unwrap();
            p.kind = TaskKind::LikesApply;
            p.message = "Reading likes from device, ListenBrainz and MusicBee".into();
            p.started = Some(Instant::now());
            p.covers = std::sync::Arc::new(vec![cover]);
        }
        assert!(app.progress.lock().unwrap().kind.is_likes());
        let backend = ratatui::backend::TestBackend::new(120, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let blocks = buf.content().iter().filter(|c| c.symbol() == "▀").count();
        assert!(blocks > 48 * 10, "{blocks}");
        let mut text = String::new();
        for c in buf.content() {
            text.push_str(c.symbol());
        }
        assert!(!text.contains("no artwork"));
    }

    #[test]
    fn other_tasks_show_night_music_not_no_artwork() {
        let mut app = App::new();
        app.screen = Screen::Loading;
        app.busy = true;
        note(&app.progress, "Removing stale files", 3, 10);
        app.progress.lock().unwrap().kind = TaskKind::Cleanup;
        let backend = ratatui::backend::TestBackend::new(120, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let blocks = buf.content().iter().filter(|c| c.symbol() == "▀").count();
        assert!(blocks > 20 * 10, "{blocks}");
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(!text.contains("no artwork"));
        let p = app.progress.lock().unwrap();
        assert_eq!(p.steps, 1);
        assert!(p.step_at.is_some());
    }

    #[test]
    fn ferry_panel_fits_beside_the_logs() {
        let body = ratatui::layout::Rect::new(0, 0, 120, 20);
        let r = ferry_panel_rect(body).unwrap();
        assert_eq!(r.height, body.height);
        assert_eq!(r.right(), body.right());
        assert!(body.width - r.width >= ART_MIN_LOGS);
        assert_eq!(r.width, crate::ferry::MAX_WIDTH + 2);
        assert!(ferry_panel_rect(ratatui::layout::Rect::new(0, 0, 70, 20)).is_none());
        assert!(ferry_panel_rect(ratatui::layout::Rect::new(0, 0, 120, 13)).is_none());
    }
}
