//! Ratatui dashboard — port of the Python front-end.

use std::io::stdout;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetSize,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};

use crate::musicos::player;
use crate::settings;
use crate::sync::{self, AppConfig, ScanReport};
use crate::ui::{theme, widgets};
use crate::update;
use crate::util::format::plural;

mod accounts;
mod actions;
mod choose;
mod confirm;
mod dashboard;
mod devices;
mod drives;
mod forget;
mod likes_screen;
mod pictures;
mod podcasts;
mod preview;
mod progress;
mod prompt;
#[cfg(test)]
mod readme_shots;
mod scanned;
#[cfg(all(test, target_os = "macos"))]
mod screen_tests;
mod settings_screen;
mod space;
mod task;
#[cfg(test)]
mod testing;
mod text;
mod tiles;
mod updates;
mod welcome;
mod wifi;

use choose::draw_picker;
use confirm::{draw_confirm, ConfirmState};
use dashboard::{draw_dashboard, header};
use devices::draw_devices;
use drives::Drives;
use likes_screen::{draw_likes, LikesView};
use pictures::{measure_cells, show_pictures, COVERS, IMAGE_PROTOCOL, PLACEMENTS};
use podcasts::{draw_podcasts, PodcastNote};
use preview::{draw_preview, ChangesKey, PreviewPage};
use progress::{draw_progress, ArtCache};
use prompt::{draw_prompt, PromptState};
use scanned::{PlayerNotes, Scanned};
use settings_screen::draw_settings;
use task::{Progress, TaskKind, TaskResult};
use text::{draw_text, TextView};
use welcome::draw_welcome;
use wifi::draw_wifi;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    /// No library folder yet: asks for one (`crate::welcome`).
    Welcome,
    Dashboard,
    Settings,
    Text,
    Likes,
    Devices,
    /// A Walkman on Wi-Fi, over Devices (`tui/wifi.rs`).
    Wifi,
    /// Choose music for this player (`picker.rs`).
    Picker,
    /// Podcasts for this player (`podcast/screen.rs`).
    Podcasts,
    /// What a sync would change, grouped by why (`PreviewPage`).
    Preview,
    Prompt,
    Confirm,
    Loading,
}

struct App {
    config: AppConfig,
    report: Option<ScanReport>,
    /// This sync shows the plan's changes only once the user asked for them:
    /// a preview (r, 2) or a change to this player's music. Not at launch.
    plan_shown: bool,
    /// The Preview screen, rebuilt whenever the plan is.
    preview: Option<PreviewPage>,
    preview_scroll: usize,
    toast: String,
    screen: Screen,
    menu: usize,
    text: TextView,
    /// The Settings screen: its section, row and search (`settings.rs`).
    page: settings::Page,
    updates: update::Updates,
    /// The first scan is done, so an update may be looked for.
    scanned: bool,
    /// Start again once the terminal is as it was.
    restart: bool,
    /// ListenBrainz refused the saved token when it was last checked.
    token_refused: bool,
    overlay_parent: Screen,
    prompt: PromptState,
    confirm: ConfirmState,
    likes: LikesView,
    /// The Choose music screen, while it is open.
    picker: Option<crate::picker::Picker>,
    /// The Podcasts screen, while it is open.
    podcasts: Option<Box<crate::podcast::screen::PodcastScreen>>,
    /// This player's podcasts for the dashboard and the Preview; None when
    /// none are followed.
    podcast_note: Option<PodcastNote>,
    devices_idx: usize,
    /// Finding or pairing a Walkman on Wi-Fi, while that is open.
    wifi: Option<wifi::Wifi>,
    welcome_idx: usize,
    /// Where music usually is here, for the first-run screen to suggest.
    usual_folder: Option<String>,
    progress: Arc<Mutex<Progress>>,
    busy: bool,
    should_quit: bool,
    /// It quits once the sync with a Walkman on Wi-Fi has ended.
    stopping: bool,
    task: Option<JoinHandle<TaskResult>>,
    scrobble_note: String,
    scrobble_pending: usize,
    /// The player's drives as last read, for every screen to draw.
    drives: Drives,
    caches: Caches,
}

