//! Ratatui dashboard — port of the Python front-end.

use std::collections::HashSet;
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

use crate::audiomuse;
use crate::likes;
use crate::secrets::Place;
use crate::settings;
use crate::sync::{self, AppConfig, ScanReport};
use crate::ui::{theme, widgets};
use crate::update;
use crate::util::format::plural;

mod accounts;
mod choose;
mod confirm;
mod dashboard;
mod devices;
mod drives;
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

use choose::draw_picker;
use confirm::{draw_confirm, ConfirmAction};
use dashboard::{draw_dashboard, header};
use devices::draw_devices;
use drives::Drives;
use likes_screen::draw_likes;
use pictures::{measure_cells, show_pictures, COVERS, IMAGE_PROTOCOL, PLACEMENTS};
use podcasts::{draw_podcasts, PodcastNote};
use preview::{draw_preview, ChangesKey, PreviewPage};
use progress::{draw_progress, is_updating, ArtCache};
use prompt::draw_prompt;
use scanned::{PlayerNotes, Scanned};
use settings_screen::draw_settings;
use task::{Progress, TaskResult};
use text::draw_text;
use welcome::draw_welcome;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    /// No library folder yet: asks for one (`crate::welcome`).
    Welcome,
    Dashboard,
    Settings,
    Text,
    Likes,
    Devices,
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
    /// More words under a confirm's question (the shrink confirm's why).
    confirm_note: String,
    toast: String,
    screen: Screen,
    menu: usize,
    scroll: usize,
    text_title: String,
    text_rows: Vec<String>,
    /// The Settings screen: its section, row and search (`settings.rs`).
    page: settings::Page,
    updates: update::Updates,
    /// The first scan is done, so an update may be looked for.
    scanned: bool,
    /// Start again once the terminal is as it was.
    restart: bool,
    /// ListenBrainz refused the saved token when it was last checked.
    token_refused: bool,
    /// Where secrets are to be moved (`parse_store`), once confirmed.
    move_to: String,
    overlay_parent: Screen,
    prompt_label: String,
    prompt_buf: String,
    prompt_kind: String,
    prompt_cursor: usize,
    confirm_q: String,
    confirm_buf: String,
    confirm_action: ConfirmAction,
    /// The removals the last sync or cleanup preview showed (folded paths).
    confirmed: Arc<HashSet<String>>,
    /// Where secrets were kept before they were moved, to be asked about.
    old_copy: Option<Place>,
    likes: Option<likes::Session>,
    likes_plan: Option<likes::Plan>,
    /// A previewed iPod playlist plan waiting for its confirm.
    pending_playlists: Option<crate::playlists::IpodPlan>,
    /// The Choose music screen, while it is open.
    picker: Option<crate::picker::Picker>,
    /// The Podcasts screen, while it is open.
    podcasts: Option<Box<crate::podcast::screen::PodcastScreen>>,
    /// This player's podcasts for the dashboard and the Preview; None when
    /// none are followed.
    podcast_note: Option<PodcastNote>,
    /// Devices screen: the player whose chosen music `c` copies.
    copy_from: Option<String>,
    likes_idx: usize,
    devices_idx: usize,
    /// How the Devices screen last stood its tiles, for its keys.
    devices_grid: std::cell::Cell<tiles::Grid>,
    welcome_idx: usize,
    /// Where music usually is here, for the first-run screen to suggest.
    usual_folder: Option<String>,
    progress: Arc<Mutex<Progress>>,
    busy: bool,
    should_quit: bool,
    task: Option<JoinHandle<TaskResult>>,
    scrobble_note: String,
    scrobble_pending: usize,
    /// Bumped whenever `report` is replaced, so cached views of it go stale.
    report_gen: u64,
    /// What a sync by `report` would change. It comes with the report, and is
    /// made anew only when a setting it depends on changed.
    changes: Mutex<Option<(ChangesKey, Arc<sync::Changes>)>>,
    /// The player's drives as last read, for every screen to draw.
    drives: Drives,
    art: Mutex<ArtCache>,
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
            confirm_note: String::new(),
            toast,
            screen: Screen::Dashboard,
            menu: 0,
            scroll: 0,
            text_title: String::new(),
            text_rows: Vec::new(),
            page: settings::Page::default(),
            updates: update::Updates::load(),
            scanned: false,
            restart: false,
            token_refused: false,
            move_to: String::new(),
            overlay_parent: Screen::Dashboard,
            prompt_label: String::new(),
            prompt_buf: String::new(),
            prompt_kind: String::new(),
            prompt_cursor: 0,
            confirm_q: String::new(),
            confirm_buf: String::new(),
            confirm_action: ConfirmAction::None,
            confirmed: Arc::default(),
            old_copy: None,
            likes: None,
            likes_plan: None,
            pending_playlists: None,
            picker: None,
            podcasts: None,
            podcast_note: None,
            copy_from: None,
            likes_idx: 0,
            devices_idx: 0,
            devices_grid: Default::default(),
            welcome_idx: 0,
            usual_folder: None,
            progress: Arc::new(Mutex::new(Progress::default())),
            busy: false,
            should_quit: false,
            task: None,
            scrobble_note: "open Scrobbles (6) or rescan".into(),
            scrobble_pending: 0,
            report_gen: 0,
            changes: Mutex::new(None),
            drives: Drives::default(),
            art: Mutex::new(ArtCache::default()),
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

    fn show_plays(&mut self, files: &[sync::ScrobbleFile]) {
        self.scrobble_pending = files.iter().map(|f| f.pending).sum();
        self.scrobble_note = if files.is_empty() {
            sync::missing_scrobble_message(&self.config).into()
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
        self.spawn("Indexing library", move |p| {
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
        self.spawn("Indexing Walkman", move |p| {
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
        self.report_gen = self.report_gen.wrapping_add(1);
        let (report, changes) = found.unzip();
        *self.changes.lock().unwrap() = changes.map(|c| (self.changes_key(), Arc::new(c)));
        self.report = report;
    }

    /// Playlists on the player. On an iPod: every source planned together,
    /// then an offer to pull AudioMuse and Navidrome now. On a Walkman: the
    /// library playlists, then an offer to pull AudioMuse mixes.
    fn do_playlists(&mut self) {
        let sources = crate::playlists::pull_sources(&self.config);
        if self.config.is_ipod() && crate::playlists::ipod_target(&self.config).is_some() {
            let config = self.config.clone();
            self.spawn("Planning playlists", move |p| {
                p("Reading playlists...", 0, 0);
                TaskResult::Playlists {
                    title: "Playlists — iPod (library, AudioMuse, Navidrome)".into(),
                    rows: crate::playlists::ipod_listing(&config).unwrap_or_default(),
                    sources,
                }
            });
            return;
        }
        let Some(report) = &self.report else {
            self.toast = "no scan data — press r".into();
            return;
        };
        let mut rows = Vec::new();
        if let Some(plan) = &report.plan {
            for (name, tracks) in &plan.playlist {
                rows.push(format!("{name}  {}", plural(tracks.len(), "track")));
            }
        }
        if rows.is_empty() {
            rows.push("no playlists found".into());
        }
        self.show_text("Playlists", rows);
        if !sources.is_empty() {
            self.ask(
                &format!("Pull {} now?", sources.join(" and ")),
                ConfirmAction::PullPlaylists,
            );
        }
    }

    fn do_scrobbles(&mut self) {
        let files = sync::list_scrobble_files(&self.config);
        if files.is_empty() {
            self.show_text(
                "Scrobbles",
                vec![sync::missing_scrobble_message(&self.config).into()],
            );
            return;
        }
        let rows: Vec<String> = files
            .iter()
            .map(|f| format!("{}: {} pending", f.path, f.pending))
            .collect();
        self.show_text("Scrobbles", rows);
        self.ask(
            "Upload these plays to ListenBrainz and clear them?",
            ConfirmAction::Scrobbles,
        );
    }

    fn ask_ipod_db(&mut self) {
        let music = self.config.internal_drive();
        if music.is_empty() || !std::path::Path::new(&music).is_dir() {
            self.toast = "iPod not connected — plug it in and try again".into();
            return;
        }
        let rows = vec![
            format!("Music folder: {music}"),
            String::new(),
            "Reads the tags of every song in this folder (and .m3u8 playlists in it and".into(),
            "in /Playlists), then rewrites iPod_Control/iTunes/iTunesDB and signs it.".into(),
            "Nothing is copied from the library. Plays, ratings and track ids are kept;".into(),
            "the old database is kept as iTunesDB.prev.".into(),
            "Album covers (cover.jpg etc., else embedded art) are written to".into(),
            "iPod_Control/Artwork; only new or changed covers are rendered.".into(),
        ];
        self.show_text("Rebuild iTunesDB", rows);
        self.ask("Rebuild the iPod's iTunesDB now?", ConfirmAction::IpodDb);
    }

    fn do_audiomuse(&mut self) {
        self.config.import_device_credentials();
        if audiomuse::android_blocks_audiomuse(&self.config) {
            self.toast = format!("AudioMuse skipped ({})", self.config.settings.device_kind());
            return;
        }
        if !audiomuse::configured(&self.config) {
            self.toast = "AudioMuse not configured — set its URL in Settings".into();
            return;
        }
        let config = self.config.clone();
        self.spawn("Fetching AudioMuse", move |p| {
            let mut status = |msg: &str| p(msg, 0, 0);
            TaskResult::AudioMuse(audiomuse::prepare(&config, &mut status))
        });
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if self.busy || self.screen == Screen::Loading {
            if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                // its download can be stopped without leaving
                if is_updating(&self.progress.lock().unwrap()) {
                    self.updates.cancel.store(true, Ordering::Relaxed);
                    return;
                }
                self.should_quit = true;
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
    let devices = app.screen == Screen::Devices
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
                    app.should_quit = true;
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
    use std::time::Instant;

    use super::*;
    use crate::tui::testing::{devices_app, found, render, settings_app};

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
        for kind in ["cinder", "stock", "android-walkman", "ipod", "zune"] {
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
            app.begin("Syncing");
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
        let mut app = settings_app("cinder");
        app.config.set_internal_drive(&music.to_string_lossy());
        app.screen = Screen::Dashboard;
        let config = app.config.clone();
        finish(&mut app, TaskResult::scan(config.clone(), report()));
        assert!(app.scanned && app.toast.is_empty(), "{}", app.toast);
        assert_eq!(app.scrobble_pending, 1, "{}", app.scrobble_note);
        assert_eq!(app.changes().unwrap().diff.remove_files(), 1);

        let logs = || vec!["Nothing written".to_string()];
        let preview = TaskResult::sync_preview(logs(), config.clone(), report());
        finish(&mut app, preview);
        assert!(app.screen == Screen::Confirm);
        let folder = music.to_string_lossy();
        let first = format!("First sync to {folder}");
        assert!(app.confirm_note.starts_with(&first), "{}", app.confirm_note);
        let preview = TaskResult::cleanup_preview(logs(), config, report());
        finish(&mut app, preview);
        assert!(app.confirm_note.contains(&*folder), "{}", app.confirm_note);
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
        let mut app = settings_app("ipod");
        // typed, so no search for the players of this computer starts
        app.config.set_internal_drive(&music.to_string_lossy());

        press(&mut app, KeyCode::Char('b'));
        assert!(app.screen == Screen::Confirm && app.confirm_action == ConfirmAction::IpodDb);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('e'));
        assert!(app.screen == Screen::Confirm && app.confirm_action == ConfirmAction::Eject);
        assert!(app.text_rows.iter().any(|r| r.contains("internal")));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);

        // Settings names the drive as the task found it
        app.open_settings();
        app.load_settings();
        let named = app.page.loaded.as_ref().unwrap().values["internal"].clone();
        assert!(named.ends_with(']'), "{named}");
        app.say_mounts(false);
        assert!(app.toast.starts_with(&named), "{}", app.toast);
        assert_eq!(crate::walkman::DISK_QUESTIONS.get(), 0);

        // gone: said on the screen it was asked from
        std::fs::remove_dir_all(dir.path().join("IPOD")).unwrap();
        app.screen = Screen::Dashboard;
        for (key, said) in [('b', "not connected"), ('e', "nothing to eject")] {
            press(&mut app, KeyCode::Char(key));
            assert!(app.screen == Screen::Dashboard && !app.busy);
            assert!(app.toast.contains(said), "{}", app.toast);
        }
        assert_eq!(crate::walkman::DISK_QUESTIONS.get(), 0);
    }

    #[test]
    #[should_panic(expected = "a drive was asked while drawing")]
    fn asking_a_drive_while_drawing_fails_a_test() {
        let _drawing = crate::storage::Drawing::start();
        crate::storage::disk_usage("/");
    }
}