/// What was worked out once and is kept for the next frame or key.
#[derive(Default)]
struct Caches {
    /// Bumped whenever `App::report` is replaced, so views of it go stale.
    report_gen: u64,
    /// What a sync by the report would change. It comes with the report, and
    /// is made anew only when a setting it depends on changed.
    changes: Mutex<Option<(ChangesKey, Arc<sync::Changes>)>>,
    art: Mutex<ArtCache>,
    /// How the Devices screen last stood its tiles, for its keys.
    devices_grid: std::cell::Cell<tiles::Grid>,
}

impl App {
    fn new() -> Self {
        let config = AppConfig::load_without_detect();
        let toast = [&config.settings.problem, &config.credentials.problem]
            .into_iter()
            .find(|p| !p.is_empty())
            .cloned()
            .unwrap_or_default();
        Self {
            config,
            report: None,
            plan_shown: false,
            preview: None,
            preview_scroll: 0,
            toast,
            screen: Screen::Dashboard,
            menu: 0,
            text: TextView::default(),
            page: settings::Page::default(),
            updates: update::Updates::load(),
            scanned: false,
            restart: false,
            token_refused: false,
            overlay_parent: Screen::Dashboard,
            prompt: PromptState::default(),
            confirm: ConfirmState::default(),
            likes: LikesView::default(),
            picker: None,
            podcasts: None,
            podcast_note: None,
            devices_idx: 0,
            wifi: None,
            welcome_idx: 0,
            usual_folder: None,
            progress: Arc::new(Mutex::new(Progress::default())),
            busy: false,
            should_quit: false,
            stopping: false,
            task: None,
            scrobble_note: "open Scrobbles (6) or rescan".into(),
            scrobble_pending: 0,
            drives: Drives::default(),
            caches: Caches::default(),
        }
    }

    fn remember_parent(&mut self) {
        if !matches!(
            self.screen,
            Screen::Loading | Screen::Prompt | Screen::Confirm
        ) {
            self.overlay_parent = self.screen;
        }
    }

    fn overlay_back(&self) -> Screen {
        match self.overlay_parent {
            Screen::Loading | Screen::Prompt | Screen::Confirm => Screen::Dashboard,
            other => other,
        }
    }

    /// Takes in a scan. The task that made it asked the player all there is to
    /// ask: in tests, asking here panics.
    fn apply_scan(&mut self, scanned: Scanned, notes: PlayerNotes) {
        #[cfg(test)]
        let _drawing = crate::storage::Drawing::start();
        self.podcast_note = notes.podcasts;
        self.apply_dest_report(scanned);
        self.show_plays(&notes.plays);
        if !self.config.new_walkman.is_empty() {
            self.toast = format!("new Walkman: {}", self.config.new_walkman);
        }
        self.show_notices();
    }

    /// Says what the last look for players found wrong, once.
    fn show_notices(&mut self) {
        let notices = std::mem::take(&mut self.config.settings.notices);
        if !notices.is_empty() {
            self.toast = notices.join(" · ");
        }
    }

    fn show_plays(&mut self, files: &[crate::likes::ScrobbleFile]) {
        self.scrobble_pending = files.iter().map(|f| f.pending).sum();
        self.scrobble_note = if files.is_empty() {
            crate::likes::missing_scrobble_message(&self.config).into()
        } else {
            format!(
                "{} · {} to upload",
                plural(files.len(), "log"),
                plural(self.scrobble_pending, "play")
            )
        };
    }

    fn rescan(&mut self) {
        let mut config = self.config.clone();
        self.spawn("Scanning", move |p| {
            p("Detecting Walkman...", 0, 0);
            let _ = config.refresh_drives();
            crate::podcast::sync::read_player(&config);
            let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
            TaskResult::scan(config, report)
        });
    }

    fn do_index_library(&mut self, full: bool) {
        let config = self.config.clone();
        self.spawn(TaskKind::IndexLibrary, move |p| {
            let result = sync::index_library(&config, full, p);
            TaskResult::Logs {
                title: "Library index".into(),
                logs: result.logs,
                rescan: true,
            }
        });
    }

    fn do_index_walkman(&mut self) {
        let config = self.config.clone();
        self.spawn(TaskKind::IndexPlayer, move |p| {
            let result = sync::index_walkman(&config, p);
            TaskResult::Logs {
                title: "Walkman index".into(),
                logs: result.logs,
                rescan: true,
            }
        });
    }

    fn apply_dest_report(&mut self, scanned: Scanned) {
        #[cfg(test)]
        let _drawing = crate::storage::Drawing::start();
        self.config = scanned.config;
        self.set_report(Some((scanned.report, scanned.changes)));
        self.rebuild_preview();
    }

    /// Replaces the scan report and the changes made from it.
    fn set_report(&mut self, found: Option<(ScanReport, sync::Changes)>) {
        self.caches.report_gen = self.caches.report_gen.wrapping_add(1);
        let (report, changes) = found.unzip();
        *self.caches.changes.lock().unwrap() = changes.map(|c| (self.changes_key(), Arc::new(c)));
        self.report = report;
    }

    /// Quits, but first ends a sync over Wi-Fi: else the Walkman would wait for
    /// the rest of it. The second time it quits at once.
    fn quit(&mut self) {
        let route = self.config.settings.wifi_route().filter(|_| self.busy);
        if !self.stopping && route.is_some_and(|r| player::stop(&r.serial)) {
            self.stopping = true;
            return;
        }
        self.should_quit = true;
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if self.busy || self.screen == Screen::Loading {
            if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                // its download can be stopped without leaving
                if self.progress.lock().unwrap().kind == TaskKind::Update {
                    self.updates.cancel.store(true, Ordering::Relaxed);
                    return;
                }
                self.quit();
            }
            return;
        }
        match self.screen {
            Screen::Welcome => self.handle_welcome(key.code),
            Screen::Dashboard => self.handle_dashboard(key.code),
            Screen::Settings => self.handle_settings(key),
            Screen::Text => self.handle_text(key.code),
            Screen::Preview => self.handle_preview(key.code),
            Screen::Likes => self.handle_likes(key.code),
            Screen::Devices => self.handle_devices(key.code),
            Screen::Wifi => self.handle_wifi(key.code),
            Screen::Picker => self.handle_picker(key),
            Screen::Podcasts => self.handle_podcasts(key),
            Screen::Prompt | Screen::Confirm => {
                // what Settings shows may be changed by the answer
                if key.code != KeyCode::Esc {
                    self.page.loaded = None;
                }
                match self.screen {
                    Screen::Prompt => self.handle_prompt(key),
                    _ => self.handle_confirm(key),
                }
            }
            Screen::Loading => {}
        }
    }
}

fn draw(frame: &mut Frame, app: &App) {
    // every frame: logged only when slow enough to notice
    let _span = crate::trace::span_over("tui.draw", 4.0);
    let area = frame.area();
    // the ink background under every screen but Devices, whose sprites and
    // pictures are drawn on the terminal's own background
    let devices = matches!(app.screen, Screen::Devices | Screen::Wifi)
        || (matches!(app.screen, Screen::Prompt | Screen::Confirm)
            && app.overlay_parent == Screen::Devices);
    if !devices {
        theme::paint(frame, area);
    }
    // in tests, a screen that asks a drive panics
    #[cfg(test)]
    let _drawing = crate::storage::Drawing::start();
    if app.busy || app.screen == Screen::Loading {
        draw_progress(frame, area, app);
        return;
    }
    match app.screen {
        Screen::Welcome => draw_welcome(frame, area, app),
        Screen::Dashboard => draw_dashboard(frame, area, app),
        Screen::Settings => draw_settings(frame, area, app),
        Screen::Text => draw_text(frame, area, app),
        Screen::Preview => draw_preview(frame, area, app),
        Screen::Likes => draw_likes(frame, area, app),
        Screen::Devices => draw_devices(frame, area, app),
        Screen::Wifi => {
            draw_devices(frame, area, app);
            draw_wifi(frame, area, app);
        }
        Screen::Picker => draw_picker(frame, area, app),
        Screen::Podcasts => draw_podcasts(frame, area, app),
        Screen::Prompt => {
            draw_parent(frame, area, app);
            draw_prompt(frame, area, app);
        }
        Screen::Confirm => {
            draw_parent(frame, area, app);
            draw_confirm(frame, area, app);
        }
        Screen::Loading => draw_progress(frame, area, app),
    }
}

fn draw_parent(frame: &mut Frame, area: Rect, app: &App) {
    match app.overlay_parent {
        Screen::Welcome => draw_welcome(frame, area, app),
        Screen::Settings => draw_settings(frame, area, app),
        Screen::Text => draw_text(frame, area, app),
        Screen::Preview => draw_preview(frame, area, app),
        Screen::Likes => draw_likes(frame, area, app),
        Screen::Devices => draw_devices(frame, area, app),
        Screen::Picker => draw_picker(frame, area, app),
        Screen::Podcasts => draw_podcasts(frame, area, app),
        _ => draw_dashboard(frame, area, app),
    }
}

/// The title row of a screen past the menu, with the player status on the right.
fn draw_page_header(frame: &mut Frame, area: Rect, app: &App, name: &str, detail: &str) {
    let title = widgets::page_title(name, detail);
    let status = header(app);
    let room = title.width() + status.width() + 2 <= area.width as usize;
    widgets::ends(
        frame,
        area,
        title,
        if room { status } else { Line::default() },
    );
}

/// The player's status on the right of a screen's title row.
fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let status = header(app);
    let row = Rect { height: 1, ..area };
    // the status gives way to the screen's own title on a narrow screen
    if status.width() as u16 + 64 <= area.width {
        frame.render_widget(Paragraph::new(status).alignment(Alignment::Right), row);
    }
}

struct RestoreTerminal {
    /// The window's size before we grew it, put back on exit.
    original_size: Option<(u16, u16)>,
}

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, Show);
        if let Some((cols, rows)) = self.original_size {
            let _ = execute!(stdout(), SetSize(cols, rows));
        }
    }
}

/// Grow a small terminal window to the launcher's default size. Never shrinks.
/// Returns the original size when it asked for a change, so exit can restore it.
fn grow_window() -> Option<(u16, u16)> {
    let (cols, rows) = crossterm::terminal::size().ok()?;
    let (want_cols, want_rows) = crate::launch::WINDOW_SIZE;
    if cols >= want_cols && rows >= want_rows {
        return None;
    }
    execute!(stdout(), SetSize(cols.max(want_cols), rows.max(want_rows))).ok()?;
    Some((cols, rows))
}

/// What to do once the terminal is as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Quit,
    /// Start the version an update put in place.
    Restart,
}

pub fn run() -> Result<Next> {
    let mut app = App::new();
    let original_size = grow_window();
    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, Hide)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let _restore = RestoreTerminal { original_size };
    let mut images = crate::termimg::detect().map(crate::termimg::Images::new);
    IMAGE_PROTOCOL.set(images.as_ref().map(|i| i.protocol()));
    measure_cells();
    app.start();
    let result = loop {
        app.poll_task();
        app.poll_podcasts();
        app.poll_wifi();
        app.poll_updates();
        if app.drives.poll(&app.config, app.busy) {
            app.page.loaded = None;
        }
        app.load_settings();
        if app.plan_shown && !app.busy {
            // built here when a setting it depends on changed, not in `draw`
            let _ = app.changes();
        }
        PLACEMENTS.with_borrow_mut(Vec::clear);
        COVERS.with_borrow_mut(Vec::clear);
        terminal.draw(|f| draw(f, &app))?;
        if let Some(images) = images.as_mut() {
            show_pictures(&mut terminal, images, &app)?;
        }
        if app.should_quit {
            break Ok(());
        }
        if event::poll(Duration::from_millis(80))? {
            let event = event::read()?;
            if let Event::Resize(..) = event {
                // Cells moved: take the pictures down; the next frame puts
                // them back where the cards now are.
                measure_cells();
                if let Some(images) = images.as_mut() {
                    images.clear(&mut std::io::stdout())?;
                }
            }
            if let Event::Key(key) = event {
                let quit = key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'));
                if quit {
                    app.quit();
                } else if key.kind != KeyEventKind::Release {
                    app.handle_key(key);
                }
            }
        }
        if app.should_quit {
            break Ok(());
        }
    };
    if let Some(images) = images.as_mut() {
        let _ = images.clear(&mut std::io::stdout());
    }
    app.drives.finish();
    result.map(|()| match app.restart {
        true => Next::Restart,
        false => Next::Quit,
    })
}

#[cfg(test)]
mod tests {
    use crate::settings::{PromptKind, SettingId};
    use crate::tui::confirm::ConfirmAction;
    use std::time::Instant;

    use super::*;
    use crate::player::PlayerKind;
    use crate::tui::testing::{devices_app, found, render, settings_app, sync_preview};

    /// `draw` panics in tests when a screen asks a drive (`storage::Drawing`),
    /// so this only has to give each screen something to show.
    #[test]
    fn no_screen_asks_a_drive() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let library = folder("library");
        let (internal, sd) = (folder("WALKMAN/MUSIC"), folder("CARD/MUSIC"));
        for kind in PlayerKind::ALL {
            let mut app = settings_app(kind);
            app.config.settings.source_dir = library.clone();
            app.config.set_internal_drive(&internal);
            app.config.set_sd_drive(&sd);
            app.config.detected = devices_app().config.detected;
            app.config.detected[1].internal = internal.clone();
            let report = crate::sync::ScanReport {
                plan: Some(crate::sync::LibraryPlan::default()),
                ..Default::default()
            };
            app.set_report(found(&app.config, report));
            app.plan_shown = true;
            app.preview = app.preview_page();
            let (held, budget) = crate::picker::Picker::inputs(&app.config, app.report.as_ref());
            app.picker = Some(crate::picker::Picker::load(&app.config, &held, budget));
            for read in [false, true] {
                if read {
                    app.drives.read_now(&app.config);
                }
                for screen in [
                    Screen::Welcome,
                    Screen::Dashboard,
                    Screen::Settings,
                    Screen::Text,
                    Screen::Likes,
                    Screen::Devices,
                    Screen::Wifi,
                    Screen::Picker,
                    Screen::Podcasts,
                    Screen::Preview,
                    Screen::Prompt,
                    Screen::Confirm,
                ] {
                    app.overlay_parent = Screen::Dashboard;
                    app.screen = screen;
                    app.load_settings();
                    render(&app, 140, 45);
                }
            }
            app.screen = Screen::Dashboard;
            let body = render(&app, 140, 45);
            assert!(
                body.contains(" connected") && !body.contains("not connected"),
                "{kind}: {body}"
            );
            // the progress screen, with numbers that are due to be read again
            app.begin(TaskKind::Sync);
            {
                let mut p = app.progress.lock().unwrap();
                assert!(p.dest_total > 0, "{kind}");
                p.probe_at = Instant::now().checked_sub(Duration::from_secs(60));
            }
            let body = render(&app, 140, 45);
            assert!(
                body.contains(" dest ") && body.contains("Syncing"),
                "{body}"
            );
        }
    }

    /// A scan's task asks the player everything; `apply_scan` panics in tests
    /// when anything asks it again on the thread that draws.
    #[test]
    fn a_finished_scan_asks_the_player_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("WALKMAN/MUSIC");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(
            dir.path().join("WALKMAN/.scrobbler.log"),
            "#AUDIOSCROBBLER/1.1\nA\tB\tC\t1\t200\tL\t1700000000\t\n",
        )
        .unwrap();
        let finish = |app: &mut App, result: TaskResult| {
            app.busy = true;
            app.task = Some(std::thread::spawn(move || result));
            while app.task.is_some() {
                app.poll_task();
            }
        };
        let report = || crate::sync::ScanReport {
            plan: Some(Default::default()),
            stale_files: vec!["A/Gone.flac".into()],
            ..Default::default()
        };
        let mut app = settings_app(PlayerKind::Cinder);
        app.config.set_internal_drive(&music.to_string_lossy());
        app.screen = Screen::Dashboard;
        let config = app.config.clone();
        finish(&mut app, TaskResult::scan(config.clone(), report()));
        assert!(app.scanned && app.toast.is_empty(), "{}", app.toast);
        assert_eq!(app.scrobble_pending, 1, "{}", app.scrobble_note);
        assert_eq!(app.changes().unwrap().diff.remove_files(), 1);

        let logs = || vec!["Nothing written".to_string()];
        let preview = sync_preview(logs(), config.clone(), report());
        finish(&mut app, preview);
        assert!(app.screen == Screen::Confirm);
        let folder = music.to_string_lossy();
        let first = format!("First sync to {folder}");
        assert!(app.confirm.note.starts_with(&first), "{}", app.confirm.note);
        let preview = TaskResult::cleanup_preview(logs(), config, report());
        finish(&mut app, preview);
        assert!(app.confirm.note.contains(&*folder), "{}", app.confirm.note);
    }

    #[test]
    fn previews_and_finished_tasks_list_the_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("WALKMAN/MUSIC");
        std::fs::create_dir_all(&music).unwrap();
        let mut app = settings_app(PlayerKind::Cinder);
        app.config.set_internal_drive(&music.to_string_lossy());
        let config = app.config.clone();
        let mut rows_after = |result: TaskResult| {
            app.busy = true;
            app.task = Some(std::thread::spawn(move || result));
            while app.task.is_some() {
                app.poll_task();
            }
            app.text.rows.clone()
        };
        let logs = || ["2 files", "- A/Gone.flac", "+ B/New.flac"].map(String::from);
        let report = || crate::sync::ScanReport {
            plan: Some(Default::default()),
            ..Default::default()
        };
        let planned = ["2 files", "+ B/New.flac", "- A/Gone.flac"];
        let sync = sync_preview(logs().into(), config.clone(), report());
        assert_eq!(rows_after(sync), planned);
        let cleanup = TaskResult::cleanup_preview(logs().into(), config, report());
        assert_eq!(rows_after(cleanup), planned);

        let done = rows_after(TaskResult::Logs {
            title: "Sync complete".into(),
            logs: logs().into(),
            rescan: false,
        });
        let saved = done[0].strip_prefix("Log saved: ").expect(&done[0]);
        assert_eq!(done[1..], ["+ B/New.flac", "- A/Gone.flac", "2 files"]);
        // the file reads from its start, as logs do
        let text = std::fs::read_to_string(
            crate::tasklog::dir().join(std::path::Path::new(saved).file_name().unwrap()),
        )
        .unwrap();
        assert!(
            text.ends_with("2 files\n- A/Gone.flac\n+ B/New.flac\n"),
            "{text}"
        );
    }

    /// Hidden files and cover art go too, but they are no songs: counted, they
    /// could make "3186 of 2570", or ask for a typed yes over nothing.
    #[test]
    fn the_large_removal_question_counts_songs() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("WALKMAN/MUSIC");
        std::fs::create_dir_all(&music).unwrap();
        let mut app = settings_app(PlayerKind::Cinder);
        app.config.set_internal_drive(&music.to_string_lossy());
        let songs: Vec<String> = (0..40).map(|i| format!("A/{i}.flac")).collect();
        let hidden = (0..40).map(|i| format!("A/._{i}.flac"));
        let mut preview = |going: usize| {
            let scan = crate::sync::DeviceScan {
                files: songs
                    .iter()
                    .map(|s| (crate::storage::fold_rel(s), (1, 0.0)))
                    .collect(),
                artist_files: [("A".to_string(), songs.clone())].into(),
                ..Default::default()
            };
            let report = crate::sync::ScanReport {
                plan: Some(Default::default()),
                device_scans: [(app.config.dest_drive(), scan)].into(),
                stale_files: songs[..going]
                    .iter()
                    .cloned()
                    .chain(hidden.clone())
                    .collect(),
                ..Default::default()
            };
            let result = sync_preview(Vec::new(), app.config.clone(), report);
            app.busy = true;
            app.task = Some(std::thread::spawn(move || result));
            while app.task.is_some() {
                app.poll_task();
            }
            // the yes still covers every file that goes
            assert_eq!(app.confirm.removals.len(), going + 40);
            app.confirm.question.clone()
        };
        assert_eq!(
            preview(30),
            "Remove 30 of 40 songs (75% of the player's music)?"
        );
        assert_eq!(preview(0), "Run the real sync now?");
    }

    /// A sync that stops at a removal nobody was shown asks once more, and the
    /// question says why.
    #[test]
    fn a_stopped_sync_says_why_it_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = settings_app(PlayerKind::Ipod);
        app.config.set_internal_drive(&dir.path().to_string_lossy());
        let why = "Stopped: 1 file you were not shown would be removed too, such as A/1.mp3.";
        let preview = crate::sync::confirmed::Preview {
            logs: vec![why.into()],
            report: crate::sync::ScanReport {
                plan: Some(Default::default()),
                ..Default::default()
            },
            playlists: None,
        };
        let result = TaskResult::sync_preview(app.config.clone(), preview, Some(why.into()));
        app.busy = true;
        app.task = Some(std::thread::spawn(move || result));
        while app.task.is_some() {
            app.poll_task();
        }
        assert_eq!(app.confirm.question, "Sync with these removals too?");
        assert!(app.confirm.note.contains(why), "{}", app.confirm.note);
        let body = render(&app, 120, 34);
        assert!(body.contains("1 file you were not shown"), "{body}");
        assert!(!body.contains("Run the real sync now?"), "{body}");
    }

    /// With no folder on a player the preview says why, and asks nothing.
    #[test]
    fn a_sync_to_nowhere_is_not_offered() {
        let mut app = settings_app(PlayerKind::Cinder);
        let profile = app.config.settings.active_profile_mut();
        profile.dest = "sd".into();
        profile.sd_drive.clear();
        let report = crate::sync::ScanReport {
            plan: Some(Default::default()),
            ..Default::default()
        };
        let shown = vec!["A sync would stop here".to_string()];
        let result = sync_preview(shown, app.config.clone(), report);
        app.busy = true;
        app.task = Some(std::thread::spawn(move || result));
        while app.task.is_some() {
            app.poll_task();
        }
        assert!(app.screen == Screen::Text);
        assert!(app.confirm.question.is_empty());
    }

    /// Asking what a volume is starts `diskutil` on a Mac, which takes about
    /// 90 ms for each: a task does that, never the thread that draws.
    #[test]
    fn no_key_asks_what_a_volume_is() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
            while app.task.is_some() {
                app.poll_task();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("IPOD/iPod_Control/Music");
        std::fs::create_dir_all(&music).unwrap();
        let mut app = settings_app(PlayerKind::Ipod);
        // typed, so no search for the players of this computer starts
        app.config.set_internal_drive(&music.to_string_lossy());

        press(&mut app, KeyCode::Char('b'));
        assert!(app.screen == Screen::Confirm && app.confirm.action == ConfirmAction::IpodDb);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('e'));
        assert!(app.screen == Screen::Confirm && app.confirm.action == ConfirmAction::Eject);
        assert!(app.text.rows.iter().any(|r| r.contains("internal")));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);

        // Settings names the drive as the task found it
        app.open_settings();
        app.load_settings();
        let named = app.page.loaded.as_ref().unwrap().values
            [&SettingId::Typed(PromptKind::Internal)]
            .clone();
        assert!(named.ends_with(']'), "{named}");
        app.say_mounts(false);
        assert!(app.toast.starts_with(&named), "{}", app.toast);
        assert_eq!(crate::storage::volume::DISK_QUESTIONS.get(), 0);

        // gone: said on the screen it was asked from
        std::fs::remove_dir_all(dir.path().join("IPOD")).unwrap();
        app.screen = Screen::Dashboard;
        for (key, said) in [('b', "not connected"), ('e', "nothing to eject")] {
            press(&mut app, KeyCode::Char(key));
            assert!(app.screen == Screen::Dashboard && !app.busy);
            assert!(app.toast.contains(said), "{}", app.toast);
        }
        assert_eq!(crate::storage::volume::DISK_QUESTIONS.get(), 0);
    }

    #[test]
    #[should_panic(expected = "a drive was asked while drawing")]
    fn asking_a_drive_while_drawing_fails_a_test() {
        let _drawing = crate::storage::Drawing::start();
        crate::storage::disk_usage("/");
    }
}
