//! Ratatui dashboard — port of the Python front-end.

use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetSize,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Gauge, List, ListItem, ListState, Padding, Paragraph, Widget, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::art::{self, ArtRaster};
use crate::audiomuse;
use crate::badge;
use crate::catalog;
use crate::credentials::{Credentials, Moved};
use crate::eject;
use crate::ferry;
use crate::likes;
use crate::listenbrainz::ListenBrainz;
use crate::navidrome;
use crate::night;
use crate::rain;
use crate::secrets::{self, Place, Store};
use crate::settings;
use crate::sprites;
use crate::storage;
use crate::sync::{self, AppConfig, ScanReport};
use crate::theme::{self, keycap};
use crate::update;
use crate::walkman::{self, DetectedDevice};
use std::collections::{BTreeMap, HashMap, HashSet};

mod drives;

use drives::{DriveView, Drives, Places};

const AMBER: Color = Color::Rgb(255, 176, 32);
// The palette every screen shares (`theme.rs`, from the design mockup).
const UI_TEXT: Color = theme::TEXT;
const UI_MUTED: Color = theme::MUTED;
const UI_GROUP: Color = theme::GROUP;
const UI_LINE: Color = theme::LINE;
const UI_GREEN: Color = theme::GREEN;
const UI_RED: Color = theme::RED;
const UI_YELLOW: Color = theme::YELLOW;
const DEST_SOLID: Color = Color::Green;
const DEST_GHOST: Color = Color::Rgb(48, 120, 64);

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
    welcome_idx: usize,
    /// Where music usually is here, for the first-run screen to suggest.
    usual_folder: Option<String>,
    progress: Arc<Mutex<Progress>>,
    busy: bool,
    should_quit: bool,
    task: Option<JoinHandle<TaskResult>>,
    scrobble_note: String,
    scrobble_pending: usize,
    copy_jobs: usize,
    /// Bumped whenever `report` is replaced, so cached views of it go stale.
    report_gen: u64,
    /// The dashboard's plan diff, computed once per report (and per the
    /// config fields it reads), not on every frame.
    diff_cache: Mutex<Option<(DiffKey, Arc<sync::PlanDiff>)>>,
    /// The player's drives as last read, for every screen to draw.
    drives: Drives,
    art: Mutex<ArtCache>,
}

/// What a cached `PlanDiff` was built from: the report, plus the config
/// fields `build_copy_jobs` and `classify_plan_diff` read.
#[derive(Clone, PartialEq, Eq)]
struct DiffKey {
    report_gen: u64,
    places: Places,
    keep_existing: bool,
}

#[derive(Default)]
struct ArtCache {
    key: Option<(String, u16, u16)>,
    raster: Option<ArtRaster>,
    /// The last album's cover, falling away just after the album changed.
    prev: Option<ArtRaster>,
    changed_at: Option<Instant>,
    seed: u64,
}

enum TaskResult {
    Scan {
        config: AppConfig,
        report: ScanReport,
    },
    Logs {
        title: String,
        logs: Vec<String>,
        rescan: bool,
    },
    SyncPreview {
        logs: Vec<String>,
        config: AppConfig,
        report: ScanReport,
    },
    CleanupPreview {
        logs: Vec<String>,
        config: AppConfig,
        report: ScanReport,
    },
    AudioMuse(audiomuse::PullResult),
    /// The Playlists screen, and which services it can pull from now.
    Playlists {
        title: String,
        rows: Vec<String>,
        sources: Vec<&'static str>,
    },
    /// A fresh iPod pull, to preview before writing.
    PlaylistsPulled(crate::playlists::Pulled),
    /// The Choose music screen, loaded.
    Picker(Box<crate::picker::Picker>),
    /// Navidrome and AudioMuse read again for the Choose music screen.
    PickerPlaylists {
        notes: Vec<String>,
        cache: crate::playlists::RemoteCache,
    },
    LikesReady {
        session: likes::Session,
        plan: likes::Plan,
    },
    LikesLogs {
        session: likes::Session,
        plan: likes::Plan,
        title: String,
        logs: Vec<String>,
    },
    /// Players found by the Devices screen.
    Devices(Vec<DetectedDevice>),
    /// Players were looked for (see `look_then`): whether the one in use is
    /// another or in another place now, and what comes next.
    Looked {
        config: AppConfig,
        drives: DriveView,
        changed: bool,
        then: fn(&mut App, bool),
    },
    /// The active player was ejected: rescanned, then the Devices screen opens.
    Ejected {
        name: String,
        config: AppConfig,
        report: ScanReport,
        devices: Vec<DetectedDevice>,
    },
    /// A ListenBrainz token was checked against the server.
    TokenChecked {
        token: String,
        result: Result<String, String>,
    },
    /// A Navidrome API key was checked against the server.
    NavidromeKeyChecked {
        key: String,
        result: Result<String, navidrome::KeyProblem>,
    },
    /// A saved Podcast Index key and secret were tried (see `check_index`).
    PodcastIndexChecked(Result<(bool, String), String>),
    /// A Zune was opened and its MTPZ handshake tried (Settings ▸ Player ▸ Test the connection).
    ZuneChecked(Result<String, String>),
    /// The store with the Podcast Index key was opened, or why not.
    PodcastsReady(Option<String>),
    /// Accounts saved in another store, and what to say then.
    AccountsSaved(Result<Credentials, String>, String),
    /// The secrets were moved to this store.
    SecretsMoved(Store, Result<Moved, String>),
    /// This version was put in place of the running one, or why not.
    Updated(String, Result<(), String>),
    /// The old copy in 1Password was archived.
    OldCopyArchived(Result<(), String>),
    /// Songs counted in a new library folder, and whether that was all of them.
    LibraryCounted(usize, bool),
    /// The first-run screen's picker closed: the folder, or `None` if cancelled.
    FolderPicked(Result<Option<String>, String>),
    /// The folder chosen there, looked into: how many songs, and whether that
    /// was all of them, or why it won't do.
    FirstFolder(String, Result<(usize, bool), String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmAction {
    None,
    Sync,
    /// A sync that removes a large share of the player's music: needs "yes".
    SyncLarge,
    Cleanup,
    Scrobbles,
    AudioMuse,
    PullPlaylists,
    ApplyPlaylists,
    LikesApply,
    IpodDb,
    Eject,
    /// Delete the credentials file from before the app was renamed.
    DeleteOldCredentials,
    /// Download the new version and put it in place.
    InstallUpdate,
    /// Start the new version now.
    Restart,
    /// Move the secrets to another store (`move_to`).
    MoveSecrets,
    /// Archive the app's 1Password item (`old_copy`), its secrets moved.
    ArchiveOldCopy,
    /// Copy another player's chosen music (`copy_from`) to the active one.
    CopySelection,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProgressUnit {
    #[default]
    Count,
    Bytes,
}

#[derive(Default, Clone)]
struct Progress {
    title: String,
    message: String,
    lines: Vec<String>,
    done: u64,
    total: u64,
    unit: ProgressUnit,
    started: Option<Instant>,
    last_at: Option<Instant>,
    last_bytes: u64,
    bps: Option<f64>,
    ticks: u32,
    eta_secs: Option<f64>,
    eta_at: Option<Instant>,
    dest_total: u64,
    dest_projected: u64,
    dest_freed: u64,
    probe_used: u64,
    probe_done: u64,
    probe_at: Option<Instant>,
    /// Covers of the albums being liked, for the likes ferry.
    covers: Arc<Vec<ferry::Cover>>,
    /// What the sync will copy, for the art panel's track rain.
    copy_plan: Arc<rain::CopyPlan>,
    /// Where the copy loop is within each album.
    album_run: rain::AlbumRun,
    /// Log lines so far, and when the last one came, for the night music.
    steps: u64,
    step_at: Option<Instant>,
    /// Picks the night music's notes, fresh for each task.
    run_seed: u64,
}

/// The dashboard menu, grouped by task: (key, label, action, group). Services
/// (ListenBrainz, AudioMuse, Navidrome, MusicBee) are set up under Accounts and
/// feed these tasks; the menu names what is done, not who does it.
const ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("1", "Sync library to the player", "sync", "Sync"),
    ("2", "Preview (added / modified / removed)", "plan", "Sync"),
    ("4", "Choose music for this player", "choose", "Sync"),
    ("7", "Podcasts for this player", "podcasts", "Sync"),
    ("r", "Refresh the preview", "refresh", "Sync"),
    ("3", "Playlists (view and pull)", "playlists", "Playlists"),
    ("5", "Likes", "likes", "Likes & plays"),
    ("6", "Upload scrobbles", "scrobbles", "Likes & plays"),
    ("d", "Choose player", "devices", "Player"),
    ("e", "Eject the player", "eject", "Player"),
    ("w", "Index the player", "index_walkman", "Player"),
    ("9", "Clean up stale files", "cleanup", "Player"),
    ("b", "Rebuild the iPod database", "ipod_db", "Player"),
    (
        "i",
        "Index library (changed folders)",
        "index_library",
        "Library",
    ),
    (
        "I",
        "Re-index whole library",
        "index_library_full",
        "Library",
    ),
    ("s", "Settings", "settings", "Setup"),
    ("l", "Accounts", "accounts", "Setup"),
    ("q", "Quit", "quit", "Setup"),
];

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
            welcome_idx: 0,
            usual_folder: None,
            progress: Arc::new(Mutex::new(Progress::default())),
            busy: false,
            should_quit: false,
            task: None,
            scrobble_note: "open Scrobbles (6) or rescan".into(),
            scrobble_pending: 0,
            copy_jobs: 0,
            report_gen: 0,
            diff_cache: Mutex::new(None),
            drives: Drives::default(),
            art: Mutex::new(ArtCache::default()),
        }
    }

    fn show_text(&mut self, title: &str, rows: Vec<String>) {
        self.text_title = title.into();
        self.text_rows = cap_text_rows(rows);
        self.scroll = 0;
        self.screen = Screen::Text;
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

    fn ask(&mut self, question: &str, action: ConfirmAction) {
        self.remember_parent();
        self.confirm_q = question.into();
        self.confirm_note.clear();
        self.confirm_buf.clear();
        self.confirm_action = action;
        self.screen = Screen::Confirm;
    }

    fn prompt(&mut self, label: &str, kind: &str) {
        self.remember_parent();
        self.prompt_label = label.into();
        self.prompt_kind = kind.into();
        self.prompt_buf = prompt_seed(self, kind);
        self.prompt_cursor = self.prompt_buf.chars().count();
        self.screen = Screen::Prompt;
    }

    fn prompt_insert(&mut self, c: char) {
        let (buf, cursor) = insert_at(&self.prompt_buf, self.prompt_cursor, c);
        self.prompt_buf = buf;
        self.prompt_cursor = cursor;
    }

    fn prompt_backspace(&mut self) {
        let (buf, cursor) = backspace_at(&self.prompt_buf, self.prompt_cursor);
        self.prompt_buf = buf;
        self.prompt_cursor = cursor;
    }

    fn prompt_delete(&mut self) {
        let (buf, cursor) = delete_at(&self.prompt_buf, self.prompt_cursor);
        self.prompt_buf = buf;
        self.prompt_cursor = cursor;
    }

    fn begin(&mut self, title: &str) {
        // an update has nothing to do with the player
        let dest = match title {
            UPDATING => String::new(),
            _ => self.config.dest_drive(),
        };
        let (dest_total, dest_used) = self
            .drives
            .view()
            .space(&dest)
            .or_else(|| storage::disk_usage(&dest))
            .map(|(total, free)| (total, total.saturating_sub(free)))
            .unwrap_or((0, volume_used(self, &dest)));
        let (add, remove) = match title {
            "Syncing" => self
                .report
                .as_ref()
                .map(|report| sync::dest_space_delta(&self.config, report))
                .unwrap_or((0, 0)),
            "Cleanup" => {
                let (_, remove) = self
                    .report
                    .as_ref()
                    .map(|report| sync::dest_space_delta(&self.config, report))
                    .unwrap_or((0, 0));
                (0, remove)
            }
            _ => (0, 0),
        };
        let dest_projected = if add == 0 && remove == 0 {
            dest_used
        } else {
            dest_used.saturating_add(add).saturating_sub(remove)
        };
        let track_dest = matches!(
            title,
            "Syncing" | "Cleanup" | "Sync preview" | "Cleanup preview"
        );
        let now = Instant::now();
        *self.progress.lock().unwrap() = Progress {
            title: title.into(),
            dest_total: if track_dest { dest_total } else { 0 },
            dest_projected: if track_dest { dest_projected } else { 0 },
            dest_freed: if matches!(title, "Syncing" | "Cleanup") {
                remove
            } else {
                0
            },
            probe_used: if track_dest { dest_used } else { 0 },
            probe_done: 0,
            probe_at: if track_dest { Some(now) } else { None },
            started: Some(now),
            ..Progress::default()
        };
        self.remember_parent();
        self.screen = Screen::Loading;
        self.busy = true;
    }

    fn spawn<F>(&mut self, title: &str, work: F)
    where
        F: FnOnce(&mut dyn FnMut(&str, u64, u64)) -> TaskResult + Send + 'static,
    {
        if self.busy {
            return;
        }
        // whoever said no to the last task may say yes to this one
        secrets::forget_trouble();
        self.begin(title);
        let progress = Arc::clone(&self.progress);
        crate::trace::mark(&format!("task.start {title}"));
        let player = self.drives.player();
        self.task = Some(thread::spawn(move || {
            let _player = drives::hold(&player);
            let _span = crate::trace::span("task");
            // Sleep suspends USB and drops a disk-mode player mid-copy.
            let _awake = crate::keepawake::KeepAwake::new();
            let mut cb = |msg: &str, done: u64, total: u64| note(&progress, msg, done, total);
            work(&mut cb)
        }));
    }

    fn poll_task(&mut self) {
        let Some(handle) = self.task.take() else {
            return;
        };
        if !handle.is_finished() {
            self.task = Some(handle);
            return;
        }
        self.busy = false;
        self.page.loaded = None;
        if self.screen == Screen::Loading {
            self.screen = self.overlay_back();
        }
        match handle.join() {
            Ok(TaskResult::Scan { config, report }) => {
                self.apply_scan(config, report);
                self.scanned = true;
            }
            Ok(TaskResult::Ejected {
                name,
                config,
                report,
                devices,
            }) => {
                self.apply_scan(config, report);
                self.config.detected = devices;
                self.likes = None;
                self.likes_plan = None;
                self.devices_idx = 0;
                self.screen = Screen::Devices;
                self.toast = format!("{name} ejected — safe to unplug; choose a player");
            }
            Ok(TaskResult::Logs {
                title,
                mut logs,
                rescan,
            }) => {
                // kept on disk, so the log can be read after this screen closes
                match crate::tasklog::save(&title, &logs) {
                    Ok(path) => {
                        logs.push(format!("Log saved: {}", crate::zune::keys::shown(&path)))
                    }
                    Err(e) => logs.push(format!("Log not saved: {e}")),
                }
                self.show_text(&title, logs);
                if rescan {
                    self.rescan();
                }
            }
            Ok(TaskResult::SyncPreview {
                logs,
                config,
                report,
            }) => {
                let dest = config.dest_drive();
                let held = report
                    .device_scans
                    .get(&dest)
                    .map(|s| s.files.len())
                    .unwrap_or(0);
                let removing = report.stale_files.len();
                let planned = report.plan.is_some();
                self.confirmed = shown_removals(&report);
                self.apply_dest_report(config, report);
                self.show_notices();
                self.show_text("Sync preview — nothing written yet", logs);
                if !planned {
                    return;
                }
                match large_removal(removing, held) {
                    Some(pct) => {
                        // the shrink confirm sits over the preview by reason
                        self.do_plan();
                        self.ask(
                            &format!(
                                "Remove {removing} of {held} files ({pct}% of the player's music)?"
                            ),
                            ConfirmAction::SyncLarge,
                        );
                        self.confirm_note = shrink_note(self.config.is_ipod());
                    }
                    None => self.ask("Run the real sync now?", ConfirmAction::Sync),
                }
                if self.config.target_is_new() {
                    let first = format!("First sync to {}.", self.config.target_line());
                    self.confirm_note = format!("{first} {}", self.confirm_note);
                }
            }
            Ok(TaskResult::CleanupPreview {
                logs,
                config,
                report,
            }) => {
                let blocked = report.plan.is_none().then(|| report.blocked.clone());
                self.confirmed = shown_removals(&report);
                self.apply_dest_report(config, report);
                if let Some(why) = blocked {
                    self.show_text("Cleanup preview", vec![why, "Nothing was changed.".into()]);
                    return;
                }
                self.show_text("Cleanup preview", logs);
                self.ask(
                    "Delete the stale files listed above?",
                    ConfirmAction::Cleanup,
                );
                self.confirm_note = format!("They are in {}.", self.config.target_line());
            }
            Ok(TaskResult::AudioMuse(preview)) => {
                if !preview.skipped.is_empty() {
                    self.toast = preview.skipped;
                } else if !preview.error.is_empty() {
                    self.show_text("AudioMuse failed", audiomuse::preview_rows(&preview));
                } else {
                    self.show_text(
                        "AudioMuse preview — nothing written yet",
                        audiomuse::preview_rows(&preview),
                    );
                    let question = if preview.ipod {
                        "Write these playlists to the iPod and copy their missing tracks?"
                    } else {
                        "Write mixes and scores to the Walkman?"
                    };
                    self.ask(question, ConfirmAction::AudioMuse);
                }
            }
            Ok(TaskResult::Playlists {
                title,
                rows,
                sources,
            }) => {
                self.show_text(&title, rows);
                if !sources.is_empty() {
                    let question = if self.config.is_ipod() {
                        format!(
                            "Pull {} now and preview the iPod's playlists?",
                            sources.join(" and ")
                        )
                    } else {
                        format!("Pull {} now?", sources.join(" and "))
                    };
                    self.ask(&question, ConfirmAction::PullPlaylists);
                }
            }
            Ok(TaskResult::PlaylistsPulled(pulled)) => {
                if !pulled.error.is_empty() {
                    self.show_text("Playlists", vec![pulled.error]);
                } else {
                    self.show_text("Playlists preview — nothing written yet", pulled.rows);
                    self.pending_playlists = Some(pulled.plan);
                    self.ask(
                        "Write these playlists to the iPod and copy their missing tracks?",
                        ConfirmAction::ApplyPlaylists,
                    );
                }
            }
            Ok(TaskResult::Picker(picker)) => {
                self.picker = Some(*picker);
                self.screen = Screen::Picker;
            }
            Ok(TaskResult::PickerPlaylists { notes, cache }) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.set_remote(&cache);
                    self.screen = Screen::Picker;
                }
                self.toast = notes.join(" · ");
            }
            Ok(TaskResult::LikesReady { session, plan }) => {
                self.likes = Some(session);
                self.likes_plan = Some(plan);
                self.likes_idx = 0;
                self.screen = Screen::Likes;
            }
            Ok(TaskResult::LikesLogs {
                session,
                plan,
                title,
                logs,
            }) => {
                self.likes = Some(session);
                self.likes_plan = Some(plan);
                self.show_text(&title, logs);
            }
            Ok(TaskResult::Devices(found)) => {
                self.config.detected = found;
                let count = device_entries(&self.config, self.drives.view()).len();
                self.devices_idx = self.devices_idx.min(count.saturating_sub(1));
                self.screen = Screen::Devices;
            }
            Ok(TaskResult::Looked {
                config,
                drives,
                changed,
                then,
            }) => {
                self.config = config;
                self.drives.know(&self.config, drives);
                then(self, changed);
            }
            Ok(TaskResult::TokenChecked { token, result }) => {
                self.screen = Screen::Settings;
                self.finish_token_check(token, result);
            }
            Ok(TaskResult::NavidromeKeyChecked { key, result }) => {
                self.screen = Screen::Settings;
                self.finish_navidrome_key(key, result);
            }
            Ok(TaskResult::PodcastIndexChecked(result)) => {
                self.toast = match result {
                    Ok((true, _)) => "Podcast Index: the key and secret work".into(),
                    Ok((false, why)) => format!("saved, not verified: {why}"),
                    Err(why) => why,
                };
                self.screen = Screen::Settings;
            }
            Ok(TaskResult::ZuneChecked(result)) => {
                self.toast = match result {
                    Ok(summary) => summary,
                    Err(why) => format!("Zune: {why}"),
                };
                self.screen = Screen::Settings;
            }
            Ok(TaskResult::PodcastsReady(trouble)) => {
                self.open_podcasts();
                if let (Some(why), Some(screen)) = (trouble, self.podcasts.as_mut()) {
                    screen.note = Err(format!("searching Apple only: {why}"));
                }
            }
            Ok(TaskResult::AccountsSaved(result, done)) => {
                self.screen = Screen::Settings;
                self.finish_accounts(result, done);
            }
            Ok(TaskResult::SecretsMoved(to, result)) => {
                self.screen = Screen::Settings;
                self.finish_move(to, result);
            }
            Ok(TaskResult::Updated(version, result)) => {
                self.screen = Screen::Settings;
                self.finish_update(version, result);
            }
            Ok(TaskResult::OldCopyArchived(result)) => {
                self.screen = Screen::Settings;
                self.toast = match result {
                    Ok(()) => "the item is in 1Password's archive".into(),
                    Err(why) => format!("the item is still in 1Password: {why}"),
                };
            }
            Ok(TaskResult::LibraryCounted(songs, all)) => {
                self.toast = match (songs, all) {
                    (0, true) => "saved, but there are no songs in that folder".into(),
                    (n, true) => format!("saved: {n} song(s) found"),
                    (n, false) => format!("saved: more than {n} song(s) found"),
                };
                self.screen = Screen::Settings;
            }
            Ok(TaskResult::FolderPicked(picked)) => match picked {
                Ok(Some(folder)) => self.try_first_folder(&folder),
                Ok(None) => {}
                Err(why) => self.toast = why,
            },
            Ok(TaskResult::FirstFolder(folder, found)) => self.finish_first_folder(folder, found),
            Err(_) => self.toast = "background task failed".into(),
        }
    }

    /// At launch: asks for the library folder if there is none, else scans.
    fn start(&mut self) {
        let settings = &self.config.settings;
        if settings.problem.is_empty() && self.config.source_dir().is_empty() {
            self.usual_folder =
                crate::welcome::usual_folder().map(|p| p.to_string_lossy().into_owned());
            self.screen = Screen::Welcome;
        } else {
            self.rescan();
        }
    }

    fn handle_welcome(&mut self, code: KeyCode) {
        let rows = welcome_rows(self);
        let last = rows.len() - 1;
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.welcome_idx = self.welcome_idx.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.welcome_idx = (self.welcome_idx + 1).min(last)
            }
            KeyCode::Enter => {
                self.toast.clear();
                match rows[self.welcome_idx.min(last)].0 {
                    "usual" => {
                        if let Some(folder) = self.usual_folder.clone() {
                            self.try_first_folder(&folder);
                        }
                    }
                    "pick" => self.spawn("Choosing the music folder", |p| {
                        p("Waiting for the folder window...", 0, 0);
                        TaskResult::FolderPicked(crate::welcome::pick_folder())
                    }),
                    "type" => self.prompt(WELCOME_PROMPT, "first_dir"),
                    _ => self.skip_welcome(),
                }
            }
            KeyCode::Esc => self.skip_welcome(),
            KeyCode::Char('q') => self.should_quit = true,
            // a folder dragged into the window arrives as typed text
            KeyCode::Char(c @ ('/' | '\\' | '~' | '"' | '\'')) => {
                self.toast.clear();
                self.prompt(WELCOME_PROMPT, "first_dir");
                self.prompt_insert(c);
            }
            _ => {}
        }
    }

    fn skip_welcome(&mut self) {
        self.screen = Screen::Dashboard;
        self.toast = "no music folder yet: set Music folder in Settings (s)".into();
        self.rescan();
    }

    /// Looks into a folder before it becomes the library.
    fn try_first_folder(&mut self, typed: &str) {
        let players = [self.config.internal_drive(), self.config.sd_drive()];
        let folder = match walkman::check_folder(typed, &players) {
            Ok((folder, true)) => folder,
            Ok((_, false)) => {
                self.toast = "that folder is not connected now".into();
                return;
            }
            Err(why) => {
                self.toast = why;
                return;
            }
        };
        self.spawn("Checking the music folder", move |p| {
            p("Counting songs...", 0, 0);
            let time = Duration::from_secs(5);
            let (songs, all) = storage::count_audio(&folder, 100_000, time);
            let found = if songs == 0 && all {
                Err("there are no songs in that folder: choose another".into())
            } else if sync::resolve_source_folders(&folder).is_empty() {
                Err("its songs are not in folders: choose one with a folder for each artist".into())
            } else {
                Ok((songs, all))
            };
            TaskResult::FirstFolder(folder, found)
        });
    }

    fn finish_first_folder(&mut self, folder: String, found: Result<(usize, bool), String>) {
        let (songs, all) = match found {
            Ok(found) => found,
            Err(why) => {
                self.toast = why;
                return;
            }
        };
        self.config.settings.source_dir = folder;
        if !self.save_settings() {
            self.config.settings.source_dir.clear();
            return;
        }
        let more = if all { "" } else { "more than " };
        self.toast = format!("{more}{songs} song(s) found");
        self.screen = Screen::Dashboard;
        self.do_index_library(false);
    }

    fn apply_scan(&mut self, config: AppConfig, report: ScanReport) {
        self.config = config;
        self.set_report(Some(report));
        self.refresh_podcast_note();
        self.rebuild_preview();
        self.refresh_scrobble_cache();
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

    fn refresh_scrobble_cache(&mut self) {
        let files = sync::list_scrobble_files(&self.config);
        self.scrobble_pending = files.iter().map(|f| f.pending).sum();
        self.scrobble_note = if files.is_empty() {
            sync::missing_scrobble_message(&self.config).into()
        } else {
            format!(
                "{} log(s) · {} play(s) to upload",
                files.len(),
                self.scrobble_pending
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
            TaskResult::Scan { config, report }
        });
    }

    fn dispatch(&mut self, action: &str) {
        crate::trace::mark(&format!("action {action}"));
        if !action_enabled(&self.config, action) {
            self.toast = if action == "eject" && self.config.is_zune() {
                "nothing to eject — unplug the Zune when no task is running".into()
            } else if action == "eject" {
                "nothing to eject — players over ADB/MTP can just be unplugged".into()
            } else if self.config.is_zune() {
                crate::zune::NOT_YET.into()
            } else {
                "not available on this Walkman".into()
            };
            return;
        }
        match action {
            "quit" => self.should_quit = true,
            "sync" => self.do_sync(),
            "plan" => self.do_plan(),
            "choose" => self.open_picker(),
            "podcasts" => self.open_podcasts(),
            "refresh" => self.refresh_plan(),
            "playlists" => self.do_playlists(),
            "likes" => self.start_likes_refresh(),
            "scrobbles" => self.do_scrobbles(),
            "audiomuse" => self.do_audiomuse(),
            "cleanup" => self.do_cleanup(),
            "index_library" => self.do_index_library(false),
            "index_library_full" => self.do_index_library(true),
            "index_walkman" => self.do_index_walkman(),
            "ipod_db" => self.look_then(|app, _| app.ask_ipod_db()),
            "eject" => self.do_eject(),
            "settings" => self.open_settings(),
            "devices" => self.open_devices(),
            "accounts" => {
                self.page.go_to("lb_token");
                self.open_settings();
            }
            _ => self.toast = format!("not implemented: {action}"),
        }
    }

    fn ensure_likes(&mut self) {
        if self.likes.is_none() {
            self.likes = Some(likes::Session::new());
        }
    }

    fn refresh_likes(&mut self) {
        self.start_likes_refresh();
    }

    fn start_likes_refresh(&mut self) {
        if self.busy {
            return;
        }
        let mut session = self.likes.take().unwrap_or_default();
        self.spawn("Loading likes", move |p| {
            let mut status = |msg: &str| p(msg, 0, 0);
            let plan = session.refresh(&mut status);
            TaskResult::LikesReady { session, plan }
        });
    }

    fn start_likes_apply(&mut self, dry_run: bool) {
        if self.busy {
            return;
        }
        let mut session = self.likes.take().unwrap_or_default();
        let config = self.config.clone();
        let progress = Arc::clone(&self.progress);
        let title = if dry_run {
            "Likes dry run"
        } else {
            "Applying likes"
        };
        self.spawn(title, move |p| {
            let mut status = |msg: &str| p(msg, 0, 0);
            if session.plan.is_none() {
                session.refresh(&mut status);
            }
            if let Some(plan) = &session.plan {
                status("Finding album covers");
                let covers = liked_covers(&config.source_dir(), plan);
                progress.lock().unwrap().covers = Arc::new(covers);
            }
            let result = session.apply(dry_run, &mut status);
            let mut logs = result.logs;
            // iPod: write the new ratings to the iTunesDB, and with liked songs
            // always on copy the liked tracks it lacks
            if !dry_run && config.is_ipod() {
                logs.extend(sync::sync_playlist_tracks(&config, p).logs);
            }
            let mut status = |msg: &str| p(msg, 0, 0);
            let plan = session.refresh(&mut status);
            if !result.listenbrainz_failed.is_empty() {
                logs.push(format!(
                    "{} ListenBrainz call(s) failed",
                    result.listenbrainz_failed.len()
                ));
            }
            TaskResult::LikesLogs {
                session,
                plan,
                title: if dry_run {
                    "Likes dry run".into()
                } else {
                    "Likes".into()
                },
                logs,
            }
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

    fn apply_dest_report(&mut self, config: AppConfig, report: ScanReport) {
        self.config = config;
        self.set_report(Some(report));
        self.rebuild_preview();
    }

    /// Replace the scan report. Builds the copy jobs once, for both the job
    /// count and the dashboard's plan diff, and drops anything cached from
    /// the old report.
    fn set_report(&mut self, report: Option<ScanReport>) {
        self.report_gen = self.report_gen.wrapping_add(1);
        let mut cache = None;
        self.copy_jobs = 0;
        if let Some(report) = &report {
            if let Some(plan) = &report.plan {
                let jobs = sync::build_copy_jobs(&self.config, plan, &report.device_scans);
                self.copy_jobs = jobs.len();
                let diff = sync::plan_diff_from_jobs(&self.config, report, &jobs);
                cache = Some((self.diff_key(), Arc::new(diff)));
            }
        }
        *self.diff_cache.lock().unwrap() = cache;
        self.report = report;
    }

    fn diff_key(&self) -> DiffKey {
        DiffKey {
            report_gen: self.report_gen,
            places: Places::of(&self.config),
            keep_existing: self.config.keep_existing(),
        }
    }

    /// The plan diff for the current report and config, rebuilt only when
    /// either changed since it was last computed.
    fn plan_diff(&self) -> Option<Arc<sync::PlanDiff>> {
        let report = self.report.as_ref()?;
        let key = self.diff_key();
        let mut cache = self.diff_cache.lock().unwrap();
        if let Some((k, diff)) = cache.as_ref() {
            if *k == key {
                return Some(Arc::clone(diff));
            }
        }
        crate::trace::mark("tui.plan_diff_cache_miss");
        let diff = Arc::new(sync::plan_diff(&self.config, report));
        *cache = Some((key, Arc::clone(&diff)));
        Some(diff)
    }

    fn preview_page(&self) -> Option<PreviewPage> {
        let report = self.report.as_ref()?;
        let diff = self.plan_diff()?;
        let no_why = HashMap::new();
        let why = report.plan.as_ref().map(|p| &p.why).unwrap_or(&no_why);
        let mut page = preview_from(&diff, why, &self.config.selection());
        page.groups
            .extend(self.podcast_note.as_ref().and_then(PodcastNote::group));
        Some(page)
    }

    fn do_sync(&mut self) {
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        let mut config = self.config.clone();
        let held = self.music_held();
        self.spawn("Sync preview", move |p| {
            let _ = config.refresh_drives();
            let podcasts = crate::podcast::sync::preview(&config, held, p);
            let report = dest_scan_report(&mut config, p);
            let mut preview = sync::sync_library(&config, &report, true, p);
            preview.logs.splice(0..0, podcasts);
            if config.is_ipod() {
                preview.logs.insert(
                    0,
                    "iPod playlists (library, plus the services switched on under Settings ▸ Sync) are planned when the sync runs; tracks only new playlists add are not listed here.".into(),
                );
            }
            TaskResult::SyncPreview {
                logs: preview.logs,
                config,
                report,
            }
        });
    }

    fn do_cleanup(&mut self) {
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        let mut config = self.config.clone();
        self.spawn("Cleanup preview", move |p| {
            let report = dest_scan_report(&mut config, p);
            let preview = sync::cleanup_stale(&config, &report, true, p);
            TaskResult::CleanupPreview {
                logs: preview.logs,
                config,
                report,
            }
        });
    }

    fn open_picker(&mut self) {
        let (held, budget) = crate::picker::Picker::inputs(&self.config, self.report.as_ref());
        let config = self.config.clone();
        self.spawn("Loading library", move |progress| {
            progress("Reading the library index", 0, 0);
            TaskResult::Picker(Box::new(crate::picker::Picker::load(
                &config, &held, budget,
            )))
        });
    }

    fn handle_picker(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            self.screen = Screen::Dashboard;
            return;
        };
        match picker.key(key) {
            crate::picker::Outcome::Stay => {}
            crate::picker::Outcome::Save { leave } => {
                picker.sel.normalize();
                let sel = picker.sel.clone();
                let summary = sel.summary();
                self.config.settings.active_profile_mut().selection = sel;
                match self.config.persist() {
                    Ok(_) => {
                        picker.mark_saved();
                        self.toast = format!("music on this player: {summary}");
                        if leave {
                            self.picker = None;
                            self.screen = Screen::Dashboard;
                        }
                        // the preview and This sync follow the new choice
                        self.replan();
                    }
                    Err(e) => self.toast = format!("could not save sync.json: {e}"),
                }
            }
            crate::picker::Outcome::Leave => {
                self.picker = None;
                self.screen = Screen::Dashboard;
            }
            crate::picker::Outcome::PullPlaylists => {
                let config = self.config.clone();
                self.spawn("Pulling playlists", move |progress| {
                    let mut status = |msg: &str| progress(msg, 0, 0);
                    let notes = crate::playlists::refresh_remote(&config, &mut status);
                    let cache = crate::playlists::RemoteCache::load_matched(&config.source_dir());
                    TaskResult::PickerPlaylists { notes, cache }
                });
            }
        }
    }

    /// Bytes of music on the player when last scanned.
    fn music_held(&self) -> u64 {
        self.report
            .as_ref()
            .and_then(|r| r.device_scans.get(&self.config.dest_drive()))
            .map_or(0, |s| s.total_size())
    }

    fn podcast_player(&self) -> crate::podcast::screen::Player {
        let report = self.report.as_ref();
        let music = report
            .and_then(|r| r.plan.as_ref())
            .map_or(0, source_planned_bytes);
        let budget = self.config.dest_budget_bytes(self.music_held());
        let space = crate::podcast::sync::space(&self.config, budget);
        crate::podcast::screen::Player::of(&self.config, space, music)
    }

    fn open_podcasts(&mut self) {
        // its searches use the Podcast Index key, which may be in a store that
        // has not been opened yet; without it they use Apple's directory only
        let creds = &self.config.credentials;
        let fields = ["podcastindex_key", "podcastindex_secret"];
        if fields.iter().all(|f| creds.has(f))
            && creds.podcastindex().is_none()
            && secrets::state(&creds.place).is_none()
        {
            let creds = creds.clone();
            self.spawn("Opening podcasts", move |_| {
                TaskResult::PodcastsReady(creds.secret(fields[0]).err())
            });
            return;
        }
        match crate::podcast::screen::PodcastScreen::open(self.podcast_player()) {
            Ok(screen) => {
                self.toast.clear();
                self.podcasts = Some(Box::new(screen));
                self.screen = Screen::Podcasts;
            }
            Err(e) => self.toast = format!("could not open your podcasts: {e}"),
        }
    }

    fn handle_podcasts(&mut self, key: KeyEvent) {
        match self.podcasts.as_mut() {
            Some(screen) => {
                let outcome = screen.key(key);
                self.podcast_outcome(outcome);
            }
            None => self.screen = Screen::Dashboard,
        }
    }

    /// What the Podcasts screen's feed checks and searches have done.
    fn poll_podcasts(&mut self) {
        if let Some(screen) = self.podcasts.as_mut() {
            let outcome = screen.poll();
            self.podcast_outcome(outcome);
        }
    }

    fn podcast_outcome(&mut self, outcome: crate::podcast::screen::Outcome) {
        use crate::podcast::screen::Outcome;
        let leave = match outcome {
            Outcome::Stay => false,
            Outcome::Leave => true,
            Outcome::Save { rules, leave } => {
                self.config.settings.active_profile_mut().podcasts = rules.clone();
                let saved = self.config.persist();
                if let Some(screen) = self.podcasts.as_mut() {
                    match &saved {
                        Ok(_) => screen.saved(rules),
                        Err(e) => screen.note = Err(format!("could not save sync.json: {e}")),
                    }
                }
                leave && saved.is_ok()
            }
        };
        if leave {
            self.podcasts = None;
            self.screen = Screen::Dashboard;
            self.refresh_podcast_note();
            self.rebuild_preview();
        }
    }

    /// Reads this player's podcasts again for the dashboard and the Preview.
    fn refresh_podcast_note(&mut self) {
        use crate::podcast::{screen::PodcastScreen, store::Store};
        self.podcast_note = None;
        if !action_enabled(&self.config, "podcasts") {
            return;
        }
        let followed = Store::load().is_ok_and(|s| !s.podcasts.is_empty());
        if followed {
            self.podcast_note = PodcastScreen::open(self.podcast_player())
                .ok()
                .map(|s| PodcastNote::of(&s));
        }
    }

    /// A new plan for a changed choice of music. Only the selection changed,
    /// so the library and player are read from the catalog, not walked again
    /// (a library walk is tens of seconds on a large or network library).
    /// Sync still walks both before it copies.
    fn replan(&mut self) {
        self.plan_shown = true;
        let config = self.config.clone();
        self.spawn("Updating plan", move |p| {
            let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
            TaskResult::Scan { config, report }
        });
    }

    /// `r`: walk the library and player again, then plan.
    fn refresh_plan(&mut self) {
        self.plan_shown = true;
        let mut config = self.config.clone();
        self.spawn("Refreshing plan", move |p| {
            let report = dest_scan_report(&mut config, p);
            TaskResult::Scan { config, report }
        });
    }

    fn do_plan(&mut self) {
        self.plan_shown = true;
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        self.preview = self.preview_page();
        self.scroll = 0;
        self.screen = Screen::Preview;
    }

    fn rebuild_preview(&mut self) {
        if self.preview.is_some() && self.report.is_some() {
            self.preview = self.preview_page();
        }
    }

    fn handle_preview(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Char('1') => self.dispatch("sync"),
            KeyCode::Char('r') => self.refresh_plan(),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter | KeyCode::Backspace => {
                self.preview = None;
                self.screen = Screen::Dashboard;
            }
            _ => {}
        }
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
                rows.push(format!("{name}  {} tracks", tracks.len()));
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

    /// Looks for players, then goes on with `then` on the screen shown now.
    /// Looking can take seconds, so a task does it.
    fn look_then(&mut self, then: fn(&mut App, bool)) {
        let mut config = self.config.clone();
        self.spawn("Looking for players", move |p| {
            p("Detecting Walkmans and iPods...", 0, 0);
            let _look = walkman::OneLook::start();
            let changed = config.refresh_drives();
            let source = config.source_dir();
            TaskResult::Looked {
                drives: DriveView::read(&config, source, &DriveView::default()),
                config,
                changed,
                then,
            }
        });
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

    fn do_eject(&mut self) {
        if self.busy {
            self.toast = "wait for the current task to finish before ejecting".into();
            return;
        }
        self.look_then(|app, _| app.ask_eject());
    }

    fn ask_eject(&mut self) {
        let volumes = match eject::player_volumes(&self.config) {
            Ok(volumes) => volumes,
            Err(why) => {
                self.toast = why;
                return;
            }
        };
        let name = self.config.device_name();
        let mut rows = vec![format!("Player: {name}"), String::new()];
        rows.extend(
            volumes
                .iter()
                .map(|v| format!("  {:<8}  {}", v.label, v.root)),
        );
        rows.push(String::new());
        rows.push("Unmounts every volume above so the player can be unplugged safely.".into());
        self.show_text("Eject the player", rows);
        self.ask(&format!("Eject {name} now?"), ConfirmAction::Eject);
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

    fn finish_confirm(&mut self) {
        match self.confirm_action {
            ConfirmAction::Sync | ConfirmAction::SyncLarge => {
                let mut config = self.config.clone();
                // an iPod's likes (5-star ratings) ride along in the same iTunesDB write
                self.likes = None;
                self.likes_plan = None;
                let progress = Arc::clone(&self.progress);
                let confirmed = Arc::clone(&self.confirmed);
                let held = self.music_held();
                self.spawn("Syncing", move |p| {
                    // iPod playlists first (library, plus Navidrome / AudioMuse when
                    // switched on in Settings), so their tracks join the plan
                    let _ = config.refresh_drives();
                    let stop = sync::library_problem(&config).or_else(|| config.target_refusal());
                    if let Some(why) = stop {
                        return TaskResult::Logs {
                            title: "Sync stopped".into(),
                            logs: vec![why, "Nothing was changed.".into()],
                            rescan: true,
                        };
                    }
                    let navidrome_logs = {
                        let mut status = |msg: &str| p(msg, 0, 0);
                        crate::playlists::sync_step(&config, &mut status)
                    };
                    // episodes first: the music is planned around their size
                    let mut podcast_logs = Vec::new();
                    crate::podcast::sync::prepare(&config, held, &mut podcast_logs, p);
                    let report = dest_scan_report(&mut config, p);
                    let extra = sync::unconfirmed_removals(&report, &confirmed);
                    if !extra.is_empty() {
                        let mut logs = removals_changed(&extra);
                        logs.extend(navidrome_logs);
                        logs.extend(podcast_logs);
                        logs.extend(sync::sync_library(&config, &report, true, p).logs);
                        return TaskResult::SyncPreview {
                            logs,
                            config,
                            report,
                        };
                    }
                    if let Some(plan) = &report.plan {
                        let jobs = sync::build_copy_jobs(&config, plan, &report.device_scans);
                        progress.lock().unwrap().copy_plan =
                            Arc::new(rain::CopyPlan::from_jobs(&jobs));
                    }
                    let sync_likes = config.settings.sync_steps.likes;
                    let mut likes_step = |result: &mut sync::SyncResult| {
                        if !sync_likes {
                            result.log("Likes: switched off in Settings");
                            return;
                        }
                        let mut session = likes::Session::new();
                        session.refresh(&mut |_| {});
                        let applied = session.apply(false, &mut |_| {});
                        result.log("Likes:");
                        for line in applied.logs {
                            result.log(format!("  {line}"));
                        }
                    };
                    let result =
                        sync::sync_library_with(&config, &report, false, &mut likes_step, p);
                    let mut logs = navidrome_logs;
                    logs.extend(podcast_logs);
                    logs.extend(result.logs);
                    TaskResult::Logs {
                        title: "Sync complete".into(),
                        logs,
                        rescan: true,
                    }
                });
            }
            ConfirmAction::Cleanup => {
                let mut config = self.config.clone();
                let confirmed = Arc::clone(&self.confirmed);
                self.spawn("Cleanup", move |p| {
                    let report = dest_scan_report(&mut config, p);
                    let extra = sync::unconfirmed_removals(&report, &confirmed);
                    if !extra.is_empty() {
                        let mut logs = removals_changed(&extra);
                        logs.extend(sync::cleanup_stale(&config, &report, true, p).logs);
                        return TaskResult::CleanupPreview {
                            logs,
                            config,
                            report,
                        };
                    }
                    let result = sync::cleanup_stale(&config, &report, false, p);
                    TaskResult::Logs {
                        title: "Cleanup complete".into(),
                        logs: result.logs,
                        rescan: true,
                    }
                });
            }
            ConfirmAction::Scrobbles => {
                let config = self.config.clone();
                self.spawn("Uploading scrobbles", move |p| {
                    p("Uploading to ListenBrainz...", 0, 0);
                    let result = likes::upload_scrobbles(&config, false);
                    TaskResult::Logs {
                        title: "Scrobble upload complete".into(),
                        logs: result.logs,
                        rescan: false,
                    }
                });
            }
            ConfirmAction::AudioMuse => {
                let config = self.config.clone();
                self.spawn("Writing AudioMuse", move |p| {
                    p("Writing mixes and scores...", 0, 0);
                    let mut status = |msg: &str| p(msg, 0, 0);
                    let preview = audiomuse::prepare(&config, &mut status);
                    let result = audiomuse::commit(&preview, false);
                    let mut logs = audiomuse::preview_rows(&result);
                    // iPod: copy the mixes' missing tracks and list the mixes in the iTunesDB
                    let ipod = result.ipod && result.written;
                    if ipod {
                        logs.extend(sync::sync_playlist_tracks(&config, p).logs);
                    }
                    TaskResult::Logs {
                        title: "AudioMuse complete".into(),
                        logs,
                        rescan: ipod,
                    }
                });
            }
            ConfirmAction::PullPlaylists => {
                if !self.config.is_ipod() {
                    // a Walkman: AudioMuse's own preview and confirm
                    self.do_audiomuse();
                    return;
                }
                let mut config = self.config.clone();
                self.spawn("Pulling playlists", move |p| {
                    let _ = config.refresh_drives();
                    let mut status = |msg: &str| p(msg, 0, 0);
                    TaskResult::PlaylistsPulled(crate::playlists::pull_ipod(&config, &mut status))
                });
            }
            ConfirmAction::ApplyPlaylists => {
                let Some(plan) = self.pending_playlists.take() else {
                    self.screen = self.overlay_back();
                    self.confirm_action = ConfirmAction::None;
                    return;
                };
                let mut config = self.config.clone();
                self.spawn("Writing playlists", move |p| {
                    let _ = config.refresh_drives();
                    let mut logs = Vec::new();
                    let done = match config.target_refusal() {
                        Some(why) => Err(why),
                        None => match config.refusal_for(&plan.root.join(&plan.dir).to_string_lossy()) {
                            Some(why) => Err(why),
                            None => crate::playlists::apply(&plan),
                        },
                    };
                    let written = match done {
                        Ok((written, removed)) => {
                            logs.push(format!(
                                "{written} playlist file(s) written, {} unchanged, {removed} removed",
                                plan.write.len() - written
                            ));
                            true
                        }
                        Err(e) => {
                            logs.push(e);
                            false
                        }
                    };
                    // copy the playlists' missing tracks and list them in the iTunesDB
                    if written {
                        logs.extend(sync::sync_playlist_tracks(&config, p).logs);
                    }
                    TaskResult::Logs {
                        title: "Playlists updated".into(),
                        logs,
                        rescan: written,
                    }
                });
            }
            ConfirmAction::LikesApply => self.start_likes_apply(false),
            ConfirmAction::IpodDb => {
                let mut config = self.config.clone();
                self.spawn("Rebuilding iTunesDB", move |p| {
                    let _ = config.refresh_drives();
                    let result = sync::rebuild_ipod_database(&config, p);
                    TaskResult::Logs {
                        title: if result.failed == 0 {
                            "iTunesDB rebuilt".into()
                        } else {
                            "iTunesDB not rebuilt".into()
                        },
                        logs: result.logs,
                        rescan: false,
                    }
                });
            }
            ConfirmAction::DeleteOldCredentials => {
                self.toast = match crate::credentials::delete_old_file() {
                    Ok(()) => "old credentials file deleted".into(),
                    Err(e) => format!("could not delete it: {e}"),
                };
                self.screen = self.overlay_back();
            }
            ConfirmAction::InstallUpdate => {
                self.screen = self.overlay_back();
                self.install_update();
            }
            ConfirmAction::Restart => {
                self.screen = self.overlay_back();
                self.restart = true;
                self.should_quit = true;
            }
            ConfirmAction::MoveSecrets => {
                self.screen = self.overlay_back();
                let answer = std::mem::take(&mut self.move_to);
                self.move_secrets(&answer);
            }
            ConfirmAction::ArchiveOldCopy => {
                self.screen = self.overlay_back();
                if let Some(old) = self.old_copy.take() {
                    self.spawn("Archiving the old copy", move |p| {
                        p("Asking 1Password...", 0, 0);
                        let done = secrets::discard(&old).map_err(|t| t.to_string());
                        TaskResult::OldCopyArchived(done)
                    });
                }
            }
            ConfirmAction::CopySelection => {
                self.screen = self.overlay_back();
                self.copy_selection();
            }
            ConfirmAction::Eject => {
                if self.busy {
                    self.toast = "wait for the current task to finish before ejecting".into();
                    self.screen = self.overlay_back();
                } else {
                    match eject::player_volumes(&self.config) {
                        Err(why) => {
                            self.toast = why;
                            self.screen = self.overlay_back();
                        }
                        Ok(volumes) => {
                            let mut config = self.config.clone();
                            let name = config.device_name();
                            self.spawn("Ejecting", move |p| {
                                let result = eject::eject_volumes(&volumes, p);
                                if !result.ok {
                                    return TaskResult::Logs {
                                        title: "Eject failed".into(),
                                        logs: result.logs,
                                        rescan: false,
                                    };
                                }
                                // rescan so the dashboard shows it disconnected, then
                                // list the players still plugged in to choose from
                                p("Looking for players...", 0, 0);
                                let _ = config.refresh_drives();
                                let devices = config.detect_devices();
                                let report =
                                    sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
                                TaskResult::Ejected {
                                    name,
                                    config,
                                    report,
                                    devices,
                                }
                            });
                        }
                    }
                }
            }
            ConfirmAction::None => self.screen = self.overlay_back(),
        }
        self.confirm_action = ConfirmAction::None;
    }

    fn apply_prompt(&mut self) {
        let kind = self.prompt_kind.clone();
        let answer = self.prompt_buf.trim().to_string();
        let back = self.overlay_back();
        if kind == "op_vault" {
            self.screen = back;
            self.ask_to_move(format!("1password {answer}"));
            return;
        }
        // an empty list of albums is one to save
        if answer.is_empty() && kind != "excluded" {
            self.screen = back;
            return;
        }
        match kind.as_str() {
            "first_dir" => {
                self.screen = back;
                self.try_first_folder(&answer);
                return;
            }
            "source_dir" | "playlist_dir" => {
                self.screen = back;
                self.set_folder(&kind, &answer);
                return;
            }
            "name" => self.config.set_device_name(&answer),
            "dest" => {
                let v = answer.to_ascii_lowercase();
                if !matches!(v.as_str(), "internal" | "sd" | "auto") {
                    self.toast = "use internal, sd, or auto".into();
                    self.screen = Screen::Settings;
                    return;
                }
                self.config.set_dest(&v);
            }
            "kind" => {
                let Some(v) = walkman::canonical_device_kind(&answer) else {
                    self.toast = "use cinder, android-walkman, stock, ipod, zune, or an iPod firmware (rockwheel, rockbox, repriseos, ipod-stock)".into();
                    self.screen = Screen::Settings;
                    return;
                };
                self.config.set_device_kind(v);
                if let Some(fw) = walkman::canonical_ipod_firmware(&answer) {
                    self.config.settings.active_profile_mut().ipod_firmware = fw.to_string();
                }
            }
            "ipod_firmware" => {
                if !self.config.is_ipod() {
                    self.toast = "only an iPod has a firmware sub-type".into();
                    self.screen = Screen::Settings;
                    return;
                }
                let v = answer.trim().to_ascii_lowercase();
                let saved = match crate::ipod::Firmware::parse_setting(&v) {
                    Some(fw) => fw.name().to_string(),
                    None if v == "auto" => String::new(),
                    None => {
                        self.toast = format!("use {}", crate::ipod::tags::FIRMWARE_CHOICES);
                        self.screen = Screen::Settings;
                        return;
                    }
                };
                self.config.settings.active_profile_mut().ipod_firmware = saved;
            }
            "internal" | "sd" => {
                let refusal = self.config.guard().refusal(&answer);
                if let Some(why) = refusal.as_ref().filter(|r| r.is_final()) {
                    self.toast = format!("not saved: {why}");
                    self.screen = back;
                    return;
                }
                if kind == "sd" {
                    self.config.set_sd_drive(&answer);
                } else {
                    self.config.set_internal_drive(&answer);
                }
                if let Some(why) = refusal {
                    self.toast = format!("saved, but: {why}");
                }
            }
            "internal_max" => {
                if let Ok(n) = answer.parse() {
                    self.config.set_internal_max_gb(n);
                }
            }
            "sd_max" => {
                if let Ok(n) = answer.parse() {
                    self.config.set_sd_max_gb(n);
                }
            }
            "zune_ffmpeg" => {
                let v = if answer.trim() == "-" {
                    String::new()
                } else {
                    answer.trim().to_string()
                };
                self.config.settings.zune_ffmpeg = v;
                self.toast = crate::zune::convert::status(&self.config.settings.zune_ffmpeg);
            }
            "zune_keys" => {
                let v = if answer.trim() == "-" {
                    String::new()
                } else {
                    answer.trim().to_string()
                };
                self.config.settings.zune_key_file = v;
                self.toast = crate::zune::keys::status(&self.config.settings.zune_key_file);
            }
            "workers" => {
                if let Ok(n) = answer.parse::<u32>() {
                    self.config.settings.copy_workers = n.max(1);
                }
            }
            "podcast_max" => match answer.parse::<f64>() {
                Ok(n) if n.is_finite() && n >= 0.0 => {
                    self.config.settings.active_profile_mut().podcasts.max_gb = n;
                    self.refresh_podcast_note();
                    self.rebuild_preview();
                }
                _ => {
                    self.toast = "use a number of GB, or 0 for no limit".into();
                    self.screen = back;
                    return;
                }
            },
            "excluded" => self.config.settings.excluded_albums = answer,
            "lb_token" => {
                if self.busy {
                    return;
                }
                if answer == CLEAR || is_reference(&answer) {
                    self.screen = back;
                    let (value, done) = if answer == CLEAR {
                        ("", "ListenBrainz token cleared")
                    } else {
                        (answer.as_str(), "saved — ⏎ on ListenBrainz user checks it")
                    };
                    self.save_accounts(
                        &[("listenbrainz_token", value), ("listenbrainz_user", "")],
                        done.into(),
                    );
                    return;
                }
                self.check_token(answer);
                return;
            }
            "nd_key" => {
                if self.busy {
                    return;
                }
                if answer == CLEAR || is_reference(&answer) {
                    self.screen = back;
                    let (value, done) = if answer == CLEAR {
                        ("", "Navidrome API key cleared")
                    } else {
                        (answer.as_str(), "saved")
                    };
                    self.save_accounts(&[("navidrome_api_key", value)], done.into());
                    return;
                }
                self.check_navidrome_key(answer);
                return;
            }
            "pi_key" | "pi_secret" => {
                if self.busy {
                    return;
                }
                let value = if answer == CLEAR { "" } else { answer.as_str() };
                self.screen = back;
                let done = if value.is_empty() { "cleared" } else { "saved" };
                self.save_accounts(&[(credential_field(&kind), value)], done.into());
                // in another store it is still being saved
                if self.busy || value.is_empty() || self.toast != done {
                    return;
                }
                let creds = &self.config.credentials;
                self.toast = match creds.podcastindex() {
                    Some((key, secret)) => {
                        self.spawn("Checking Podcast Index", move |p| {
                            p("Contacting Podcast Index...", 0, 0);
                            TaskResult::PodcastIndexChecked(crate::podcast::search::check_index(
                                key, secret,
                            ))
                        });
                        return;
                    }
                    None if !creds.has("podcastindex_key") => {
                        "saved — it needs the Podcast Index key too".into()
                    }
                    None => "saved — it needs the Podcast Index secret too".into(),
                };
                return;
            }
            "lb_url" | "am_url" | "am_token" | "nd_url" | "nd_user" | "nd_password"
            | "fanart_key" => {
                let field = credential_field(&kind);
                let value = if answer == CLEAR { "" } else { answer.as_str() };
                let done = if value.is_empty() { "cleared" } else { "saved" };
                self.screen = back;
                self.save_accounts(&[(field, value)], done.into());
                return;
            }
            _ => {}
        }
        if self.save_settings() && self.toast.is_empty() {
            self.toast = "saved".into();
        }
        self.screen = back;
    }

    /// Writes `sync.json`. False (with a toast) when that fails.
    fn save_settings(&mut self) -> bool {
        match self.config.persist() {
            Ok(()) => true,
            Err(e) => {
                self.toast = format!("could not save sync.json: {e}");
                false
            }
        }
    }

    /// Saves the library or playlist folder once it is one that can be used,
    /// then counts the library's songs, so a wrong folder shows at once.
    fn set_folder(&mut self, kind: &str, typed: &str) {
        if self.busy {
            self.toast = "wait for the current task to finish".into();
            return;
        }
        let players = [self.config.internal_drive(), self.config.sd_drive()];
        let (path, there) = match walkman::check_folder(typed, &players) {
            Ok(found) => found,
            Err(why) => {
                self.toast = format!("not saved: {why}");
                return;
            }
        };
        let settings = &mut self.config.settings;
        let field = if kind == "source_dir" {
            &mut settings.source_dir
        } else {
            &mut settings.playlist_dir
        };
        let before = std::mem::replace(field, path);
        if !self.save_settings() {
            let settings = &mut self.config.settings;
            if kind == "source_dir" {
                settings.source_dir = before;
            } else {
                settings.playlist_dir = before;
            }
            return;
        }
        if !there {
            self.toast = "saved, but not connected now".into();
        } else if kind == "source_dir" {
            let library = self.config.source_dir();
            self.spawn("Checking the library folder", move |p| {
                p("Counting songs...", 0, 0);
                let time = std::time::Duration::from_secs(5);
                let (songs, all) = storage::count_audio(&library, 10_000, time);
                TaskResult::LibraryCounted(songs, all)
            });
        } else {
            self.toast = "saved".into();
        }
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

    fn handle_dashboard(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.menu > 0 {
                    self.menu -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.menu + 1 < ACTIONS.len() {
                    self.menu += 1;
                }
            }
            KeyCode::Enter => self.dispatch(ACTIONS[self.menu].2),
            KeyCode::Char('u') if update_line(self).is_some() => {
                self.page.go_to(match self.updates.replaced {
                    Some(_) => "update_restart",
                    None => "update_install",
                });
                self.open_settings();
            }
            KeyCode::Char('r') => self.refresh_plan(),
            KeyCode::Esc | KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char(c) => {
                if let Some((_, _, action, _)) =
                    ACTIONS.iter().find(|(k, _, _, _)| *k == c.to_string())
                {
                    self.dispatch(action);
                }
            }
            _ => {}
        }
    }

    /// Opens Settings where it was left.
    fn open_settings(&mut self) {
        self.page.loaded = None;
        self.page.choosing = None;
        self.toast = self.config.settings.problem.clone();
        self.screen = Screen::Settings;
    }

    /// Reads what Settings shows, once: drawing only looks at what is here.
    fn load_settings(&mut self) {
        let over = matches!(self.screen, Screen::Prompt | Screen::Confirm);
        let shown =
            self.screen == Screen::Settings || (over && self.overlay_parent == Screen::Settings);
        if shown && !self.busy && self.page.loaded.is_none() {
            self.page.loaded = Some(loaded_settings(self));
        }
    }

    fn handle_settings(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        self.load_settings();
        let facts = self.page.loaded.as_ref().map(|l| l.facts);
        self.toast.clear();
        match self.page.key(key.code, &facts.unwrap_or_default()) {
            settings::Act::Nothing => {}
            settings::Act::Leave => self.screen = Screen::Dashboard,
            settings::Act::Change(row) => {
                self.page.loaded = None;
                self.change_setting(row);
            }
            settings::Act::Picked(row, value) => {
                self.page.loaded = None;
                self.pick_setting(row, value);
            }
        }
    }

    /// After "Find the player" in Settings.
    fn say_what_was_found(&mut self, changed: bool) {
        if self.save_settings() {
            self.say_mounts(changed);
        }
    }

    fn say_mounts(&mut self, changed: bool) {
        let (internal, sd) = (self.config.internal_drive(), self.config.sd_drive());
        self.toast = if internal.is_empty() && sd.is_empty() {
            "Walkman not found — plug it in and press Enter again".into()
        } else if !self.config.settings.notices.is_empty() {
            std::mem::take(&mut self.config.settings.notices).join(" · ")
        } else {
            let drives = self.drives.view();
            format!(
                "{}  |  {}{}",
                drives.mount(&internal),
                drives.mount(&sd),
                if changed { " (updated)" } else { "" }
            )
        };
    }

    /// ⏎ on a row of Settings.
    fn change_setting(&mut self, row: &'static settings::Row) {
        let kind = row.id;
        match kind {
            "index_library" => self.do_index_library(false),
            "index_library_full" => self.do_index_library(true),
            "index_walkman" => self.do_index_walkman(),
            "detect" => {
                self.config.settings.auto_detect_drives = true;
                self.look_then(Self::say_what_was_found);
            }
            "known" => self.open_devices(),
            "selection" => self.open_picker(),
            "podcasts" => self.dispatch("podcasts"),
            "step_likes"
            | "step_navidrome"
            | "step_audiomuse"
            | "step_lb_plays"
            | "step_artist_pictures"
            | "step_podcast_feeds" => {
                let on = toggle_sync_step(&mut self.config, kind);
                if self.save_settings() {
                    self.toast = format!("{}: {}", row.label, if on { "on" } else { "off" });
                }
            }
            "old_creds" => {
                self.ask(
                    "Delete the old credentials file? This cannot be undone.",
                    ConfirmAction::DeleteOldCredentials,
                );
                self.confirm_note = "It holds accounts that differ from the ones saved now.".into();
            }
            "update_now" => self.updates.start(update::Source::of_this_app(), true),
            "update_check" => {
                let on = !self.config.settings.update_check;
                self.config.settings.update_check = on;
                if self.save_settings() {
                    self.toast = format!("{}: {}", row.label, if on { "on" } else { "off" });
                }
            }
            "update_notes" => {
                if let Some(new) = self.updates.available() {
                    let title = format!("What's new — Media Ferry {}", new.version);
                    let rows = new.notes.lines().map(String::from).collect();
                    self.show_text(&title, rows);
                }
            }
            "update_install" => self.ask_to_update(),
            "update_restart" => self.ask_to_restart(),
            "zune_check" => self.check_zune(),
            "ipod_by_show" => self.toast = toggle_podcasts_by_show(&mut self.config),
            "same_volume" => {
                let profile = self.config.settings.active_profile_mut();
                profile.allow_same_volume = !profile.allow_same_volume;
                let on = profile.allow_same_volume;
                if self.save_settings() {
                    self.toast = format!("{}: {}", row.label, if on { "on" } else { "off" });
                }
            }
            "lb_user" => {
                if self.config.credentials.listenbrainz_ready() {
                    // the saved one, wherever it is
                    self.check_token(String::new());
                } else {
                    self.toast = "set the ListenBrainz token first".into();
                }
            }
            _ => match row.kind {
                settings::Kind::Choice => {
                    let saved = saved_choice(&self.config, kind);
                    self.page.choose(row, &saved);
                }
                settings::Kind::Text => self.prompt(row.label, kind),
                settings::Kind::Clearable => {
                    let label = format!("{} › {}   ({CLEAR} clears it)", row.group, row.label);
                    self.prompt(&label, kind);
                }
                _ => {}
            },
        }
    }

    /// After the first scan, when nothing else runs: clears up after an update
    /// that worked, and looks for the next one. Each turn of the main loop.
    fn poll_updates(&mut self) {
        if self.scanned && !self.busy {
            self.scanned = false;
            if self.updates.installed && self.updates.replaced.is_none() {
                update::tidy(&crate::paths::program_dir());
            }
            if self.config.settings.update_check && self.updates.is_due() {
                self.updates.start(update::Source::of_this_app(), false);
            }
        }
        if let Some(said) = self.updates.poll() {
            self.page.loaded = None;
            if !said.is_empty() && self.screen == Screen::Settings {
                self.toast = said;
            }
        }
    }

    fn ask_to_update(&mut self) {
        let Some(new) = self.updates.available() else {
            return;
        };
        if !self.updates.installed {
            let rows = vec![
                "This copy was not made by the install line, so it does not update itself.".into(),
                "To install the new version, quit and paste this line:".into(),
                String::new(),
                update::install_line(),
            ];
            self.show_text("Install update", rows);
            return;
        }
        let question = format!(
            "Install Media Ferry {}? It is a download of {}.",
            new.version,
            walkman::human_size(new.size)
        );
        self.ask(&question, ConfirmAction::InstallUpdate);
        let keychain = self.config.credentials.place.store == Store::Keychain;
        self.confirm_note = match keychain && cfg!(target_os = "macos") {
            true => "Your settings are kept. macOS will ask again before the new version may read your keychain.",
            false => "Your settings are kept.",
        }
        .into();
    }

    fn install_update(&mut self) {
        let Some(new) = self.updates.available().cloned() else {
            return;
        };
        let cancel = Arc::clone(&self.updates.cancel);
        cancel.store(false, Ordering::Relaxed);
        self.spawn(UPDATING, move |p| {
            let source = update::Source::of_this_app();
            let program = crate::paths::program_dir();
            let done = update::install(&source, &new, &program, &cancel, p);
            TaskResult::Updated(new.version, done)
        });
    }

    fn finish_update(&mut self, version: String, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.updates.replaced = Some(version);
                self.page.go_to("update_restart");
                self.ask_to_restart();
            }
            Err(why) if why == update::CANCELLED => self.toast = "update cancelled".into(),
            Err(why) => self.toast = format!("not updated: {why}"),
        }
    }

    fn ask_to_restart(&mut self) {
        if let Some(version) = &self.updates.replaced {
            let question = format!("Media Ferry {version} is installed. Restart now?");
            self.ask(&question, ConfirmAction::Restart);
        }
    }

    /// `value` was picked from a row's list.
    fn pick_setting(&mut self, row: &'static settings::Row, value: &str) {
        if value == saved_choice(&self.config, row.id) {
            return;
        }
        match row.id {
            "zune_lossless" => self.toast = toggle_zune_lossless(&mut self.config),
            "secret_store" if value == "1password" => self.prompt(
                "1Password vault: a name, or Vault@account (empty: the usual one)",
                "op_vault",
            ),
            "secret_store" => self.ask_to_move(value.into()),
            _ => {
                self.remember_parent();
                self.prompt_kind = row.id.into();
                self.prompt_buf = value.into();
                self.apply_prompt();
            }
        }
    }

    /// Asks before secrets are moved to `answer` (`parse_store`).
    fn ask_to_move(&mut self, answer: String) {
        let Some((to, ..)) = parse_store(&answer) else {
            self.toast = "type a vault, or Vault@account".into();
            return;
        };
        self.move_to = answer;
        self.ask(
            &format!("Move your secrets to {}?", to.name()),
            ConfirmAction::MoveSecrets,
        );
        self.confirm_note = "They are checked there before the old ones are removed.".into();
    }

    fn handle_text(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1);
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.screen = Screen::Dashboard;
            }
            _ => {}
        }
    }

    fn handle_likes(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.likes_idx = self.likes_idx.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => self.likes_idx += 1,
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Dashboard,
            KeyCode::Char('r') => self.refresh_likes(),
            KeyCode::Char('d') => self.start_likes_apply(true),
            KeyCode::Char('a') => {
                self.ask(
                    "Apply these likes everywhere (writes to ListenBrainz and the device)?",
                    ConfirmAction::LikesApply,
                );
            }
            KeyCode::Char('c') => {
                self.ensure_likes();
                if let Some(session) = self.likes.as_mut() {
                    session.config.conflict = if session.config.conflict == "liked" {
                        "latest".into()
                    } else {
                        "liked".into()
                    };
                    session.config.save();
                    self.toast = format!("conflict rule: {} wins", session.config.conflict);
                    self.refresh_likes();
                }
            }
            _ => {}
        }
    }

    fn open_devices(&mut self) {
        self.devices_idx = device_entries(&self.config, self.drives.view())
            .iter()
            .position(|e| e.active)
            .unwrap_or(0);
        self.screen = Screen::Devices;
        self.scan_devices();
    }

    fn scan_devices(&mut self) {
        let config = self.config.clone();
        self.spawn("Looking for players", move |p| {
            p("Detecting Walkmans and iPods...", 0, 0);
            TaskResult::Devices(config.detect_devices())
        });
    }

    fn handle_devices(&mut self, code: KeyCode) {
        let entries = device_entries(&self.config, self.drives.view());
        let last = entries.len().saturating_sub(1);
        match code {
            KeyCode::Left | KeyCode::Up | KeyCode::Char('h') | KeyCode::Char('k') => {
                self.devices_idx = self.devices_idx.saturating_sub(1);
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Char('l') | KeyCode::Char('j') => {
                self.devices_idx = (self.devices_idx + 1).min(last);
            }
            KeyCode::Char('r') => self.scan_devices(),
            KeyCode::Char('c') => {
                let Some(entry) = entries.get(self.devices_idx).cloned() else {
                    return;
                };
                self.offer_copy_selection(&entry);
            }
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Dashboard,
            KeyCode::Enter => {
                let Some(entry) = entries.get(self.devices_idx).cloned() else {
                    return;
                };
                self.choose_device(entry);
            }
            _ => {}
        }
    }

    /// `c` on the Devices screen: copy the highlighted player's chosen music
    /// to the active player, after a confirm.
    fn offer_copy_selection(&mut self, entry: &DeviceEntry) {
        let settings = &self.config.settings;
        let Some(active) = settings.active_profile() else {
            self.toast = "choose a player first (⏎), then copy music to it".into();
            return;
        };
        let Some(key) = entry.key.clone() else {
            self.toast = "this player is not saved yet: use it once (⏎) first".into();
            return;
        };
        if entry.active {
            self.toast = "highlight another player to copy its music to this one".into();
            return;
        }
        let Some(from) = settings.devices.get(&key) else {
            return;
        };
        if from.selection == active.selection {
            self.toast = format!("{} already has the same music chosen", active_name(active));
            return;
        }
        let question = format!(
            "Copy the music chosen for {} ({}) to {}? It replaces {} there",
            entry.name,
            from.selection.summary(),
            active_name(active),
            active.selection.summary()
        );
        self.copy_from = Some(key);
        self.ask(&question, ConfirmAction::CopySelection);
    }

    fn copy_selection(&mut self) {
        let Some(key) = self.copy_from.take() else {
            return;
        };
        let Some(summary) = copy_selection_from(&mut self.config, &key) else {
            return;
        };
        match self.config.persist() {
            Ok(_) => {
                self.toast = format!("music on this player: {summary}");
                if self.config.dest_is_connected() {
                    self.replan();
                }
            }
            Err(e) => self.toast = format!("could not save sync.json: {e}"),
        }
    }

    fn choose_device(&mut self, entry: DeviceEntry) {
        self.toast.clear();
        if let Some(device) = entry.device {
            // Return to the dashboard once the new player is scanned.
            self.screen = Screen::Dashboard;
            self.plan_shown = false;
            let mut config = self.config.clone();
            self.likes = None;
            self.likes_plan = None;
            self.spawn("Switching player", move |p| {
                p("Binding player...", 0, 0);
                config.select_device(&device);
                let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
                TaskResult::Scan { config, report }
            });
        } else if let Some(key) = entry.key {
            if self.config.select_saved(&key) {
                self.set_report(None);
                self.plan_shown = false;
                self.likes = None;
                self.likes_plan = None;
                self.toast = format!("{} selected — not connected", entry.name);
                self.screen = Screen::Dashboard;
            }
        }
    }

    /// Saves accounts, then says `done`. A secret kept in another store is
    /// saved by a task, as that store may ask the user.
    fn save_accounts(&mut self, pairs: &[(&'static str, &str)], done: String) {
        let mut creds = self.config.credentials.clone();
        let elsewhere =
            !creds.place.is_file() && pairs.iter().any(|(field, _)| Credentials::is_secret(field));
        let name = creds.place.store.name();
        let pairs: Vec<(&str, String)> = pairs.iter().map(|(f, v)| (*f, v.to_string())).collect();
        let save = move || {
            for (field, value) in &pairs {
                creds.store(field, value).map_err(|e| e.to_string())?;
            }
            Ok(creds)
        };
        if elsewhere {
            self.spawn("Saving the account", move |p| {
                p(&format!("Saving to {name}..."), 0, 0);
                TaskResult::AccountsSaved(save(), done)
            });
        } else {
            self.finish_accounts(save(), done);
        }
    }

    fn finish_accounts(&mut self, result: Result<Credentials, String>, done: String) {
        match result {
            Ok(creds) => {
                let before = &self.config.credentials;
                if before.listenbrainz_token != creds.listenbrainz_token
                    || before.listenbrainz_user != creds.listenbrainz_user
                {
                    self.token_refused = false;
                }
                self.config.credentials = creds;
                self.toast = done;
            }
            Err(err) => {
                // the first of two may have been saved
                self.config.credentials = Credentials::load();
                self.toast = format!("could not save credentials: {err}");
            }
        }
        self.reload_likes_credentials();
    }

    /// Settings ▸ Keep secrets in.
    fn move_secrets(&mut self, answer: &str) {
        let Some((to, vault, account)) = parse_store(answer) else {
            self.toast = "type file, keychain or 1password (or: 1password Vault@account)".into();
            return;
        };
        if to == self.config.credentials.place.store {
            self.toast = format!("secrets are in {} already", to.name());
            return;
        }
        self.spawn("Moving secrets", move |p| {
            p(&format!("Moving secrets to {}...", to.name()), 0, 0);
            TaskResult::SecretsMoved(to, Credentials::move_secrets(to, &vault, &account))
        });
    }

    fn finish_move(&mut self, to: Store, result: Result<Moved, String>) {
        self.config.credentials = Credentials::load();
        self.reload_likes_credentials();
        let moved = match result {
            Ok(moved) => moved,
            Err(why) => {
                self.toast = format!("nothing was moved: {why}");
                return;
            }
        };
        self.toast = match moved.count {
            0 => format!("secrets will be kept in {}", to.name()),
            n => format!("{n} secret(s) moved to {}", to.name()),
        };
        if !moved.note.is_empty() {
            self.toast = format!("{}, but {}", self.toast, moved.note);
        }
        if moved.left.is_some() {
            self.old_copy = moved.left;
            self.ask(
                "Archive the Media Ferry item in 1Password?",
                ConfirmAction::ArchiveOldCopy,
            );
            self.confirm_note = "It still holds a copy of the secrets just moved.".into();
        }
    }

    fn reload_likes_credentials(&mut self) {
        if let Some(session) = self.likes.as_mut() {
            session.reload_credentials();
        }
        self.likes_plan = None;
    }

    /// Settings ▸ Player ▸ Test the connection: the active Zune, else the first one plugged in.
    fn check_zune(&mut self) {
        let active = self.config.internal_drive();
        let path = if crate::zune::device::is_zune_path(&active) {
            Some(active)
        } else {
            crate::zune::device::first_plugged()
        };
        let Some(path) = path else {
            self.toast = "no Zune plugged in — plug it in and press Enter again".into();
            return;
        };
        let key_setting = self.config.settings.zune_key_file.clone();
        self.spawn("Checking the Zune", move |p| {
            p("Opening the Zune...", 0, 0);
            let result = crate::zune::device::check(&path, &key_setting)
                .map(|r| r.summary())
                .map_err(|e| e.to_string());
            TaskResult::ZuneChecked(result)
        });
    }

    fn check_token(&mut self, token: String) {
        let mut creds = self.config.credentials.clone();
        if !token.is_empty() {
            creds.listenbrainz_token = token.clone();
        }
        creds.listenbrainz_user.clear();
        self.spawn("Checking ListenBrainz token", move |p| {
            p("Contacting ListenBrainz...", 0, 0);
            let result = match ListenBrainz::new(&creds) {
                Some(mut lb) => lb.validate_token().map_err(|e| e.to_string()),
                None => Err("empty token".into()),
            };
            TaskResult::TokenChecked { token, result }
        });
    }

    fn check_navidrome_key(&mut self, key: String) {
        let url = self.config.credentials.navidrome_url.clone();
        if url.trim().is_empty() {
            self.toast = "set the Navidrome URL first — key not saved".into();
            return;
        }
        self.spawn("Checking Navidrome API key", move |p| {
            p("Contacting Navidrome...", 0, 0);
            let result = navidrome::check_api_key(&url, &key);
            TaskResult::NavidromeKeyChecked { key, result }
        });
    }

    fn finish_navidrome_key(&mut self, key: String, result: Result<String, navidrome::KeyProblem>) {
        use navidrome::KeyProblem;
        match result {
            Ok(user) => {
                let done = if self.config.credentials.has("navidrome_password") {
                    format!("Navidrome: key for {user} — the saved password is no longer used; - clears it")
                } else {
                    format!("Navidrome: key for {user}")
                };
                self.save_accounts(
                    &[("navidrome_api_key", &key), ("navidrome_user", &user)],
                    done,
                );
            }
            Err(KeyProblem::Rejected(err)) => self.toast = format!("{err} — not saved"),
            Err(KeyProblem::Unsupported(err)) => {
                self.toast = format!("{err} — not saved; use user + password instead")
            }
            // Offline: keep the key, it is checked again on the next pull.
            Err(KeyProblem::Unreachable(err)) => {
                self.save_accounts(
                    &[("navidrome_api_key", &key)],
                    format!("saved, not verified: {err}"),
                );
            }
        }
    }

    fn finish_token_check(&mut self, token: String, result: Result<String, String>) {
        match result {
            Ok(name) => {
                let done = format!("ListenBrainz: signed in as {name}");
                let mut pairs = vec![
                    ("listenbrainz_token", &*token),
                    ("listenbrainz_user", &name),
                ];
                pairs.retain(|(field, value)| *field != "listenbrainz_token" || !value.is_empty());
                self.save_accounts(&pairs, done);
            }
            // the saved token was checked: nothing to save
            Err(err) if token.is_empty() => {
                self.token_refused = err.contains(crate::listenbrainz::TOKEN_REJECTED);
                self.toast = err;
            }
            // The server answered and refused the token: do not keep it.
            Err(err) if err.contains(crate::listenbrainz::TOKEN_REJECTED) => {
                self.toast = format!("{err} — not saved");
            }
            // Offline or server trouble: keep the token, check again later.
            Err(err) => {
                self.save_accounts(
                    &[("listenbrainz_token", &token)],
                    format!("saved, not verified: {err}"),
                );
            }
        }
    }

    fn handle_prompt(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.screen = self.overlay_back(),
            KeyCode::Enter => self.apply_prompt(),
            KeyCode::Backspace if ctrl => {
                self.prompt_buf.clear();
                self.prompt_cursor = 0;
            }
            KeyCode::Backspace => self.prompt_backspace(),
            KeyCode::Delete => self.prompt_delete(),
            KeyCode::Left => {
                self.prompt_cursor = self.prompt_cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                let n = self.prompt_buf.chars().count();
                if self.prompt_cursor < n {
                    self.prompt_cursor += 1;
                }
            }
            KeyCode::Home => self.prompt_cursor = 0,
            KeyCode::End => self.prompt_cursor = self.prompt_buf.chars().count(),
            KeyCode::Char('u') if ctrl => {
                self.prompt_buf.clear();
                self.prompt_cursor = 0;
            }
            KeyCode::Char(c) if !c.is_control() && !ctrl => self.prompt_insert(c),
            _ => {}
        }
    }

    fn cancel_confirm(&mut self) {
        self.toast = match self.confirm_action {
            ConfirmAction::Restart => "it starts when you next open Media Ferry".into(),
            _ => "cancelled".into(),
        };
        self.confirm_action = ConfirmAction::None;
        self.confirm_buf.clear();
        self.screen = self.overlay_back();
    }

    fn submit_confirm(&mut self) {
        let answer = self.confirm_buf.trim().to_ascii_lowercase();
        if self.confirm_action == ConfirmAction::SyncLarge {
            // a large removal needs the whole word, not a stray y
            match answer.as_str() {
                "yes" => self.finish_confirm(),
                "n" | "no" | "" => self.cancel_confirm(),
                _ => {}
            }
            return;
        }
        match answer.as_str() {
            "y" | "yes" => self.finish_confirm(),
            "n" | "no" | "" => self.cancel_confirm(),
            _ => {}
        }
    }

    fn handle_confirm(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.cancel_confirm(),
            KeyCode::Enter => self.submit_confirm(),
            KeyCode::Backspace => {
                self.confirm_buf.pop();
            }
            KeyCode::Char('y') | KeyCode::Char('Y')
                if self.confirm_buf.is_empty()
                    && self.confirm_action != ConfirmAction::SyncLarge =>
            {
                self.confirm_buf = "y".into();
                self.finish_confirm();
            }
            KeyCode::Char('n') | KeyCode::Char('N') if self.confirm_buf.is_empty() => {
                self.cancel_confirm();
            }
            KeyCode::Char(c) if !c.is_control() => self.confirm_buf.push(c),
            _ => {}
        }
    }
}

fn insert_at(buf: &str, cursor: usize, c: char) -> (String, usize) {
    let mut chars: Vec<char> = buf.chars().collect();
    let i = cursor.min(chars.len());
    chars.insert(i, c);
    (chars.into_iter().collect(), i + 1)
}

fn backspace_at(buf: &str, cursor: usize) -> (String, usize) {
    if cursor == 0 {
        return (buf.to_string(), 0);
    }
    let mut chars: Vec<char> = buf.chars().collect();
    let i = cursor.min(chars.len());
    chars.remove(i - 1);
    (chars.into_iter().collect(), i - 1)
}

fn delete_at(buf: &str, cursor: usize) -> (String, usize) {
    let mut chars: Vec<char> = buf.chars().collect();
    if cursor < chars.len() {
        chars.remove(cursor);
    }
    let len = chars.len();
    (chars.into_iter().collect(), cursor.min(len))
}

fn prompt_seed(app: &App, kind: &str) -> String {
    match kind {
        // Secrets start empty: paste a new one, or type - to clear.
        kind if is_secret_prompt(kind) => String::new(),
        "first_dir" => String::new(),
        "lb_url" => app.config.credentials.listenbrainz_url.clone(),
        "nd_url" => app.config.credentials.navidrome_url.clone(),
        "nd_user" => app.config.credentials.navidrome_user.clone(),
        "am_url" => app.config.credentials.audiomuse_url.clone(),
        "internal" => app.config.internal_drive(),
        "sd" => app.config.sd_drive(),
        "source_dir" => app.config.source_dir(),
        "playlist_dir" => app.config.playlist_dir(),
        "name" => app.config.device_name(),
        "excluded" => app.config.settings.excluded_albums.clone(),
        "workers" => app.config.settings.copy_workers.to_string(),
        "internal_max" | "sd_max" | "podcast_max" => limit(&app.config, kind).to_string(),
        "zune_keys" => app.config.settings.zune_key_file.clone(),
        "zune_ffmpeg" => app.config.settings.zune_ffmpeg.clone(),
        _ => String::new(),
    }
}

fn prompt_shown(buf: &str, hidden: bool) -> String {
    if hidden {
        "•".repeat(buf.chars().count())
    } else {
        buf.to_string()
    }
}

fn prompt_line(buf: &str, cursor: usize, hidden: bool, caret_on: bool) -> Line<'static> {
    let shown: Vec<char> = prompt_shown(buf, hidden).chars().collect();
    let i = cursor.min(shown.len());
    let mut spans = Vec::new();
    if i > 0 {
        spans.push(Span::raw(shown[..i].iter().collect::<String>()));
    }
    let caret_ch = shown.get(i).copied().unwrap_or(' ');
    let caret_style = if caret_on {
        Style::default()
            .fg(Color::Black)
            .bg(AMBER)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(AMBER)
    };
    spans.push(Span::styled(caret_ch.to_string(), caret_style));
    if i + 1 < shown.len() {
        spans.push(Span::raw(shown[i + 1..].iter().collect::<String>()));
    }
    Line::from(spans)
}

fn spinner_frame(ms: u128) -> &'static str {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[(ms / 80) as usize % FRAMES.len()]
}

fn elapsed_ms(p: &Progress) -> u128 {
    p.started.map(|t| t.elapsed().as_millis()).unwrap_or(0)
}

fn infer_unit(total: u64) -> ProgressUnit {
    if total >= 1024 * 1024 {
        ProgressUnit::Bytes
    } else {
        ProgressUnit::Count
    }
}

fn note(progress: &Arc<Mutex<Progress>>, msg: &str, done: u64, total: u64) {
    let mut p = progress.lock().unwrap();
    p.message = msg.to_string();
    if p.started.is_none() {
        p.started = Some(Instant::now());
        p.run_seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
    }
    if !p.copy_plan.is_empty() {
        if let Some(rel) = rain::copy_rel(msg) {
            p.album_run.tick(rel, done);
        }
    }
    if total > 0 {
        if p.total != total {
            p.bps = None;
            p.ticks = 0;
            p.last_at = None;
            p.last_bytes = done;
            p.eta_secs = None;
            p.eta_at = None;
            p.unit = infer_unit(total);
        }
        p.done = done;
        p.total = total;
        sample_rate(&mut p, done);
    }
    if p.lines.last().map(|s| s.as_str()) != Some(msg) {
        p.lines.push(msg.to_string());
        p.steps += 1;
        p.step_at = Some(Instant::now());
        if p.lines.len() > 200 {
            let extra = p.lines.len() - 200;
            p.lines.drain(..extra);
        }
    }
}

fn sample_rate(p: &mut Progress, done: u64) {
    let now = Instant::now();
    if p.last_at.is_none() {
        p.last_at = Some(now);
        p.last_bytes = done;
        return;
    }
    let Some(last_at) = p.last_at else {
        return;
    };
    let dt = now.duration_since(last_at).as_secs_f64();
    let db = done.saturating_sub(p.last_bytes) as f64;
    if db <= 0.0 {
        return;
    }
    let tiny = match p.unit {
        ProgressUnit::Bytes => db < 64.0 * 1024.0,
        ProgressUnit::Count => false,
    };
    if dt >= 2.0 && tiny {
        p.last_at = Some(now);
        p.last_bytes = done;
        return;
    }
    if dt < 0.5 {
        commit_eta(p);
        return;
    }
    let inst = db / dt;
    if p.unit == ProgressUnit::Bytes {
        const MAX_BPS: f64 = 200.0 * 1024.0 * 1024.0;
        if inst >= MAX_BPS {
            p.last_at = Some(now);
            p.last_bytes = done;
            return;
        }
    }
    p.last_at = Some(now);
    p.last_bytes = done;
    p.bps = Some(match p.bps {
        Some(prev) => prev * 0.95 + inst * 0.05,
        None => inst,
    });
    p.ticks = p.ticks.saturating_add(1);
    commit_eta(p);
}

fn blended_rate(p: &Progress) -> Option<f64> {
    let ema = p.bps?;
    let elapsed = elapsed_secs(p);
    if elapsed >= 2.0 && p.done > 0 {
        let overall = p.done as f64 / elapsed;
        Some(ema * 0.6 + overall * 0.4)
    } else {
        Some(ema)
    }
}

fn min_rate(p: &Progress) -> f64 {
    match p.unit {
        ProgressUnit::Bytes => 512.0,
        ProgressUnit::Count => 0.05,
    }
}

fn commit_eta(p: &mut Progress) {
    if p.total == 0 || p.done >= p.total {
        return;
    }
    let Some(rate) = blended_rate(p).filter(|b| *b > min_rate(p)) else {
        return;
    };
    let raw = p.total.saturating_sub(p.done) as f64 / rate;
    if !raw.is_finite() || raw < 0.0 {
        return;
    }
    let now = Instant::now();
    let Some(prev) = p.eta_secs else {
        p.eta_secs = Some(raw);
        p.eta_at = Some(now);
        return;
    };
    let ticked = match p.eta_at {
        Some(at) => (prev - at.elapsed().as_secs_f64()).max(0.0),
        None => prev,
    };
    if raw < ticked || (raw > ticked * 1.25 && raw - ticked > 15.0) {
        p.eta_secs = Some(raw);
        p.eta_at = Some(now);
    }
}

fn elapsed_secs(p: &Progress) -> f64 {
    p.started.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0)
}

fn displayed_eta_secs(p: &Progress) -> Option<f64> {
    let secs = p.eta_secs?;
    let at = p.eta_at?;
    Some((secs - at.elapsed().as_secs_f64()).max(0.0))
}

fn eta_label(p: &Progress) -> Option<(String, Color)> {
    if p.total == 0 {
        return None;
    }
    if p.done >= p.total {
        return Some(("finishing".into(), Color::DarkGray));
    }
    let elapsed = elapsed_secs(p);
    if p.ticks < 1 || elapsed < 0.4 {
        return Some(("estimating…".into(), Color::DarkGray));
    }
    let Some(secs) = displayed_eta_secs(p) else {
        return Some(("estimating…".into(), Color::DarkGray));
    };
    Some((walkman::human_eta_display(secs), AMBER))
}

fn rate_label(p: &Progress) -> Option<String> {
    let rate = blended_rate(p).filter(|b| *b > 0.0)?;
    match p.unit {
        ProgressUnit::Bytes if rate > 512.0 => Some(walkman::human_rate(rate)),
        ProgressUnit::Count if rate >= 10.0 => Some(format!("{rate:.0}/s")),
        ProgressUnit::Count if rate >= 0.05 => Some(format!("{rate:.1}/s")),
        _ => None,
    }
}

fn meter_label(p: &Progress) -> String {
    if p.total == 0 {
        return "working…".into();
    }
    let ratio = (p.done as f64 / p.total as f64).clamp(0.0, 1.0);
    let amounts = match p.unit {
        ProgressUnit::Bytes => format!(
            "{} / {}",
            walkman::human_size(p.done),
            walkman::human_size(p.total)
        ),
        ProgressUnit::Count => format!("{} / {}", p.done, p.total),
    };
    let mut parts = vec![format!("{:.0}%", ratio * 100.0), amounts];
    if let Some(rate) = rate_label(p) {
        parts.push(rate);
    }
    parts.join("  ")
}

fn tagged_line(raw: &str) -> Line<'static> {
    let (mark, rest, color) = if let Some(rest) = raw.strip_prefix("+ ") {
        ("+", rest, UI_GREEN)
    } else if let Some(rest) = raw.strip_prefix("- ") {
        ("-", rest, UI_RED)
    } else if let Some(rest) = raw.strip_prefix("~ ") {
        ("~", rest, UI_YELLOW)
    } else {
        return Line::from(raw.to_string());
    };
    Line::from(vec![
        Span::styled(
            format!("{mark} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(rest.to_string()),
    ])
}

fn dest_scan_report(
    config: &mut AppConfig,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> ScanReport {
    progress("Detecting Walkman...", 0, 0);
    let _ = config.refresh_drives();
    sync::build_scan_report(config, sync::ScanOpts::BEFORE_SYNC, progress)
}

/// What is saved for a row that is picked from a list (`settings::choices`).
fn saved_choice(config: &AppConfig, id: &str) -> String {
    match id {
        "kind" => config.settings.device_kind(),
        "dest" => config.dest_choice(),
        "ipod_firmware" => {
            let saved = config.settings.active_profile().map(|p| &p.ipod_firmware);
            match saved.and_then(|f| crate::ipod::Firmware::parse_setting(f)) {
                Some(firmware) => firmware.name().into(),
                None => "auto".into(),
            }
        }
        "zune_lossless" if config.zune_lossless() => "wmal".into(),
        "zune_lossless" => "aac".into(),
        "secret_store" => match config.credentials.place.store {
            Store::File => "file".into(),
            Store::Keychain => "keychain".into(),
            Store::OnePassword => "1password".into(),
        },
        _ => String::new(),
    }
}

/// The name of what is saved, as its list has it.
fn choice_name(config: &AppConfig, id: &str) -> String {
    let saved = saved_choice(config, id);
    settings::choices(id)
        .iter()
        .find(|(value, ..)| *value == saved)
        .map_or(saved, |(_, name, _)| name.to_string())
}

/// A space limit in GB; 0 is none.
fn limit(config: &AppConfig, id: &str) -> f64 {
    config.settings.active_profile().map_or(0.0, |p| match id {
        "internal_max" => p.internal_max_gb,
        "sd_max" => p.sd_max_gb,
        _ => p.podcasts.max_gb,
    })
}

/// Everything Settings shows now. The only place that reads disks for it.
fn loaded_settings(app: &App) -> settings::Loaded {
    let config = &app.config;
    let model = config.settings.active_profile().map(|p| p.model.as_str());
    let facts = settings::Facts {
        ipod: config.is_ipod(),
        zune: config.is_zune(),
        // one not plugged in since models were saved may be either
        zune_hd: config.is_zune()
            && model.is_none_or(|m| {
                m.is_empty() || sprites::picture(walkman::KIND_ZUNE, m) == sprites::PICTURE_ZUNE_HD
            }),
        card_slot: config.settings.has_sd_slot(),
        early_ipod: config.is_ipod()
            && walkman::ipod_is_early(&config.internal_drive()) != Some(false),
        old_credentials: crate::credentials::old_file().is_some(),
        update: app.updates.available().is_some(),
        replaced: app.updates.replaced.is_some(),
    };
    let values = settings::ROWS
        .iter()
        .filter(|row| row.applies(&facts))
        .map(|row| (row.id, settings_value(app, row.id)))
        .collect();
    settings::Loaded {
        facts,
        values,
        status: [
            library_status(app),
            player_status(config),
            accounts_status(app),
            settings::Status {
                text: match config.settings.sync_steps.likes {
                    true => "likes included".into(),
                    false => "likes left out".into(),
                },
                amber: false,
            },
            about_status(app),
        ],
    }
}

fn about_status(app: &App) -> settings::Status {
    let news = match (app.updates.available(), &app.updates.replaced) {
        (Some(new), _) => format!("{} is ready", new.version),
        (None, Some(_)) => "restart to update".into(),
        _ => String::new(),
    };
    settings::Status {
        amber: !news.is_empty(),
        text: match news.is_empty() {
            true if crate::channel::DEV => format!("version {} (dev)", update::CURRENT),
            true => format!("version {}", update::CURRENT),
            false => news,
        },
    }
}

/// How this version stands to the latest.
fn version_value(app: &App) -> String {
    let updates = &app.updates;
    let stands = match (&updates.replaced, updates.available()) {
        (Some(new), _) => format!("{new} starts after a restart"),
        (None, Some(new)) => format!("{} is ready", new.version),
        _ if updates.checking() => "checking…".into(),
        _ if updates.checked_at() == 0 => "not checked yet".into(),
        _ => {
            let when = catalog::format_age(updates.checked_at() as f64);
            format!("up to date · checked {when}")
        }
    };
    format!("{} · {stands}", update::CURRENT)
}

/// The dashboard's line about an update, and what `u` does.
fn update_line(app: &App) -> Option<(String, &'static str)> {
    if let Some(new) = &app.updates.replaced {
        return Some((format!("Media Ferry {new} is installed"), "restart"));
    }
    let new = app.updates.available()?;
    Some((format!("Media Ferry {} is ready", new.version), "update"))
}

fn library_status(app: &App) -> settings::Status {
    let config = &app.config;
    let folder = config.source_dir();
    let wrong = if !config.settings.problem.is_empty() {
        "sync.json is damaged"
    } else if folder.is_empty() {
        "no music folder yet"
    } else if !Path::new(&folder).is_dir() {
        "folder not connected"
    } else if sync::library_problem(config).is_some() {
        "no music or playlists there"
    } else {
        ""
    };
    let text = match indexed(app, catalog::KIND_SOURCE) {
        _ if !wrong.is_empty() => wrong.into(),
        Some((songs, _)) => format!("{} tracks indexed", grouped(songs)),
        None => "not indexed yet".into(),
    };
    settings::Status {
        text,
        amber: !wrong.is_empty(),
    }
}

fn player_status(config: &AppConfig) -> settings::Status {
    let name = config.device_name();
    settings::Status {
        text: match config.dest_is_connected() {
            true => name,
            false => format!("{name}, unplugged"),
        },
        amber: false,
    }
}

fn accounts_status(app: &App) -> settings::Status {
    let creds = &app.config.credentials;
    let wrong = if !creds.problem.is_empty() {
        "credentials file damaged"
    } else if matches!(secrets::state(&creds.place), Some(Err(_))) {
        "secrets could not be read"
    } else if app.token_refused {
        "a token was refused"
    } else {
        ""
    };
    let ready = [
        creds.listenbrainz_ready(),
        creds.audiomuse_ready(),
        creds.navidrome_ready(),
        creds.has("podcastindex_key") && creds.has("podcastindex_secret"),
        creds.has("fanart_key"),
    ];
    settings::Status {
        text: match ready.iter().filter(|r| **r).count() {
            _ if !wrong.is_empty() => wrong.into(),
            0 => "none set up".into(),
            n => format!("{n} set up"),
        },
        amber: !wrong.is_empty(),
    }
}

/// How many files an index holds, and when it was made; None before the first.
fn indexed(app: &App, kind: &str) -> Option<(u64, f64)> {
    let coverage = &app.report.as_ref()?.catalog_coverage;
    let info = coverage.get(kind)?.as_ref()?;
    (info.scanned_at > 0.0).then_some((info.file_count as u64, info.scanned_at))
}

fn index_value(app: &App, kind: &str) -> String {
    match indexed(app, kind) {
        Some((songs, at)) => format!("{} tracks, {}", grouped(songs), catalog::format_age(at)),
        None => "never".into(),
    }
}

/// `4210` as `4,210`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A server's address, saying so when its secret is sent unencrypted.
fn server_value(creds: &Credentials, field: &str, shown: String) -> String {
    if creds.sent_in_the_clear(field) {
        format!("{shown} · http: not encrypted")
    } else {
        shown
    }
}

/// Is a Sync switch on? (`step_lb_plays` lives on the player's profile.)
fn sync_step_on(config: &AppConfig, kind: &str) -> bool {
    let steps = &config.settings.sync_steps;
    match kind {
        "step_likes" => steps.likes,
        "step_navidrome" => steps.navidrome,
        "step_audiomuse" => steps.audiomuse,
        "step_artist_pictures" => steps.artist_pictures,
        "step_podcast_feeds" => steps.podcast_feeds,
        "step_lb_plays" => config
            .settings
            .active_profile()
            .is_none_or(|p| p.ipod_listenbrainz_plays),
        _ => false,
    }
}

/// Flip a Sync switch; returns its new state.
fn toggle_sync_step(config: &mut AppConfig, kind: &str) -> bool {
    let on = !sync_step_on(config, kind);
    let steps = &mut config.settings.sync_steps;
    match kind {
        "step_likes" => steps.likes = on,
        "step_navidrome" => steps.navidrome = on,
        "step_audiomuse" => steps.audiomuse = on,
        "step_artist_pictures" => steps.artist_pictures = on,
        "step_podcast_feeds" => steps.podcast_feeds = on,
        "step_lb_plays" => config.settings.active_profile_mut().ipod_listenbrainz_plays = on,
        _ => {}
    }
    on
}

/// "on", "off", and why an on switch does nothing right now.
fn sync_step_value(config: &AppConfig, kind: &str) -> String {
    if !sync_step_on(config, kind) {
        return "off".into();
    }
    let missing = match kind {
        "step_navidrome" if !crate::navidrome::configured(config) => "Navidrome",
        "step_audiomuse" if !audiomuse::configured(config) => "AudioMuse",
        "step_lb_plays" if !config.credentials.listenbrainz_ready() => "ListenBrainz",
        _ => return "on".into(),
    };
    format!("on, but {missing} is not set up")
}

/// Why the player has no use for `ipod_podcasts_by_show`; empty when it does.
fn no_podcasts_by_show(config: &AppConfig) -> &'static str {
    let Some(p) = config
        .settings
        .active_profile()
        .filter(|_| config.is_ipod())
    else {
        return "not an iPod";
    };
    match crate::walkman::ipod_is_early(&p.internal_drive) {
        Some(true) => "",
        Some(false) => "only for 1st to 3rd generation iPods",
        None => "connect the iPod",
    }
}

fn podcasts_by_show_value(config: &AppConfig) -> String {
    let why = no_podcasts_by_show(config);
    let profile = config.settings.active_profile();
    match profile.is_some_and(|p| p.ipod_podcasts_by_show) {
        on if !why.is_empty() => format!("{} · {why}", if on { "on" } else { "off" }),
        true => "on".into(),
        false => "off".into(),
    }
}

/// Switches whether iTunes' podcasts are listed by show; returns what to say.
fn toggle_podcasts_by_show(config: &mut AppConfig) -> String {
    let why = no_podcasts_by_show(config);
    if !why.is_empty() {
        return why.into();
    }
    let profile = config.settings.active_profile_mut();
    profile.ipod_podcasts_by_show = !profile.ipod_podcasts_by_show;
    let on = profile.ipod_podcasts_by_show;
    if let Err(e) = config.persist() {
        return format!("could not save sync.json: {e}");
    }
    if on {
        "the next sync gives podcasts from iTunes a playlist per show, and removes iTunes' own that repeat one"
            .into()
    } else {
        "the next sync takes those playlists and composers off again".into()
    }
}

/// Switches this Zune between AAC and WMA Lossless; returns what to say.
fn toggle_zune_lossless(config: &mut AppConfig) -> String {
    if !config.is_zune() {
        return "only for a Zune".into();
    }
    let on = !config.zune_lossless();
    config.settings.active_profile_mut().zune_lossless = on;
    if let Err(e) = config.persist() {
        return format!("could not save sync.json: {e}");
    }
    if on {
        "lossless music goes on as WMA Lossless; copies already on it are sent again while they fit"
            .into()
    } else {
        "lossless music goes on as AAC 256k; lossless copies are sent again as AAC".into()
    }
}

/// Typed into a credential prompt to clear the saved value.
const CLEAR: &str = "-";

fn credential_field(kind: &str) -> &'static str {
    match kind {
        "lb_token" => "listenbrainz_token",
        "lb_url" => "listenbrainz_url",
        "am_url" => "audiomuse_url",
        "am_token" => "audiomuse_token",
        "nd_url" => "navidrome_url",
        "nd_user" => "navidrome_user",
        "nd_password" => "navidrome_password",
        "nd_key" => "navidrome_api_key",
        "pi_key" => "podcastindex_key",
        "pi_secret" => "podcastindex_secret",
        "fanart_key" => "fanart_key",
        _ => "",
    }
}

fn is_secret_prompt(kind: &str) -> bool {
    matches!(
        kind,
        "lb_token" | "am_token" | "nd_password" | "nd_key" | "pi_key" | "pi_secret" | "fanart_key"
    )
}

/// A folder, and whether it is there now.
fn folder_value(path: String) -> String {
    if path.is_empty() {
        "(empty)".into()
    } else if Path::new(&path).is_dir() {
        path
    } else {
        format!("{path} · not connected now")
    }
}

fn settings_value(app: &App, kind: &str) -> String {
    match kind {
        "index_library" => index_value(app, catalog::KIND_SOURCE),
        "index_walkman" => {
            let kind = match app.config.dest_is_internal() {
                true => catalog::KIND_INTERNAL,
                false => catalog::KIND_SD,
            };
            index_value(app, kind)
        }
        "source_dir" => folder_value(app.config.source_dir()),
        "playlist_dir" => folder_value(app.config.playlist_dir()),
        "name" => app.config.device_name(),
        "known" => {
            let others = app.config.settings.other_device_names();
            if others.is_empty() {
                "none".into()
            } else {
                others.join(", ")
            }
        }
        "dest" | "kind" | "zune_lossless" => choice_name(&app.config, kind),
        "ipod_firmware" => ipod_firmware_value(&app.config),
        "step_likes"
        | "step_navidrome"
        | "step_audiomuse"
        | "step_lb_plays"
        | "step_artist_pictures"
        | "step_podcast_feeds" => sync_step_value(&app.config, kind),
        "detect" => {
            if app.config.settings.auto_detect_drives {
                "found by itself".into()
            } else {
                "stays where you typed it".into()
            }
        }
        "internal" => app.drives.view().mount(&app.config.internal_drive()),
        "sd" => app.drives.view().mount(&app.config.sd_drive()),
        "internal_max" | "sd_max" | "podcast_max" => match limit(&app.config, kind) {
            gb if gb > 0.0 => format!("{gb} GB"),
            _ if kind == "podcast_max" => "no limit".into(),
            _ => "what is free".into(),
        },
        "workers" => app.config.settings.copy_workers.to_string(),
        "excluded" if app.config.settings.excluded_albums.trim().is_empty() => "none".into(),
        "excluded" => app.config.settings.excluded_albums.clone(),
        "selection" => app.config.selection().summary(),
        "podcasts" => match &app.podcast_note {
            Some(n) => format!("{} of {} followed", n.on, n.followed),
            None => "none".into(),
        },
        "lb_token" | "am_token" | "nd_key" | "pi_key" | "pi_secret" | "fanart_key" => {
            secret_value(&app.config.credentials, credential_field(kind))
        }
        "lb_user" => {
            let creds = &app.config.credentials;
            if app.token_refused {
                "ListenBrainz refused the token".into()
            } else if !creds.listenbrainz_user.is_empty() {
                creds.listenbrainz_user.clone()
            } else if creds.listenbrainz_ready() {
                "not checked yet".into()
            } else {
                "not signed in".into()
            }
        }
        "lb_url" => {
            let creds = &app.config.credentials;
            server_value(creds, "listenbrainz_url", creds.listenbrainz_api())
        }
        "am_url" => {
            let url = &app.config.credentials.audiomuse_url;
            if url.is_empty() {
                "(empty)".into()
            } else {
                server_value(&app.config.credentials, "audiomuse_url", url.clone())
            }
        }
        "nd_url" | "nd_user" => {
            let creds = &app.config.credentials;
            let value = if kind == "nd_url" {
                &creds.navidrome_url
            } else {
                &creds.navidrome_user
            };
            if value.is_empty() {
                "(empty)".into()
            } else {
                match kind {
                    "nd_url" => server_value(creds, "navidrome_url", value.clone()),
                    _ => value.clone(),
                }
            }
        }
        "nd_password" => {
            let creds = &app.config.credentials;
            if creds.navidrome_uses_key() && creds.has("navidrome_password") {
                "saved, not used: there is an API key".into()
            } else {
                secret_value(creds, "navidrome_password")
            }
        }
        "secret_store" => store_value(&app.config.credentials.place),
        "creds_file" => {
            let problem = &app.config.credentials.problem;
            if problem.is_empty() {
                Credentials::path().display().to_string()
            } else {
                problem.clone()
            }
        }
        "old_creds" => match crate::credentials::old_file() {
            Some(old) => old.display().to_string(),
            None => "deleted".into(),
        },
        "zune_keys" => crate::zune::keys::status(&app.config.settings.zune_key_file),
        "ipod_by_show" => podcasts_by_show_value(&app.config),
        "same_volume" => if app.config.guard().allow_same_volume {
            "on"
        } else {
            "off"
        }
        .into(),
        "zune_ffmpeg" => {
            let line = crate::zune::convert::status(&app.config.settings.zune_ffmpeg);
            line.trim_start_matches("· ").into()
        }
        "version" => version_value(app),
        "update_install" => app.updates.available().map_or(String::new(), |new| {
            format!("{} · {}", new.version, walkman::human_size(new.size))
        }),
        "update_restart" => app.updates.replaced.clone().unwrap_or_default(),
        "update_notes" => app
            .updates
            .available()
            .map_or(String::new(), |r| r.headline()),
        "update_now" if app.updates.checking() => "checking…".into(),
        "update_now" => match app.updates.checked_at() {
            0 => "never".into(),
            at => format!("last {}", catalog::format_age(at as f64)),
        },
        "update_check" => if app.config.settings.update_check {
            "on"
        } else {
            "off"
        }
        .into(),
        "data_folder" => crate::paths::data_root().display().to_string(),
        _ => String::new(),
    }
}

fn likes_rows(plan: &likes::Plan) -> Vec<String> {
    let mut rows = vec!["Sources".into()];
    for name in ["device", "listenbrainz", "musicbee"] {
        if let Some(view) = plan.views.get(name) {
            let mark = if view.available { "ok" } else { "--" };
            rows.push(format!(
                "  {mark} {name:<10} {:>4} liked  {}",
                view.count(),
                view.note
            ));
        }
    }
    rows.push(String::new());
    rows.push(format!(
        "Merged list: {} liked track(s)",
        plan.desired.len()
    ));
    for name in ["device", "listenbrainz", "musicbee"] {
        if let Some(sink) = plan.sinks.get(name) {
            if !sink.enabled {
                rows.push(format!("  {name:<10} skipped — {}", sink.note));
                continue;
            }
            rows.push(format!(
                "  {name:<10} +{}  -{}",
                sink.add.len(),
                sink.remove.len()
            ));
            for key in sink.add.iter().take(80) {
                rows.push(format!("      + {}", plan.label(key)));
            }
            for key in sink.remove.iter().take(80) {
                rows.push(format!("      - {}", plan.label(key)));
            }
        }
    }
    for note in &plan.notes {
        rows.push(format!("  {note}"));
    }
    rows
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
    if app.busy || app.screen == Screen::Loading {
        draw_progress(frame, area, app);
        return;
    }
    // in tests, a screen that asks a drive panics; the progress screen still does
    #[cfg(test)]
    let _drawing = storage::Drawing::start();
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

const WELCOME_PROMPT: &str = "Your music folder: type it, or drag it here";

/// The first-run screen's choices: what each does, and its words.
fn welcome_rows(app: &App) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    if let Some(folder) = &app.usual_folder {
        rows.push(("usual", format!("Use {folder}")));
    }
    if crate::welcome::has_picker() {
        rows.push(("pick", "Choose a folder…".into()));
    }
    rows.push(("type", "Type a folder, or drag it into this window".into()));
    rows.push(("skip", "Not now".into()));
    rows
}

fn draw_welcome(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(4).clamp(20, 84);
    let block = theme::popup("Welcome to Media Ferry", theme::AMBER);
    let muted = Style::default().fg(UI_MUTED);
    let mut lines = vec![
        Line::from("Where is your music?"),
        Line::from(Span::styled(
            "The folder with a folder for each artist. Your music files are not changed.",
            muted,
        )),
        Line::default(),
    ];
    for (i, (_, words)) in welcome_rows(app).into_iter().enumerate() {
        let on = i == app.welcome_idx;
        let style = match on {
            true => Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            false => Style::default(),
        };
        let mark = if on { "▸ " } else { "  " };
        lines.push(Line::from(Span::styled(format!("{mark}{words}"), style)));
    }
    lines.push(Line::default());
    lines.push(match app.toast.as_str() {
        "" => Line::from(Span::styled("↑↓ move   ⏎ choose   q quit", muted)),
        toast => Line::from(Span::styled(toast.to_string(), Style::default().fg(AMBER))),
    });
    let text = Paragraph::new(lines).wrap(Wrap { trim: false });
    // room for the longer lines to wrap
    let pop = popup_area(area, width, 15.min(area.height));
    let inner = block.inner(pop);
    frame.render_widget(block, pop);
    frame.render_widget(text, inner);
}

/// The app title, drawn on the left of the header row.
fn header_title() -> Line<'static> {
    Line::from(Span::styled(
        format!(" {}", crate::channel::TITLE.to_uppercase()),
        Style::default()
            .fg(theme::LOGO)
            .add_modifier(Modifier::BOLD),
    ))
}

/// Player and ListenBrainz status, drawn on the right of the header row.
fn header<'a>(app: &'a App) -> Line<'a> {
    let link = app.drives.view().connected;
    let connected = link == Some(true);
    let lb_ready = app.config.credentials.listenbrainz_ready();
    let lb_user = app.config.credentials.listenbrainz_user.as_str();
    let (lb_text, lb_style) = match (lb_ready, lb_user.is_empty()) {
        (true, false) => (format!("{lb_user} ✓"), Style::default().fg(UI_MUTED)),
        (true, true) => ("token set ✓".to_string(), Style::default().fg(UI_MUTED)),
        (false, _) => ("not signed in".to_string(), Style::default().fg(UI_YELLOW)),
    };
    Line::from(vec![
        Span::styled(
            if connected { "● " } else { "○ " },
            Style::default().fg(if connected { UI_GREEN } else { UI_MUTED }),
        ),
        Span::styled(
            app.config.device_name(),
            Style::default()
                .fg(if connected { UI_GREEN } else { UI_MUTED })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            match link {
                Some(true) => " connected",
                Some(false) => " not connected",
                None => " checking…",
            },
            Style::default().fg(if connected { UI_GREEN } else { UI_MUTED }),
        ),
        Span::styled("    listenbrainz ", Style::default().fg(UI_MUTED)),
        Span::styled(lb_text, lb_style),
        Span::raw(" "),
    ])
}

/// The header on every screen: title left, status right. Given room for
/// it (`badge::ROWS` tall), the little ferry sits left of the title.
fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let mut row = Rect { height: 1, ..area };
    let status = header(app);
    let with_badge = area.height >= badge::ROWS && area.width >= badge::WIDTH + 1 + 14;
    if with_badge {
        frame.render_widget(badge::Badge { ms: clock_ms() }, area);
        // The title sits level with the ferry's hull.
        row = Rect {
            x: area.x + badge::WIDTH,
            y: area.y + badge::ROWS - 1,
            width: area.width - badge::WIDTH,
            height: 1,
        };
    }
    let title = header_title();
    let room = title.width() + status.width() + 2 <= row.width as usize;
    frame.render_widget(Paragraph::new(title), row);
    // on a narrow screen the status gives way to the title
    if room {
        frame.render_widget(Paragraph::new(status).alignment(Alignment::Right), row);
    }
}

/// Wall-clock milliseconds, for animations that just loop.
fn clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn bar(fraction: f64, width: usize) -> String {
    let width = width.max(4);
    let frac = fraction.clamp(0.0, 1.0);
    let filled = ((frac * width as f64).round() as usize).min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

fn dest_bar_segments(
    current: u64,
    projected: u64,
    total: u64,
    width: usize,
) -> (usize, usize, usize) {
    let width = width.max(1);
    let total = total.max(1) as f64;
    let cur = ((current as f64 / total) * width as f64)
        .round()
        .clamp(0.0, width as f64) as usize;
    let proj = ((projected as f64 / total) * width as f64)
        .round()
        .clamp(0.0, width as f64) as usize;
    let solid = cur.min(width);
    let ghost = proj.saturating_sub(cur).min(width.saturating_sub(solid));
    let empty = width.saturating_sub(solid + ghost);
    (solid, ghost, empty)
}

fn dest_capacity_line(current: u64, projected: u64, total: u64, width: usize) -> Line<'static> {
    let (solid, ghost, empty) = dest_bar_segments(current, projected, total, width);
    let mut spans = Vec::new();
    if solid > 0 {
        spans.push(Span::styled(
            "█".repeat(solid),
            Style::default().fg(DEST_SOLID).bg(DEST_SOLID),
        ));
    }
    if ghost > 0 {
        spans.push(Span::styled(
            "█".repeat(ghost),
            Style::default().fg(DEST_GHOST).bg(Color::Rgb(12, 36, 18)),
        ));
    }
    if empty > 0 {
        spans.push(Span::styled(
            "░".repeat(empty),
            Style::default().fg(Color::DarkGray),
        ));
    }
    Line::from(spans)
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

fn should_probe_dest(busy: bool, dest: &str) -> bool {
    if dest.is_empty() {
        return false;
    }
    !(busy && storage::is_remote(dest))
}

fn maybe_probe_dest(app: &App) {
    let dest = app.drives.view().dest.clone();
    if !should_probe_dest(app.busy, &dest) {
        return;
    }
    let mut p = app.progress.lock().unwrap();
    if p.dest_total == 0 {
        return;
    }
    let now = Instant::now();
    let since = p
        .probe_at
        .map(|t| now.duration_since(t))
        .unwrap_or(Duration::MAX);
    if since < Duration::from_millis(800) {
        return;
    }
    let jumped = p.done.abs_diff(p.probe_done) >= 8 * 1024 * 1024;
    if !jumped && since < Duration::from_secs(2) {
        return;
    }
    let Some((total, free)) = storage::disk_usage(&dest) else {
        return;
    };
    p.dest_total = total.max(1);
    let used = total.saturating_sub(free);
    p.probe_used = used;
    p.probe_done = p.done;
    p.probe_at = Some(now);
}

fn bar_color(fraction: f64) -> Color {
    if fraction >= 0.9 {
        Color::Red
    } else if fraction >= 0.7 {
        AMBER
    } else {
        Color::Green
    }
}

fn volume_used(app: &App, path: &str) -> u64 {
    if path.is_empty() {
        return 0;
    }
    if let Some((total, free)) = app.drives.view().space(path) {
        return total.saturating_sub(free);
    }
    app.report
        .as_ref()
        .and_then(|r| r.device_scans.get(path))
        .map(|s| s.total_size())
        .unwrap_or(0)
}

fn volume_cap(app: &App, path: &str, used: u64, max_gb: f64) -> u64 {
    if max_gb > 0.0 {
        (max_gb * 1024.0 * 1024.0 * 1024.0) as u64
    } else {
        let total = app.drives.view().space(path).map_or(0, |(total, _)| total);
        total.max(used)
    }
}

fn dest_mark<'a>(is_dest: bool) -> Span<'a> {
    if is_dest {
        Span::styled(
            " dest",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" unused", Style::default().fg(Color::DarkGray))
    }
}

fn volume_file_count(app: &App, path: &str, kind: &str) -> Option<u64> {
    if path.is_empty() {
        return None;
    }
    if let Some(n) = app
        .report
        .as_ref()
        .and_then(|r| r.catalog_coverage.get(kind))
        .and_then(|v| v.as_ref())
        .map(|v| v.file_count as u64)
    {
        return Some(n);
    }
    app.report
        .as_ref()
        .and_then(|r| r.device_scans.get(path))
        .map(|s| s.files.len() as u64)
}

fn storage_line<'a>(
    label: &'a str,
    used: u64,
    total: u64,
    files: Option<u64>,
    is_dest: bool,
) -> Line<'a> {
    let frac = if total == 0 {
        0.0
    } else {
        used as f64 / total as f64
    };
    let mut sizes = if total == 0 {
        if used == 0 {
            "  —".to_string()
        } else {
            format!("  {}", walkman::human_size(used))
        }
    } else {
        format!(
            "  {} / {}",
            walkman::human_size(used),
            walkman::human_size(total)
        )
    };
    if let Some(n) = files {
        sizes.push_str(&format!("  {n} files"));
    }
    sizes.push(' ');
    Line::from(vec![
        Span::raw(format!("{label:<10}")),
        Span::styled(bar(frac, 16), Style::default().fg(bar_color(frac))),
        Span::raw(sizes),
        dest_mark(is_dest),
    ])
}

/// A dashboard panel (see `theme::panel`).
fn panel_block(title: &str, accent: Color) -> Block<'static> {
    theme::panel(title, accent)
}

/// The dashboard footer: a rule, then the keys as keycaps with muted labels
/// (and the latest note, in yellow, when there is one).
fn draw_dashboard_footer(frame: &mut Frame, area: Rect, app: &App) {
    if app.toast.is_empty() {
        theme::footer(
            frame,
            area,
            &[
                ("↑↓", "move"),
                ("⏎", "choose"),
                ("1–9", "or a letter: jump straight there"),
                ("r", "refresh preview"),
                ("q", "quit"),
            ],
            "",
        );
    } else {
        theme::footer(
            frame,
            area,
            &[("↑↓", "move"), ("⏎", "choose"), ("q", "quit")],
            &app.toast,
        );
    }
}

/// The "This player" panel: which player, its limit, the other players.
fn player_lines(app: &App) -> Vec<Line<'static>> {
    let profile = app.config.settings.active_profile();
    let max = profile.map(|p| p.internal_max_gb).unwrap_or(0.0);
    let saved = app.config.settings.devices.len();
    let row = |label: &str, value: Span<'static>, hint: &str| {
        let mut spans = vec![
            Span::styled(format!("{label:<10}"), Style::default().fg(UI_MUTED)),
            value,
        ];
        if !hint.is_empty() {
            spans.push(Span::styled(
                format!("   {hint}"),
                Style::default().fg(UI_MUTED),
            ));
        }
        Line::from(spans)
    };
    vec![
        row(
            "Device",
            Span::raw(format!(
                "{} · {}",
                app.config.device_name(),
                player_kind_label(app)
            )),
            "",
        ),
        row(
            "Max",
            Span::raw(if max > 0.0 {
                format!("{max:.1} GB internal")
            } else {
                "no limit".to_string()
            }),
            "s settings",
        ),
        row(
            "Players",
            Span::raw(format!("{saved} saved")),
            "d choose · c copies music",
        ),
    ]
}

fn draw_dashboard(frame: &mut Frame, area: Rect, app: &App) {
    let narrow = area.width < 72;
    // A tall screen has a 2-row header, with the ferry beside the title.
    let header_h = 1 + u16::from(area.height >= 30);
    let drives = app.drives.view();
    let (internal, sd) = (&drives.internal, &drives.sd);
    let dest_internal = drives.dest_is_internal();
    let internal_used = volume_used(app, internal);
    let sd_used = volume_used(app, sd);
    let profile = app.config.settings.active_profile();
    let internal_cap = volume_cap(
        app,
        internal,
        internal_used,
        profile.map(|p| p.internal_max_gb).unwrap_or(0.0),
    );
    let sd_cap = volume_cap(
        app,
        sd,
        sd_used,
        profile.map(|p| p.sd_max_gb).unwrap_or(0.0),
    );
    let albums = app
        .report
        .as_ref()
        .and_then(|r| r.plan.as_ref())
        .map(|p| p.source_artists.len())
        .unwrap_or(0);
    let source_bytes = app
        .report
        .as_ref()
        .map(|r| r.source_total_bytes)
        .unwrap_or(0);
    let index_line = app
        .report
        .as_ref()
        .map(|r| sync::catalog_index_line(r, dest_internal, drives.connected))
        .unwrap_or_else(|| "Library index never · Walkman index never".into());
    let excluded = app.config.excluded_albums();
    let mut storage_lines = vec![
        storage_line(
            "Internal",
            internal_used,
            internal_cap,
            volume_file_count(app, internal, catalog::KIND_INTERNAL),
            dest_internal,
        ),
        if app.config.settings.has_sd_slot() {
            storage_line(
                "SD card",
                sd_used,
                sd_cap,
                volume_file_count(app, sd, catalog::KIND_SD),
                !dest_internal && !sd.is_empty(),
            )
        } else {
            Line::from(vec![
                Span::raw(format!("{:<10}", "SD card")),
                Span::styled(
                    "none — an iPod has no card slot",
                    Style::default().fg(Color::DarkGray),
                ),
            ])
        },
        Line::from(vec![
            Span::raw("Source    "),
            Span::styled(
                walkman::human_size(source_bytes),
                Style::default().fg(UI_TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("   {albums} albums")),
        ]),
        Line::from(vec![
            Span::raw("Excluded  "),
            Span::styled(
                if excluded.is_empty() {
                    "none".into()
                } else {
                    format!("{} album(s)", excluded.len())
                },
                Style::default().fg(UI_MUTED),
            ),
        ]),
        Line::from(Span::styled(index_line, Style::default().fg(UI_MUTED))),
    ];
    if dest_internal && sd_used > 0 {
        storage_lines.push(Line::from(Span::styled(
            "SD leftover will be cleared",
            Style::default().fg(UI_YELLOW),
        )));
    }
    if !dest_internal && internal_used > 0 {
        storage_lines.push(Line::from(Span::styled(
            "Internal leftover will be cleared",
            Style::default().fg(UI_YELLOW),
        )));
    }

    let change_lines = sync_change_lines(app);
    let likes_lines = likes_summary_lines(app);
    let scrobble_lines = vec![
        Line::from(Span::styled(
            app.scrobble_note.clone(),
            if app.scrobble_pending > 0 {
                Style::default().fg(UI_GREEN)
            } else {
                Style::default().fg(UI_MUTED)
            },
        )),
        Line::from(vec![
            keycap("6"),
            Span::styled(" upload to ListenBrainz", Style::default().fg(UI_MUTED)),
        ]),
    ];
    let player = player_lines(app);
    let news = update_line(app);

    // Rows: header, Storage | This sync, Menu | (This player, Likes,
    // Scrobbles), footer. The top row is as tall as its longer panel, and
    // both rows split at the same column, so the grid lines up.
    let top_h = storage_lines.len().max(change_lines.len()) as u16 + 2;
    let (player_h, likes_h) = (player.len() as u16 + 2, likes_lines.len() as u16 + 2);
    let storage_p = Paragraph::new(storage_lines).block(panel_block("Storage", UI_LINE));
    let change_p = Paragraph::new(change_lines).block(panel_block("This sync", AMBER));
    let player_p = Paragraph::new(player).block(panel_block("This player", UI_LINE));
    let likes_p = Paragraph::new(likes_lines).block(panel_block("Likes", UI_LINE));
    let scrobble_p = Paragraph::new(scrobble_lines).block(panel_block("Scrobbles", UI_LINE));

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h + u16::from(news.is_some())),
            Constraint::Length(if narrow { top_h * 2 } else { top_h }),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);
    draw_header(
        frame,
        Rect {
            height: if header_h >= badge::ROWS { header_h } else { 1 },
            ..rows[0]
        },
        app,
    );
    if let Some((news, act)) = news {
        let line = Line::from(vec![
            Span::styled(format!(" ● {news}   "), Style::default().fg(AMBER)),
            keycap("u"),
            Span::styled(format!(" {act}"), Style::default().fg(UI_MUTED)),
        ]);
        let row = Rect {
            y: rows[0].y + header_h,
            height: 1,
            ..rows[0]
        };
        frame.render_widget(Paragraph::new(line), row);
    }
    let menu_area = if narrow {
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[1]);
        frame.render_widget(storage_p, stacked[0]);
        frame.render_widget(change_p, stacked[1]);
        rows[2]
    } else {
        let split = [Constraint::Percentage(50), Constraint::Percentage(50)];
        let top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(split)
            .split(rows[1]);
        frame.render_widget(storage_p, top[0]);
        frame.render_widget(change_p, top[1]);
        let lower = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(split)
            .split(rows[2]);
        let right = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(player_h),
                Constraint::Length(likes_h),
                Constraint::Min(4),
            ])
            .split(lower[1]);
        frame.render_widget(player_p, right[0]);
        frame.render_widget(likes_p, right[1]);
        frame.render_widget(scrobble_p, right[2]);
        lower[0]
    };

    // a heading above each group; the selection still counts menu items only
    let mut items: Vec<ListItem> = Vec::new();
    let mut selected_row = 0;
    let mut selected_enabled = true;
    let mut group = "";
    for (i, (k, label, action, g)) in ACTIONS.iter().enumerate() {
        if *g != group {
            group = g;
            items.push(ListItem::new(Line::from(Span::styled(
                format!(" {g}"),
                Style::default().fg(UI_GROUP),
            ))));
        }
        let enabled = action_enabled(&app.config, action);
        if i == app.menu {
            selected_row = items.len();
            selected_enabled = enabled;
        }
        let style = menu_item_style(i == app.menu, enabled);
        items.push(ListItem::new(Line::from(vec![Span::styled(
            format!("   {k}  {label}"),
            style,
        )])));
    }
    let mut state = ListState::default();
    state.select(Some(selected_row));
    frame.render_stateful_widget(
        List::new(items)
            .block(panel_block("Menu", UI_LINE).padding(Padding::ZERO))
            // the whole row lights up, as in the design
            .highlight_style(menu_item_style(true, selected_enabled))
            .highlight_symbol("▸"),
        menu_area,
        &mut state,
    );

    draw_dashboard_footer(frame, rows[3], app);
}

/// This player's podcasts in numbers, read when the plan or the choice
/// changes, not on every frame.
struct PodcastNote {
    followed: usize,
    /// Followed podcasts with a rule for this player.
    on: usize,
    /// Episodes new since their podcast was last opened.
    fresh: usize,
    /// Episodes chosen: on the player after a sync.
    chosen: usize,
    add: Vec<PreviewRow>,
    remove: Vec<PreviewRow>,
    add_bytes: u64,
    /// Whether a sync puts podcasts on this player.
    synced: bool,
}

impl PodcastNote {
    fn of(s: &crate::podcast::screen::PodcastScreen) -> Self {
        use crate::podcast::rules::Action;
        let mut note = Self {
            followed: s.store.podcasts.len(),
            on: s
                .store
                .podcasts
                .iter()
                .filter(|p| s.rule_of(&p.id).is_some())
                .count(),
            fresh: s.episodes.iter().filter(|e| s.is_fresh(e)).count(),
            chosen: 0,
            add: Vec::new(),
            remove: Vec::new(),
            add_bytes: s.changes(None).0,
            synced: s.player.not_synced.is_empty(),
        };
        for (e, d) in s.episodes.iter().zip(&s.decided) {
            let Some(d) = d else { continue };
            if matches!(d.action, Action::Add | Action::Keep) {
                note.chosen += 1;
            }
            let (sign, rows) = match d.action {
                Action::Add => ("+", &mut note.add),
                Action::Remove => ("−", &mut note.remove),
                _ => continue,
            };
            rows.push(PreviewRow {
                sign,
                name: format!("{} · {}", e.title, s.title_of(&e.show)),
                count: walkman::human_size(d.bytes),
                why: d.why.text().into(),
            });
        }
        note
    }

    fn line(&self) -> Line<'static> {
        let mut spans = vec![Span::raw("Podcasts  ")];
        if self.synced {
            spans.extend([
                Span::styled(
                    format!("+{}", self.add.len()),
                    Style::default().fg(UI_GREEN),
                ),
                Span::raw(" add   "),
                Span::styled(
                    format!("−{}", self.remove.len()),
                    Style::default().fg(UI_RED),
                ),
                Span::raw(" remove"),
            ]);
        } else {
            spans.push(Span::raw(format!(
                "{} episode{} chosen",
                self.chosen,
                if self.chosen == 1 { "" } else { "s" }
            )));
            spans.push(Span::styled(
                " · not synced yet",
                Style::default().fg(UI_YELLOW),
            ));
        }
        if self.fresh > 0 {
            spans.push(Span::styled(
                format!(" · {} new", self.fresh),
                Style::default().fg(UI_GREEN),
            ));
        }
        Line::from(spans)
    }

    /// The Preview's group; podcasts are not in its album or file counts.
    fn group(&self) -> Option<PreviewGroup> {
        if self.add.is_empty() && self.remove.is_empty() {
            return None;
        }
        // as many of each as fit, so a long list going on can't hide the
        // episodes coming off
        let half = PREVIEW_ROWS / 2;
        let removed = self
            .remove
            .len()
            .min(half.max(PREVIEW_ROWS.saturating_sub(self.add.len())));
        let added = self.add.len().min(PREVIEW_ROWS - removed);
        let mut rows = self.add[..added].to_vec();
        rows.extend_from_slice(&self.remove[..removed]);
        let more = self.add.len() + self.remove.len() - rows.len();
        if more > 0 {
            rows.push(PreviewRow {
                sign: "…",
                name: format!("{more} more episodes"),
                count: String::new(),
                why: String::new(),
            });
        }
        Some(PreviewGroup {
            title: format!(
                "Podcasts{}  +{} · −{} · {}",
                if self.synced { "" } else { " (not synced yet)" },
                self.add.len(),
                self.remove.len(),
                walkman::human_size(self.add_bytes)
            ),
            color: theme::AMBER,
            rows,
        })
    }
}

fn sync_change_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines = music_change_lines(app);
    if let Some(note) = &app.podcast_note {
        // under the music, which comes first or second
        let at = lines.len().min(2);
        lines.insert(at, note.line());
    }
    lines
}

fn music_change_lines(app: &App) -> Vec<Line<'static>> {
    if !app.plan_shown {
        return vec![
            Line::from(Span::styled(
                "No changes yet",
                Style::default().fg(UI_MUTED),
            )),
            music_line(app),
            Line::from(vec![
                Span::styled("Preview with ", Style::default().fg(UI_MUTED)),
                keycap("2"),
                Span::styled(" or choose music with ", Style::default().fg(UI_MUTED)),
                keycap("4"),
            ]),
        ];
    }
    let Some(report) = &app.report else {
        return vec![
            Line::from(Span::styled(
                "no scan yet — press r",
                Style::default().fg(UI_MUTED),
            )),
            music_line(app),
        ];
    };
    let Some(plan) = &report.plan else {
        return vec![
            Line::from(Span::styled(
                if report.blocked.is_empty() {
                    "no plan — press r".to_string()
                } else {
                    report.blocked.clone()
                },
                Style::default().fg(UI_MUTED),
            )),
            music_line(app),
        ];
    };
    let Some(diff) = app.plan_diff() else {
        return Vec::new();
    };
    let additions = diff.added.len();
    let modified = diff.modified.len();
    let deletions = diff.removed.len();
    let net = additions as i64 - deletions as i64;
    let net_size = diff.net_bytes();
    let jobs = diff.add_files() as usize;
    let remove_files = diff.remove_files() as usize;

    let label = |t: &str| Span::raw(format!("{t:<10}"));
    let mut lines = vec![
        Line::from(vec![
            label("Albums"),
            Span::styled(format!("+{additions}"), Style::default().fg(UI_GREEN)),
            Span::raw(" add   "),
            Span::styled(format!("~{modified}"), Style::default().fg(UI_YELLOW)),
            Span::raw(" modify   "),
            Span::styled(format!("−{deletions}"), Style::default().fg(UI_RED)),
            Span::raw(" remove"),
        ]),
        music_line(app),
        Line::from(vec![
            label("Files"),
            Span::styled(
                jobs.to_string(),
                Style::default().fg(UI_GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" to copy · "),
            Span::styled(
                remove_files.to_string(),
                Style::default().fg(UI_RED).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" to remove"),
        ]),
    ];
    let net = format!(
        "net {}{} ({}{} albums)",
        if net_size >= 0 { "+" } else { "−" },
        walkman::human_size(net_size.unsigned_abs()),
        if net >= 0 { "+" } else { "" },
        net
    );
    let drives = app.drives.view();
    let held = report
        .device_scans
        .get(&drives.dest)
        .map(|s| s.total_size())
        .unwrap_or(0);
    let free = || Some(drives.space(&drives.dest)?.1);
    let budget = app
        .config
        .budget_bytes(drives.dest_is_internal(), held, free);
    let planned = source_planned_bytes(plan);
    lines.push(Line::from(vec![
        label("Size"),
        Span::styled(
            if budget > 0 {
                format!(
                    "{} of {} · {net}",
                    walkman::human_size(planned),
                    walkman::human_size(budget)
                )
            } else {
                format!("{} · {net}", walkman::human_size(planned))
            },
            Style::default().fg(UI_MUTED),
        ),
    ]));
    lines.push(Line::from(vec![
        label("Playlists"),
        Span::styled(
            format!("{} placed", plan.playlist.len()),
            Style::default().fg(UI_MUTED),
        ),
    ]));
    if budget > 0 && planned > budget {
        lines.push(Line::from(Span::styled(
            format!(
                "OVERFLOW short {}",
                walkman::human_size(planned.saturating_sub(budget))
            ),
            Style::default().fg(UI_RED).add_modifier(Modifier::BOLD),
        )));
    }
    lines
}

/// "Music     whole library   4 choose", or the chosen music in amber.
fn music_line(app: &App) -> Line<'static> {
    let sel = app.config.selection();
    Line::from(vec![
        Span::raw("Music     "),
        Span::styled(
            if sel.is_default() {
                sel.summary()
            } else {
                format!(
                    "only chosen — {}",
                    sel.summary().trim_start_matches("chosen: ")
                )
            },
            if sel.is_default() {
                Style::default()
            } else {
                Style::default().fg(AMBER)
            },
        ),
        Span::styled("   4 choose", Style::default().fg(UI_MUTED)),
    ])
}

fn source_planned_bytes(plan: &sync::LibraryPlan) -> u64 {
    plan.assignments
        .keys()
        .map(|name| {
            plan.source_files
                .get(name)
                .map(|v| v.iter().map(|e| e.size).sum::<u64>())
                .unwrap_or(0)
        })
        .sum::<u64>()
        // files chosen one by one (selection, sample, playlist tracks)
        + plan.extra_files.iter().map(|e| e.size).sum::<u64>()
}

fn likes_summary_lines(app: &App) -> Vec<Line<'static>> {
    let Some(plan) = &app.likes_plan else {
        return vec![
            Line::from(Span::styled(
                "not loaded — open Likes (5)",
                Style::default().fg(UI_MUTED),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "device ⇄ ListenBrainz ⇄ MusicBee",
                Style::default().fg(UI_MUTED),
            )),
        ];
    };
    let mut lines = vec![Line::from(format!(
        "Merged    {} liked track(s)",
        plan.desired.len()
    ))];
    for name in ["device", "listenbrainz", "musicbee"] {
        let view = plan.views.get(name);
        let sink = plan.sinks.get(name);
        let available = view.map(|v| v.available).unwrap_or(false);
        let count = view.map(|v| v.count()).unwrap_or(0);
        let mut spans = vec![
            Span::styled(
                if available { "ok " } else { "-- " },
                if available {
                    Style::default().fg(UI_GREEN)
                } else {
                    Style::default().fg(UI_MUTED)
                },
            ),
            Span::raw(format!("{name:<9} {count:>4}")),
        ];
        if let Some(sink) = sink {
            if available && sink.enabled && (!sink.add.is_empty() || !sink.remove.is_empty()) {
                spans.push(Span::styled(
                    format!("  +{}", sink.add.len()),
                    Style::default().fg(UI_GREEN),
                ));
                spans.push(Span::styled(
                    format!(" -{}", sink.remove.len()),
                    Style::default().fg(UI_RED),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    let on_device: usize = plan.playlist.values().map(|p| p.len()).sum();
    lines.push(Line::from(format!(
        "Playlist  {on_device} track(s) on the Walkman"
    )));
    lines
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);
    draw_page_header(frame, chunks[0], app, "Settings", &player_kind_label(app));
    if let Some(loaded) = &app.page.loaded {
        settings::draw(frame, chunks[2], &app.page, loaded);
    }
    let keys = [
        ("↑↓", "move"),
        ("←→", "section"),
        ("⏎", "change"),
        ("/", "search"),
        ("esc", "back"),
    ];
    // a message too long for beside the keys gets the row above the list
    let used: usize = keys
        .iter()
        .flat_map(|(k, l)| theme::hint(k, l))
        .map(|s| s.width())
        .sum();
    let fits = Line::raw(app.toast.as_str()).width() + used < area.width as usize;
    if !fits {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("  {}", app.toast),
                Style::default().fg(theme::AMBER),
            )),
            chunks[1],
        );
    }
    theme::footer(frame, chunks[3], &keys, if fits { &app.toast } else { "" });
}

/// The Preview screen: what a sync would change, grouped by why.
#[derive(Clone, Debug, Default)]
struct PreviewPage {
    add: u32,
    modify: u32,
    remove: u32,
    groups: Vec<PreviewGroup>,
}

#[derive(Clone, Debug)]
struct PreviewGroup {
    title: String,
    color: Color,
    rows: Vec<PreviewRow>,
}

#[derive(Clone, Debug)]
struct PreviewRow {
    sign: &'static str,
    name: String,
    count: String,
    why: String,
}

/// Rows a Preview group lists before "… N more".
const PREVIEW_ROWS: usize = 8;

fn tracks_word(n: u32) -> String {
    format!("{n} track{}", if n == 1 { "" } else { "s" })
}

/// Why the chosen files in an album are on the player, in a few words.
fn reason_label(reasons: &BTreeMap<String, usize>, chosen: bool) -> String {
    let own: Vec<(&String, &usize)> = reasons
        .iter()
        .filter(|(r, _)| !r.contains("playlist “"))
        .collect();
    match own.as_slice() {
        [] if chosen => "chosen".into(),
        [] => "new in the library".into(),
        [(r, _)] => (*r).clone(),
        many if many.iter().all(|(r, _)| r.starts_with("track ")) => {
            format!(
                "{} track rules",
                many.iter().map(|(_, n)| **n).sum::<usize>()
            )
        }
        [(r, _), rest @ ..] => format!("{r} + {} more rules", rest.len()),
    }
}

/// Why an album on the player is no longer wanted there.
fn removal_reason(sel: &crate::selection::Selection, album: &str, chosen: bool) -> String {
    use crate::selection::Rule;
    let fold = storage::fold_rel(album);
    let artist = fold.split('/').next().unwrap_or("").to_string();
    for rule in &sel.exclude {
        match rule {
            Rule::Album { album } if storage::fold_rel(album) == fold => {
                return "excluded album".into()
            }
            Rule::Artist { artist: a } if storage::fold_rel(a) == artist => {
                return format!("excluded artist {a}")
            }
            Rule::Track { track, .. }
                if storage::fold_rel(track).starts_with(&format!("{fold}/")) =>
            {
                return "excluded track".into()
            }
            _ => {}
        }
    }
    if chosen {
        "not in any rule".into()
    } else {
        "no longer in the library".into()
    }
}

/// Group a plan's changes by why they happen: newly chosen, pulled in by
/// playlists, changed, no longer chosen, and what is kept or not copied.
fn preview_from(
    diff: &sync::PlanDiff,
    why: &HashMap<String, String>,
    sel: &crate::selection::Selection,
) -> PreviewPage {
    let chosen = !sel.is_default();
    let reasons_in = |album: &str| {
        let prefix = format!("{}/", storage::fold_rel(album));
        let mut m: BTreeMap<String, usize> = BTreeMap::new();
        for (rel, r) in why {
            if rel.starts_with(&prefix) {
                *m.entry(r.clone()).or_default() += 1;
            }
        }
        m
    };
    let more = |rows: &mut Vec<PreviewRow>, total: usize, what: &str| {
        if total > PREVIEW_ROWS {
            rows.truncate(PREVIEW_ROWS);
            rows.push(PreviewRow {
                sign: "…",
                name: format!("{} more {what}", total - PREVIEW_ROWS),
                count: String::new(),
                why: String::new(),
            });
        }
    };

    let mut page = PreviewPage {
        add: diff.add_files(),
        remove: diff.remove_files(),
        ..PreviewPage::default()
    };
    let (mut new_rows, mut new_n, mut new_b) = (Vec::new(), 0u32, 0u64);
    // playlist -> (tracks, albums, bytes)
    let mut pulled: BTreeMap<String, (u32, u32, u64)> = BTreeMap::new();
    for album in &diff.added {
        let reasons = reasons_in(&album.name);
        if !reasons.is_empty() && reasons.keys().all(|r| r.contains("playlist “")) {
            let n = reasons.len() as u64;
            for (r, count) in &reasons {
                let e = pulled.entry(r.clone()).or_default();
                e.0 += (*count as u32).min(album.add_files);
                e.1 += 1;
                e.2 += album.add_bytes / n;
            }
            continue;
        }
        new_n += album.add_files;
        new_b += album.add_bytes;
        new_rows.push(PreviewRow {
            sign: "+",
            name: album.name.clone(),
            count: tracks_word(album.add_files),
            why: reason_label(&reasons, chosen),
        });
    }
    if !new_rows.is_empty() {
        let total = new_rows.len();
        more(&mut new_rows, total, "albums");
        page.groups.push(PreviewGroup {
            title: format!(
                "{}  +{} · {}",
                if chosen { "Newly chosen" } else { "Added" },
                tracks_word(new_n),
                walkman::human_size(new_b)
            ),
            color: theme::AMBER,
            rows: new_rows,
        });
    }
    if !pulled.is_empty() {
        let (n, b) = pulled
            .values()
            .fold((0u32, 0u64), |(n, b), v| (n + v.0, b + v.2));
        let mut rows: Vec<PreviewRow> = pulled
            .iter()
            .map(|(r, (t, a, _))| PreviewRow {
                sign: "+",
                name: format!("{} for {r}", tracks_word(*t)),
                count: String::new(),
                why: format!(
                    "from {a} album{} not chosen",
                    if *a == 1 { "" } else { "s" }
                ),
            })
            .collect();
        let total = rows.len();
        more(&mut rows, total, "playlists");
        page.groups.push(PreviewGroup {
            title: format!(
                "Pulled in by playlists  +{} · {}",
                tracks_word(n),
                walkman::human_size(b)
            ),
            color: theme::AMBER,
            rows,
        });
    }
    if !diff.modified.is_empty() {
        page.modify = diff.modified.iter().map(|a| a.add_files).sum();
        let mut rows: Vec<PreviewRow> = diff
            .modified
            .iter()
            .map(|a| PreviewRow {
                sign: "~",
                name: a.name.clone(),
                count: tracks_word(a.add_files.max(a.remove_files)),
                why: "changed in the library".into(),
            })
            .collect();
        let total = rows.len();
        more(&mut rows, total, "albums");
        page.groups.push(PreviewGroup {
            title: format!("Changed  ~{}", tracks_word(page.modify)),
            color: theme::YELLOW,
            rows,
        });
    }
    if !diff.removed.is_empty() {
        let (n, b) = diff.removed.iter().fold((0u32, 0u64), |(n, b), a| {
            (n + a.remove_files, b + a.remove_bytes)
        });
        let mut rows: Vec<PreviewRow> = diff
            .removed
            .iter()
            .map(|a| PreviewRow {
                sign: "−",
                name: a.name.clone(),
                count: tracks_word(a.remove_files),
                why: removal_reason(sel, &a.name, chosen),
            })
            .collect();
        let total = rows.len();
        more(&mut rows, total, "albums");
        page.groups.push(PreviewGroup {
            title: format!(
                "{}  −{} · {}",
                if chosen {
                    "No longer chosen"
                } else {
                    "Removed"
                },
                tracks_word(n),
                walkman::human_size(b)
            ),
            color: theme::RED,
            rows,
        });
    }
    // kept, and rules that bring nothing
    let mut kept = Vec::new();
    if chosen {
        for rule in &sel.include {
            let d = rule.describe();
            if !why.values().any(|w| *w == d) {
                kept.push(PreviewRow {
                    sign: "·",
                    name: format!("rule chooses nothing: {d}"),
                    count: String::new(),
                    why: String::new(),
                });
            }
        }
    }
    kept.push(PreviewRow {
        sign: "·",
        name: format!(
            "{} files already on the player stay as they are ({})",
            diff.unchanged,
            walkman::human_size(diff.unchanged_bytes)
        ),
        count: String::new(),
        why: String::new(),
    });
    if diff.moved > 0 {
        kept.push(PreviewRow {
            sign: "·",
            name: format!(
                "{} moved or renamed in the library: renamed on the player, not copied again",
                tracks_word(diff.moved)
            ),
            count: String::new(),
            why: String::new(),
        });
    }
    page.groups.push(PreviewGroup {
        title: "Kept / not copied".into(),
        color: UI_MUTED,
        rows: kept,
    });
    page
}

/// The shrink confirm's explanation.
fn shrink_note(ipod: bool) -> String {
    let what = if ipod {
        "The files and their iTunesDB entries are removed from the iPod"
    } else {
        "The files are removed from the player"
    };
    format!("Your choice for this player drops more than 10% of what's on it. {what}; your library is not touched, and ListenBrainz keeps your play counts.")
}

/// The title row of a screen past the menu, with the player status on the right.
fn draw_page_header(frame: &mut Frame, area: Rect, app: &App, name: &str, detail: &str) {
    let title = theme::page_title(name, detail);
    let status = header(app);
    let room = title.width() + status.width() + 2 <= area.width as usize;
    frame.render_widget(Paragraph::new(title), area);
    if room {
        frame.render_widget(Paragraph::new(status).alignment(Alignment::Right), area);
    }
}

fn player_kind_label(app: &App) -> String {
    let profile = app.config.settings.active_profile();
    let kind = profile.map(|p| p.device_kind.as_str()).unwrap_or_default();
    let firmware = profile
        .filter(|p| p.device_kind == walkman::KIND_IPOD)
        .map(|p| {
            let drives = app.drives.view();
            drives.firmware(&p.internal_drive, &p.ipod_firmware)
        })
        .unwrap_or_default();
    sprites::device_label(
        kind,
        profile.map(|p| p.model.as_str()).unwrap_or_default(),
        firmware,
    )
}

/// The Settings value of the iPod firmware row: the saved choice, or what
/// "auto" found on the connected iPod.
fn ipod_firmware_value(config: &AppConfig) -> String {
    let Some(profile) = config
        .settings
        .active_profile()
        .filter(|_| config.is_ipod())
    else {
        return "— (not an iPod)".into();
    };
    let firmware = config
        .ipod_firmware()
        .unwrap_or(crate::ipod::Firmware::Stock);
    if crate::ipod::Firmware::parse_setting(&profile.ipod_firmware).is_some() {
        return firmware.name().into();
    }
    if !config.dest_is_connected() {
        return "auto (iPod not connected)".into();
    }
    let root = walkman::ipod_volume_of(&profile.internal_drive);
    let version = crate::ipod::device::rockbox_info(&root)
        .map(|i| i.version)
        .filter(|v| {
            !v.is_empty()
                && firmware != crate::ipod::Firmware::Stock
                && firmware != crate::ipod::Firmware::RepriseOs
        })
        .map(|v| format!(" {v}"))
        .unwrap_or_default();
    format!(
        "auto — {}{version} detected, music in {}",
        firmware.label(),
        firmware.music_folder()
    )
}

fn draw_preview(frame: &mut Frame, area: Rect, app: &App) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);
    let Some(page) = &app.preview else { return };
    frame.render_widget(
        Paragraph::new(theme::page_title("Preview", &player_kind_label(app))),
        rows[0],
    );
    let counts = Line::from(vec![
        Span::styled(format!("+{} add", page.add), Style::default().fg(UI_GREEN)),
        Span::raw("   "),
        Span::styled(
            format!("~{} modify", page.modify),
            Style::default().fg(UI_YELLOW),
        ),
        Span::raw("   "),
        Span::styled(
            format!("−{} remove ", page.remove),
            Style::default().fg(UI_RED),
        ),
    ]);
    frame.render_widget(Paragraph::new(counts).alignment(Alignment::Right), rows[0]);

    // the groups, one panel each; ↑↓ scrolls by group
    let body = rows[2];
    let width = body.width.saturating_sub(4) as usize;
    let w_name = (width * 45 / 100).max(20);
    let w_count = 12;
    let mut y = body.y;
    let first = app.scroll.min(page.groups.len().saturating_sub(1));
    for group in page.groups.iter().skip(first) {
        let left = body.y + body.height - y;
        if left < 3 {
            break;
        }
        let h = (group.rows.len() as u16 + 2).min(left);
        let lines: Vec<Line> = group
            .rows
            .iter()
            .map(|r| {
                let sign_color = match r.sign {
                    "+" => UI_GREEN,
                    "−" => UI_RED,
                    "~" => UI_YELLOW,
                    _ => UI_MUTED,
                };
                let muted = matches!(r.sign, "·" | "…");
                let name_style = if muted {
                    Style::default().fg(UI_MUTED)
                } else {
                    Style::default()
                };
                let name = if r.why.is_empty() && r.count.is_empty() {
                    r.name.clone()
                } else {
                    pad_cut(&r.name, w_name)
                };
                Line::from(vec![
                    Span::styled(
                        format!("{} ", r.sign),
                        Style::default().fg(sign_color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(name, name_style),
                    Span::styled(
                        if r.count.is_empty() {
                            String::new()
                        } else {
                            format!("{:>w_count$}   ", r.count)
                        },
                        Style::default().fg(UI_MUTED),
                    ),
                    Span::styled(r.why.clone(), Style::default().fg(UI_MUTED)),
                ])
            })
            .collect();
        let block = theme::panel("", UI_LINE).title(Span::styled(
            format!(" {} ", group.title),
            Style::default()
                .fg(group.color)
                .add_modifier(Modifier::BOLD),
        ));
        frame.render_widget(
            Paragraph::new(lines).block(block),
            Rect {
                y,
                height: h,
                ..body
            },
        );
        y += h;
    }
    let mut keys = vec![
        ("1", "sync"),
        ("r", "refresh"),
        ("↑↓", "scroll"),
        ("esc", "back to the menu"),
    ];
    if first + 1 >= page.groups.len() {
        keys.retain(|k| k.0 != "↑↓");
    }
    theme::footer(frame, rows[3], &keys, &app.toast);
}

/// `s` padded or cut to `w` columns.
fn pad_cut(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n > w {
        let mut out: String = s.chars().take(w.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

fn draw_text(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);
    let (name, detail) = app
        .text_title
        .split_once(" — ")
        .unwrap_or((app.text_title.as_str(), ""));
    draw_page_header(frame, chunks[0], app, name, detail);
    let start = app.scroll.min(app.text_rows.len().saturating_sub(1));
    let body: Vec<Line> = app.text_rows[start..]
        .iter()
        .map(|s| tagged_line(s))
        .collect();
    frame.render_widget(
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .block(theme::panel("", UI_LINE)),
        chunks[2],
    );
    theme::footer(
        frame,
        chunks[3],
        &[("↑↓", "scroll"), ("esc", "back to the menu")],
        &app.toast,
    );
}

fn draw_podcasts(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(screen) = &app.podcasts {
        let mut covers =
            crate::podcast::draw::CoverSpots::new(IMAGE_PROTOCOL.get().map(|_| CELL_ASPECT.get()));
        crate::podcast::draw::draw(frame, area, screen, &mut covers);
        COVERS.set(covers.placed);
        // a popup can reach the first row of a low terminal
        let popup = !matches!(screen.overlay, crate::podcast::screen::Overlay::None);
        if !popup || area.height >= 32 {
            draw_status(frame, area, app);
        }
    }
}

fn draw_picker(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(picker) = &app.picker {
        crate::picker::draw(frame, area, picker);
    }
    draw_status(frame, area, app);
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

fn draw_likes(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);
    draw_page_header(
        frame,
        chunks[0],
        app,
        "Likes",
        "device ⇄ ListenBrainz ⇄ MusicBee",
    );
    let rows = app
        .likes_plan
        .as_ref()
        .map(likes_rows)
        .unwrap_or_else(|| vec!["not loaded".into()]);
    let start = app.likes_idx.min(rows.len().saturating_sub(1));
    let lines: Vec<Line> = rows[start..].iter().map(|s| tagged_line(s)).collect();
    frame.render_widget(
        Paragraph::new(lines).block(theme::panel("", UI_LINE)),
        chunks[2],
    );
    theme::footer(
        frame,
        chunks[3],
        &[
            ("a", "apply"),
            ("d", "dry run"),
            ("r", "reload"),
            ("c", "conflict"),
            ("esc", "back to the menu"),
        ],
        &app.toast,
    );
}

/// One card on the Devices screen: a plugged-in player, or a saved one that is not.
#[derive(Clone, Debug)]
struct DeviceEntry {
    key: Option<String>,
    name: String,
    kind: String,
    /// Model the player reports, else the one its profile last saw.
    model: String,
    device: Option<DetectedDevice>,
    active: bool,
    /// The music chosen for it (empty: the whole library).
    music: String,
    /// iPod only: its firmware sub-type for the label (empty: unknown).
    firmware: String,
}

/// Give the active player the music chosen for the player saved as `key`.
/// Returns the copied selection's summary.
fn copy_selection_from(config: &mut AppConfig, key: &str) -> Option<String> {
    let selection = config.settings.devices.get(key)?.selection.clone();
    let summary = selection.summary();
    config.settings.active_profile_mut().selection = selection;
    Some(summary)
}

fn active_name(profile: &walkman::DeviceProfile) -> String {
    if profile.name.is_empty() {
        "this player".into()
    } else {
        profile.name.clone()
    }
}

fn music_badge(profile: Option<&walkman::DeviceProfile>) -> String {
    profile
        .filter(|p| !p.selection.is_default())
        .map(|p| p.selection.summary())
        .unwrap_or_default()
}

/// Plugged-in players first (in detection order), then saved players that are
/// not connected.
fn device_entries(config: &AppConfig, drives: &DriveView) -> Vec<DeviceEntry> {
    let settings = &config.settings;
    let mut entries = Vec::new();
    let mut seen = Vec::new();
    for device in &config.detected {
        let key = device.profile_key(settings);
        let profile = key.as_ref().and_then(|k| settings.devices.get(k));
        let name = profile
            .map(|p| p.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| device.label.clone());
        // What the plugged-in volumes prove (Cinder or iPod files, Sony's
        // stock ones) beats a stale saved kind; with no proof, as over adb,
        // the profile's kind stands.
        let kind = device.shown_kind(profile.map(|p| p.device_kind.as_str()));
        let firmware = if kind == walkman::KIND_IPOD {
            let setting = profile.map_or("", |p| p.ipod_firmware.as_str());
            drives.firmware(&device.internal, setting).to_string()
        } else {
            String::new()
        };
        let model = if device.model.is_empty() {
            profile.map(|p| p.model.clone()).unwrap_or_default()
        } else {
            device.model.clone()
        };
        if let Some(k) = &key {
            seen.push(k.clone());
        }
        entries.push(DeviceEntry {
            active: key.as_deref() == Some(settings.active_device.as_str()),
            music: music_badge(profile),
            key,
            name,
            kind,
            model,
            firmware,
            device: Some(device.clone()),
        });
    }
    for (key, profile) in &settings.devices {
        if key == walkman::PENDING_DEVICE_ID || seen.contains(key) {
            continue;
        }
        entries.push(DeviceEntry {
            key: Some(key.clone()),
            name: if profile.name.is_empty() {
                key.clone()
            } else {
                profile.name.clone()
            },
            kind: profile.device_kind.clone(),
            model: profile.model.clone(),
            device: None,
            active: *key == settings.active_device,
            music: music_badge(Some(profile)),
            firmware: crate::ipod::Firmware::parse_setting(&profile.ipod_firmware)
                .filter(|_| profile.device_kind == walkman::KIND_IPOD)
                .map(|f| f.short_label().to_string())
                .unwrap_or_default(),
        });
    }
    entries
}

fn kind_accent(kind: &str) -> Color {
    match kind {
        walkman::KIND_IPOD => Color::Rgb(168, 200, 230),
        walkman::KIND_STOCK => Color::Rgb(120, 180, 255),
        walkman::KIND_ANDROID => Color::Rgb(60, 220, 190),
        _ => AMBER,
    }
}

/// Smallest card: borders, the sprite, and six rows of text under it.
const CARD_W: u16 = sprites::MAX_WIDTH as u16 + 4;
const CARD_H: u16 = 2 + (sprites::HEIGHT as u16 / 2) + 6;
/// Tallest picture, in pixels (two per terminal row), when the terminal
/// shows the PNGs; text sprites stop at the hand-drawn art's height.
const SPRITE_MAX: usize = 64;

thread_local! {
    /// The terminal's picture protocol, when `run` found one. Tests and
    /// other terminals draw text sprites.
    static IMAGE_PROTOCOL: std::cell::Cell<Option<crate::termimg::Protocol>> =
        const { std::cell::Cell::new(None) };
    /// A terminal cell's width over its height, in pixels.
    static CELL_ASPECT: std::cell::Cell<f64> = const { std::cell::Cell::new(0.5) };
    /// Player pictures the last frame wants on screen, with their kind and
    /// whether the player is plugged in.
    static PLACEMENTS: std::cell::RefCell<Vec<(crate::termimg::Placement, String, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Podcast covers the last frame wants on screen, with their PNGs.
    static COVERS: std::cell::RefCell<Vec<(crate::termimg::Placement, Arc<Vec<u8>>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A picture id per player model and state, for the terminal's image cache.
/// `kind` here names the picture (see `sprites::picture`).
fn image_id(kind: &str, connected: bool) -> u32 {
    let model = match kind {
        walkman::KIND_IPOD => 0,
        walkman::KIND_STOCK => 2,
        walkman::KIND_ANDROID => 3,
        _ => 1,
    };
    1 + model * 2 + u32::from(connected)
}

/// `(sprite pixel height, card width, card height)` for `n` players in
/// `area`, or `None` when even the smallest cards don't fit.
///
/// With `pictures` (the terminal shows the PNGs), the biggest picture up to
/// `SPRITE_MAX` that still shows as many players per page as the smallest
/// cards would. Text sprites come in the two hand-drawn sizes: the large
/// art when at least four players (or all of them) still fit on a page,
/// else the small.
fn card_layout(area: Rect, n: usize, pictures: bool) -> Option<(usize, u16, u16)> {
    let size = |px: usize| (sprites::max_width(px) as u16 + 4, 2 + px as u16 / 2 + 6);
    let page = |(w, h): (u16, u16)| (area.width / w) as usize * (area.height / h) as usize;
    let base = (CARD_W, CARD_H);
    debug_assert_eq!(base, size(sprites::HEIGHT));
    if area.width < base.0 || area.height < base.1 {
        return None;
    }
    let all = n.min(page(base)).max(1);
    let sizes: Vec<usize> = if pictures {
        (sprites::HEIGHT..=SPRITE_MAX).rev().step_by(2).collect()
    } else {
        vec![sprites::ART_HEIGHT, sprites::HEIGHT]
    };
    let want = if pictures { all } else { all.min(4) };
    sizes
        .into_iter()
        .map(|px| (px, size(px)))
        .find(|(px, s)| *px == sprites::HEIGHT || page(*s) >= want)
        .map(|(px, (w, h))| (px, w, h))
}

struct SpriteView<'a> {
    kind: &'a str,
    connected: bool,
    /// Sprite height in pixels (two per terminal row).
    height: usize,
}

impl Widget for SpriteView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let (width, cells) = sprites::cells(self.kind, self.connected, self.height);
        let w = width as u16;
        let h = (cells.len() / width.max(1)) as u16;
        if area.width < w || area.height < h {
            return;
        }
        let ox = area.x + (area.width - w) / 2;
        for y in 0..h {
            for x in 0..w {
                let cell = cells[(y * w + x) as usize];
                let rgb = |c: sprites::Rgb| Color::Rgb(c.0, c.1, c.2);
                let (ch, style) = match (cell.top, cell.bottom) {
                    (None, None) => continue,
                    (Some(t), None) => ('▀', Style::default().fg(rgb(t))),
                    (None, Some(b)) => ('▄', Style::default().fg(rgb(b))),
                    // Same colour top and bottom: a space on that background
                    // fills the whole cell, where `▀` leaves a stripe in
                    // terminals with extra line spacing.
                    (Some(t), Some(b)) if t == b => (' ', Style::default().bg(rgb(t))),
                    (Some(t), Some(b)) => ('▀', Style::default().fg(rgb(t)).bg(rgb(b))),
                };
                let dest = &mut buf[(ox + x, area.y + y)];
                dest.set_char(ch);
                dest.set_style(style);
            }
        }
    }
}

/// Where a player is mounted, short enough for a card: the volume, not the
/// music folder (`/Volumes/WALKMAN`, `E:\`, `adb 0123456`).
fn short_mount(path: &str) -> String {
    for scheme in ["adb://", "mtp://"] {
        if let Some(rest) = path.strip_prefix(scheme) {
            let id = rest.split('/').next().unwrap_or(rest);
            return format!("{} {id}", &scheme[..3]);
        }
    }
    let root = walkman::volume_root(path);
    if root.is_empty() {
        path.to_string()
    } else {
        root
    }
}

fn fit(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let tail: String = text.chars().skip(count - keep).collect();
    format!("…{tail}")
}

fn device_card_lines(entry: &DeviceEntry, width: usize) -> Vec<Line<'static>> {
    let mut name = entry.name.clone();
    if entry.active {
        name.push_str(" ●");
    }
    let name_style = if entry.active {
        Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let (mount, space) = match &entry.device {
        Some(d) => {
            let path = if d.internal.is_empty() {
                &d.sd
            } else {
                &d.internal
            };
            let mut mount = short_mount(path);
            if !d.internal.is_empty() && !d.sd.is_empty() {
                mount.push_str(" + SD");
            }
            let space = if d.total > 0 {
                let used = d.total.saturating_sub(d.free) as f64 / d.total as f64;
                format!("{} {} free", bar(used, 8), walkman::human_size(d.free))
            } else {
                String::new()
            };
            (mount, space)
        }
        None => ("not connected".to_string(), String::new()),
    };
    let dim = if entry.device.is_some() {
        Color::Gray
    } else {
        Color::DarkGray
    };
    vec![
        Line::from(Span::styled(fit(&name, width), name_style)),
        Line::from(Span::styled(
            sprites::device_label(&entry.kind, &entry.model, &entry.firmware),
            Style::default().fg(if entry.device.is_some() {
                kind_accent(&entry.kind)
            } else {
                Color::DarkGray
            }),
        )),
        Line::from(Span::styled(fit(&mount, width), Style::default().fg(dim))),
        Line::from(Span::styled(fit(&space, width), Style::default().fg(dim))),
        if entry.music.is_empty() {
            Line::from(Span::styled(
                "♪ whole library",
                Style::default().fg(Color::DarkGray),
            ))
        } else {
            Line::from(Span::styled(
                cut(&format!("♪ {}", entry.music), width),
                Style::default().fg(AMBER),
            ))
        },
    ]
}

/// The start of `text`, cut to `width` with an ellipsis.
fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn draw_devices(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);
    draw_header(frame, chunks[0], app);
    let entries = device_entries(&app.config, app.drives.view());
    let plugged = entries.iter().filter(|e| e.device.is_some()).count();
    let block = Block::default()
        .title(format!(
            " Players — {plugged} connected, {} saved ",
            entries.len() - plugged
        ))
        .borders(Borders::ALL);
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);
    let hint = " ←→ move   ⏎ use this player   c copy its music here   r rescan   esc back";
    let hint = if app.toast.is_empty() {
        Line::from(hint)
    } else {
        Line::from(vec![
            Span::raw(hint),
            Span::styled(format!("   {}", app.toast), Style::default().fg(AMBER)),
        ])
    };
    frame.render_widget(Paragraph::new(hint), chunks[2]);
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new("No players found. Plug in a Walkman or iPod and press r."),
            inner,
        );
        return;
    }
    let selected = app.devices_idx.min(entries.len() - 1);
    // Pictures only when the Devices screen is on top: never under a dialog.
    let pictures = IMAGE_PROTOCOL.get().is_some() && app.screen == Screen::Devices;
    let Some((sprite_px, card_w, card_h)) = card_layout(inner, entries.len(), pictures) else {
        // Too small for sprites: one line per player.
        let lines: Vec<Line> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let icon = if e.kind == walkman::KIND_IPOD {
                    "◉"
                } else {
                    "▮"
                };
                let marker = if i == selected { "▸ " } else { "  " };
                Line::from(vec![
                    Span::raw(marker),
                    Span::styled(
                        format!("{icon} "),
                        Style::default().fg(if e.device.is_some() {
                            kind_accent(&e.kind)
                        } else {
                            Color::DarkGray
                        }),
                    ),
                    Span::styled(
                        format!("{}{}  ", e.name, if e.active { " ●" } else { "" }),
                        if i == selected {
                            Style::default().fg(Color::Cyan)
                        } else {
                            Style::default()
                        },
                    ),
                    Span::styled(
                        sprites::device_label(&e.kind, &e.model, &e.firmware),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };
    let cols = (inner.width / card_w).max(1) as usize;
    let rows = (inner.height / card_h).max(1) as usize;
    let page = cols * rows;
    let start = (selected / page) * page;
    for (slot, (i, entry)) in entries
        .iter()
        .enumerate()
        .skip(start)
        .take(page)
        .enumerate()
    {
        let col = (slot % cols) as u16;
        let row = (slot / cols) as u16;
        let card = Rect {
            x: inner.x + col * card_w,
            y: inner.y + row * card_h,
            width: card_w,
            height: card_h,
        };
        let border = if i == selected {
            Style::default().fg(AMBER)
        } else if entry.active {
            Style::default().fg(Color::Green)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let card_block = Block::default().borders(Borders::ALL).border_style(border);
        let body = card_block.inner(card);
        frame.render_widget(card_block, card);
        let sprite_h = sprite_px as u16 / 2;
        let connected = entry.device.is_some();
        let art = sprites::picture(&entry.kind, &entry.model);
        if pictures {
            // The PNG itself, as wide as its shape needs at this height.
            let cols = (f64::from(sprite_h) * sprites::aspect(art) / CELL_ASPECT.get())
                .round()
                .clamp(1.0, f64::from(body.width)) as u16;
            let placement = crate::termimg::Placement {
                image: image_id(art, connected),
                x: body.x + (body.width - cols) / 2,
                y: body.y,
                cols,
                rows: sprite_h,
            };
            PLACEMENTS.with_borrow_mut(|p| p.push((placement, art.to_string(), connected)));
        } else {
            frame.render_widget(
                SpriteView {
                    kind: art,
                    connected,
                    height: sprite_px,
                },
                Rect {
                    height: sprite_h,
                    ..body
                },
            );
        }
        let text = Rect {
            y: body.y + sprite_h + 1,
            height: body.height.saturating_sub(sprite_h + 1),
            ..body
        };
        frame.render_widget(
            Paragraph::new(device_card_lines(entry, text.width as usize)),
            text,
        );
    }
    if entries.len() > page {
        let note = format!(" {}/{} ", selected + 1, entries.len());
        let x = chunks[1].x + chunks[1].width.saturating_sub(note.len() as u16 + 2);
        frame.render_widget(
            Paragraph::new(note),
            Rect {
                x,
                y: chunks[1].y + chunks[1].height - 1,
                width: 8,
                height: 1,
            },
        );
    }
}

/// Whether a secret is set and where, and nothing of what it is.
fn secret_value(creds: &Credentials, field: &str) -> String {
    if !creds.has(field) {
        "(empty)".into()
    } else if let Some(reference) = creds.place.points_to(field) {
        format!("from {reference}")
    } else if creds.place.held.contains_key(field) {
        format!("saved in {}", creds.place.store.name())
    } else {
        "saved".into()
    }
}

/// Settings ▸ Keep secrets in: the store, and how it went last time.
fn store_value(place: &Place) -> String {
    let name = place.store.name();
    match secrets::state(place) {
        _ if place.is_file() => format!("{name}, readable only by you"),
        Some(Err(trouble)) => format!("{name} · {trouble}"),
        Some(Ok(())) => format!("{name} · open until Media Ferry closes"),
        None => format!("{name} · opened when a task needs it"),
    }
}

/// `file`, `keychain`, or `1password`, which may name a vault and an account
/// (`1password Work@team.1password.com`).
fn parse_store(answer: &str) -> Option<(Store, String, String)> {
    let answer = answer.trim();
    let (word, rest) = answer
        .split_once(char::is_whitespace)
        .unwrap_or((answer, ""));
    let (vault, account) = rest.rsplit_once('@').unwrap_or((rest, ""));
    let store = match word.to_lowercase().as_str() {
        "file" => Store::File,
        "keychain" | "keyring" => Store::Keychain,
        "1password" => Store::OnePassword,
        _ => return None,
    };
    if store != Store::OnePassword && !rest.trim().is_empty() {
        return None;
    }
    Some((store, vault.trim().into(), account.trim().into()))
}

/// Typed for a secret: where 1Password has it, not the secret itself.
fn is_reference(typed: &str) -> bool {
    secrets::reference(typed).is_some()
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

/// The title of the task that installs an update.
const UPDATING: &str = "Updating Media Ferry";

fn is_updating(p: &Progress) -> bool {
    p.title == UPDATING
}

/// Indexing tasks show the ferry instead of album art.
fn is_indexing(p: &Progress) -> bool {
    p.title.starts_with("Indexing")
}

/// Applying likes shows the ferry too, carrying album covers.
fn is_likes(p: &Progress) -> bool {
    matches!(p.title.as_str(), "Applying likes" | "Likes dry run")
}

/// Albums the likes ferry carries, at most.
const FERRY_ALBUMS: usize = 24;

/// The covers of the albums with likes to write in `plan`, shrunk for the
/// ferry's barge. Albums without art are left out.
fn liked_covers(source_dir: &str, plan: &likes::Plan) -> Vec<ferry::Cover> {
    plan.liked_albums(FERRY_ALBUMS)
        .iter()
        .filter_map(|rel| art::load_album_art(Path::new(&storage::join(source_dir, &[rel]))))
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
    let (root, rel) = if let Some(rel) = message.strip_prefix("+ ") {
        (&drives.source, rel)
    } else if let Some(rel) = message.strip_prefix("~ ") {
        (&drives.source, rel)
    } else if let Some(rel) = message.strip_prefix("- ") {
        (&drives.dest, rel)
    } else {
        return None;
    };
    let name = Path::new(rel).file_name().and_then(|s| s.to_str())?;
    if !storage::is_audio(name) {
        return None;
    }
    Some(PathBuf::from(storage::join(root, &[rel])))
}

fn prepare_art(app: &App, path: &Path, width: u16, height: u16) {
    if width == 0 || height == 0 {
        return;
    }
    let album = path.parent().unwrap_or(path).to_string_lossy().into_owned();
    let key = (album, width, height);
    {
        let cache = app.art.lock().unwrap();
        if cache.key.as_ref() == Some(&key) {
            return;
        }
    }
    let raster = art::load_album_art(path).map(|img| art::rasterize(&img, width, height));
    let mut cache = app.art.lock().unwrap();
    let new_album = cache.key.as_ref().map(|k| &k.0) != Some(&key.0);
    let old = cache.raster.take();
    cache.prev = if new_album { old } else { None };
    cache.changed_at = new_album.then(Instant::now);
    cache.seed = rain::seed(&key.0);
    cache.key = Some(key);
    cache.raster = raster;
}

struct ArtView<'a> {
    raster: Option<&'a ArtRaster>,
}

impl Widget for ArtView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let Some(raster) = self.raster else {
            let msg = "no artwork";
            if area.width >= msg.len() as u16 && area.height > 0 {
                let x = area.x + (area.width.saturating_sub(msg.len() as u16)) / 2;
                let y = area.y + area.height / 2;
                buf.set_string(x, y, msg, Style::default().fg(Color::DarkGray));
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
                dest.set_style(
                    Style::default()
                        .fg(Color::Rgb(cell.fg.0, cell.fg.1, cell.fg.2))
                        .bg(Color::Rgb(cell.bg.0, cell.bg.1, cell.bg.2)),
                );
            }
        }
    }
}

fn draw_progress(frame: &mut Frame, area: Rect, app: &App) {
    maybe_probe_dest(app);
    let p = app.progress.lock().unwrap().clone();
    let show_dest = p.dest_total > 0;
    let top_h = meter_stack_height(show_dest).min(area.height.saturating_sub(8));
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(4)])
        .split(area);
    let meters = split[0];
    let body = split[1];
    let indexing = is_indexing(&p) || is_likes(&p);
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
    let eta = eta_label(&p);
    let spin = spinner_frame(elapsed_ms(&p));
    let mut title_spans = vec![
        Span::styled(
            format!(" {spin} "),
            Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
        ),
        Span::raw(match is_updating(&p) {
            true => format!("{}  ", p.title),
            false => format!("{}  →  {}  ", p.title, app.config.device_name()),
        }),
    ];
    title_spans.push(Span::styled(
        format!("{} elapsed", walkman::human_elapsed(elapsed_secs(&p))),
        Style::default().fg(Color::Gray),
    ));
    if let Some((text, color)) = &eta {
        title_spans.push(Span::raw("  "));
        title_spans.push(Span::styled(
            text.clone(),
            Style::default().fg(*color).add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(title_spans)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(AMBER)),
        ),
        meter_chunks[0],
    );
    let mut gauge_idx = 1;
    if show_dest {
        let current = live_dest_used(&p);
        let projected = p.dest_projected.min(p.dest_total);
        let inner_width = meter_chunks[1].width.saturating_sub(2).max(8) as usize;
        let overflow = p.dest_projected > p.dest_total;
        let mut title = vec![
            Span::raw(" dest  "),
            Span::styled(
                walkman::human_size(current),
                Style::default().fg(DEST_SOLID).add_modifier(Modifier::BOLD),
            ),
        ];
        if p.dest_projected != current {
            title.push(Span::raw("  →  "));
            title.push(Span::styled(
                walkman::human_size(p.dest_projected.min(p.dest_total)),
                Style::default().fg(if overflow { Color::Red } else { DEST_GHOST }),
            ));
            title.push(Span::raw(" after"));
        }
        title.push(Span::raw("  /  "));
        title.push(Span::styled(
            walkman::human_size(p.dest_total),
            Style::default().fg(Color::DarkGray),
        ));
        if overflow {
            title.push(Span::styled(
                "  OVERFLOW",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(
            Paragraph::new(dest_capacity_line(
                current,
                projected,
                p.dest_total,
                inner_width,
            ))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(title)),
            ),
            meter_chunks[1],
        );
        gauge_idx = 2;
    }
    if p.total == 0 {
        let msg = match doing(&p) {
            none if none.is_empty() => "please wait".to_string(),
            message => message,
        };
        let loader = Line::from(vec![
            Span::styled(
                format!(" {spin}  {msg}  "),
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{} elapsed", walkman::human_elapsed(elapsed_secs(&p))),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(loader).block(
                Block::default()
                    .title(" Loading ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(AMBER)),
            ),
            meter_chunks[gauge_idx],
        );
    } else {
        let ratio = (p.done as f64 / p.total as f64).clamp(0.0, 1.0);
        let label = meter_label(&p);
        let gauge_title = if p.message.is_empty() {
            Line::from("")
        } else {
            tagged_line(&doing(&p))
        };
        frame.render_widget(
            Gauge::default()
                .block(Block::default().borders(Borders::ALL).title(gauge_title))
                .gauge_style(Style::default().fg(AMBER).bg(Color::DarkGray))
                .ratio(ratio)
                .label(label),
            meter_chunks[gauge_idx],
        );
    }
    let recent: Vec<Line> = p
        .lines
        .iter()
        .rev()
        .take(16)
        .rev()
        .map(|s| tagged_line(s))
        .collect();
    frame.render_widget(
        Paragraph::new(recent).block(
            Block::default()
                .title(match is_updating(&p) {
                    true => " recent — esc cancel ",
                    false => " recent — q quit ",
                })
                .borders(Borders::ALL),
        ),
        logs_area,
    );
    if let (Some(art_area), true) = (art_area, indexing) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray));
        let inner = block.inner(art_area);
        frame.render_widget(block, art_area);
        frame.render_widget(
            ferry::Ferry {
                ms: elapsed_ms(&p) as u64,
                cargo: if is_likes(&p) {
                    ferry::Cargo::Covers(&p.covers)
                } else {
                    ferry::Cargo::Crates
                },
            },
            inner,
        );
    } else if let Some(art_area) = art_area {
        let path = current_audio_path(app.drives.view(), &p.message);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray));
        // Album art while files go by; night music for anything else.
        let block = if path.is_some() {
            block.title(" art ")
        } else {
            block
        };
        let inner = block.inner(art_area);
        frame.render_widget(block, art_area);
        if let Some(path) = path {
            prepare_art(app, &path, inner.width, inner.height);
            let cache = app.art.lock().unwrap();
            let landing = p.album_run.landing(&p.copy_plan, p.done);
            let since = cache
                .changed_at
                .map(|t| t.elapsed().as_millis() as u64)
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
                    scene: night_scene(&p),
                },
                inner,
            );
        }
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
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(u64::MAX),
        seed: rain::seed(&p.title) ^ p.run_seed,
    }
}

fn popup_area(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

fn caret_on() -> bool {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_millis() / 400) % 2 == 0)
        .unwrap_or(true)
}

fn draw_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(8).clamp(42, 100);
    let pop = popup_area(area, width, 8);
    frame.render_widget(Clear, pop);
    let hidden = is_secret_prompt(&app.prompt_kind);
    let block = theme::popup("Type", theme::AMBER);
    let inner = block.inner(pop);
    frame.render_widget(block, pop);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Min(1),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(Span::styled(
            app.prompt_label.clone(),
            Style::default().fg(UI_MUTED),
        )),
        chunks[0],
    );
    let input = prompt_line(&app.prompt_buf, app.prompt_cursor, hidden, caret_on());
    frame.render_widget(
        Paragraph::new(input).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(UI_LINE))
                .style(Style::default().bg(theme::INK)),
        ),
        chunks[1],
    );
    let mut keys = Vec::new();
    for (k, l) in [
        ("⏎", "save"),
        ("esc", "cancel"),
        ("←→", "move"),
        ("^U", "clear"),
    ] {
        keys.extend(theme::hint(k, l));
    }
    frame.render_widget(Paragraph::new(Line::from(keys)), chunks[2]);
}

fn draw_confirm(frame: &mut Frame, area: Rect, app: &App) {
    if app.confirm_action == ConfirmAction::SyncLarge {
        draw_shrink_confirm(frame, area, app);
        return;
    }
    let width = area.width.saturating_sub(8).clamp(42, 100);
    let text_w = usize::from(width.min(area.width).saturating_sub(4)).max(1);
    let note = Line::raw(app.confirm_note.as_str()).width();
    // wrapped between words, so it may need a line more
    let note_h = match note {
        0 => 0,
        n => (n.div_ceil(text_w) + usize::from(n > text_w)) as u16,
    };
    let pop = popup_area(area, width, 8 + note_h);
    frame.render_widget(Clear, pop);
    let block = theme::popup("Confirm", theme::AMBER);
    let inner = block.inner(pop);
    frame.render_widget(block, pop);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(note_h),
            Constraint::Length(3),
            Constraint::Min(1),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(app.confirm_q.clone()).wrap(Wrap { trim: false }),
        chunks[0],
    );
    let note = Paragraph::new(app.confirm_note.clone()).style(Style::default().fg(UI_MUTED));
    frame.render_widget(note.wrap(Wrap { trim: false }), chunks[1]);
    let input = prompt_line(
        &app.confirm_buf,
        app.confirm_buf.chars().count(),
        false,
        caret_on(),
    );
    frame.render_widget(
        Paragraph::new(input).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(UI_LINE))
                .style(Style::default().bg(theme::INK)),
        ),
        chunks[2],
    );
    let mut keys = Vec::new();
    keys.extend(theme::hint("y", "confirm"));
    keys.extend(theme::hint("n", "cancel"));
    keys.push(Span::styled(
        "or type yes / no and ⏎",
        Style::default().fg(UI_MUTED),
    ));
    frame.render_widget(Paragraph::new(Line::from(keys)), chunks[3]);
}

/// The shrink confirm: a sync that removes much of what is on the player
/// asks for a typed "yes", in red, over the preview by reason.
fn draw_shrink_confirm(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(8).clamp(42, 110);
    let text_w = width.saturating_sub(4).max(1) as usize;
    // one line spare: words wrap before the edge
    let note_h = app.confirm_note.chars().count().div_ceil(text_w) as u16 + 1;
    let pop = popup_area(area, width, note_h + 6);
    frame.render_widget(Clear, pop);
    let block = theme::popup(&app.confirm_q, UI_RED);
    let inner = block.inner(pop);
    frame.render_widget(block, pop);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(note_h),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(app.confirm_note.clone()).wrap(Wrap { trim: false }),
        chunks[0],
    );
    let row = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(18),
            Constraint::Length(16),
            Constraint::Min(1),
        ])
        .split(chunks[2]);
    frame.render_widget(
        Paragraph::new(Span::styled(
            "Type yes to sync:",
            Style::default().fg(UI_MUTED),
        )),
        Rect {
            y: row[0].y + 1,
            height: 1,
            ..row[0]
        },
    );
    let input = prompt_line(
        &app.confirm_buf,
        app.confirm_buf.chars().count(),
        false,
        caret_on(),
    );
    frame.render_widget(
        Paragraph::new(input).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(UI_LINE))
                .style(Style::default().bg(theme::INK)),
        ),
        row[1],
    );
    let mut keys = vec![Span::raw("  ")];
    keys.extend(theme::hint("⏎", "confirm"));
    keys.extend(theme::hint("esc", "cancel"));
    frame.render_widget(
        Paragraph::new(Line::from(keys)),
        Rect {
            y: row[2].y + 1,
            height: 1,
            ..row[2]
        },
    );
}

fn cinder_only(action: &str) -> bool {
    matches!(action, "audiomuse" | "scrobbles")
}

/// Removing more than 10 % of the files on the player (and more than a few)
/// asks for a typed "yes": the share removed, in percent.
/// The removals a preview showed, to hold the real run to.
fn shown_removals(report: &ScanReport) -> Arc<HashSet<String>> {
    Arc::new(
        report
            .stale_files
            .iter()
            .map(|rel| storage::fold_rel(rel))
            .collect(),
    )
}

fn removals_changed(extra: &[String]) -> Vec<String> {
    vec![
        format!(
            "Stopped: {} file(s) you were not shown would be removed too, such as {}.",
            extra.len(),
            extra[0]
        ),
        "The library, playlists or player changed since the preview. No music was changed; this is the new preview:".into(),
        String::new(),
    ]
}

fn large_removal(removing: usize, held: usize) -> Option<usize> {
    (held > 0 && removing > 20 && removing * 10 > held).then(|| (removing * 100).div_ceil(held))
}

fn action_enabled(config: &AppConfig, action: &str) -> bool {
    if config.is_zune() {
        return zune_action(action);
    }
    if action == "ipod_db" || action == "navidrome" || action == "podcasts" {
        return config.is_ipod();
    }
    if action == "eject" {
        // ADB/MTP players are not mounted volumes; there is nothing to eject.
        // Both folders of one are such addresses, so no drive has to be asked.
        let saved = config.settings.active_profile();
        return !saved.is_some_and(|p| storage::is_remote(&p.internal_drive))
            && !storage::is_remote(&config.sd_drive());
    }
    // Rockbox writes `.scrobbler.log`; AudioMuse mixes become iPod playlists.
    !(cinder_only(action) && config.is_android())
}

/// What a Zune can do: everything but the iPod's database, AudioMuse mixes
/// and Navidrome playlists (both written as files on the player), and eject
/// (it isn't a mounted volume).
fn zune_action(action: &str) -> bool {
    matches!(
        action,
        "choose"
            | "podcasts"
            | "sync"
            | "plan"
            | "refresh"
            | "playlists"
            | "likes"
            | "scrobbles"
            | "cleanup"
            | "index_walkman"
            | "devices"
            | "index_library"
            | "index_library_full"
            | "settings"
            | "accounts"
            | "quit"
    )
}

fn menu_item_style(selected: bool, enabled: bool) -> Style {
    if !enabled {
        let mut style = Style::default()
            .fg(Color::Rgb(88, 88, 88))
            .add_modifier(Modifier::DIM);
        if selected {
            style = style.bg(Color::Rgb(36, 36, 36));
        }
        return style;
    }
    if selected {
        Style::default()
            .fg(Color::Black)
            .bg(AMBER)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn cap_text_rows(mut rows: Vec<String>) -> Vec<String> {
    const CAP: usize = 500;
    if rows.is_empty() {
        return vec!["(empty)".into()];
    }
    if rows.len() > CAP {
        let keep = CAP.saturating_sub(1);
        let extra = rows.len() - keep;
        rows.truncate(keep);
        rows.push(format!("… and {extra} more"));
    }
    rows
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
            let _ = app.plan_diff();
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

/// A terminal cell's width over its height, from the window's pixel size
/// when the terminal reports it (else the usual 1:2).
fn measure_cells() {
    if let Ok(size) = crossterm::terminal::window_size() {
        if size.width > 0 && size.height > 0 && size.columns > 0 && size.rows > 0 {
            let w = f64::from(size.width) / f64::from(size.columns);
            let h = f64::from(size.height) / f64::from(size.rows);
            CELL_ASPECT.set((w / h).clamp(0.25, 1.0));
        }
    }
}

/// Put the pictures the last frame asked for on screen: players or covers.
fn show_pictures(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    images: &mut crate::termimg::Images,
    app: &App,
) -> Result<()> {
    let wanted = PLACEMENTS.take();
    let covers = COVERS.take();
    let places: Vec<crate::termimg::Placement> = wanted
        .iter()
        .map(|w| w.0.clone())
        .chain(covers.iter().map(|c| c.0.clone()))
        .collect();
    if !images.changed(&places) {
        return Ok(());
    }
    if images.protocol() == crate::termimg::Protocol::Iterm && !images.same_spots(&places) {
        // iTerm2 pictures live in the text grid: repaint every cell to wipe
        // the old ones out before placing the new.
        terminal.clear()?;
        terminal.draw(|f| draw(f, app))?;
        PLACEMENTS.with_borrow_mut(Vec::clear);
        COVERS.with_borrow_mut(Vec::clear);
    }
    let png = |id: u32| {
        if let Some((_, png)) = covers.iter().find(|c| c.0.image == id) {
            return Arc::clone(png);
        }
        wanted
            .iter()
            .find(|w| w.0.image == id)
            .map(|(_, kind, connected)| sprites::png(kind, *connected))
            .unwrap_or_default()
    };
    images.show(&mut std::io::stdout(), &places, png)?;
    Ok(())
}

#[cfg(test)]
mod dest_bar_tests {
    use super::{
        backspace_at, cap_text_rows, cinder_only, commit_eta, dest_bar_segments,
        displayed_eta_secs, eta_label, insert_at, live_dest_used, menu_item_style, meter_label,
        prompt_line, prompt_shown, sample_rate, should_probe_dest, spinner_frame, Progress,
        ProgressUnit,
    };
    use ratatui::layout::Rect;
    use std::time::{Duration, Instant};

    #[test]
    fn ipod_db_action_only_for_ipods() {
        use super::{action_enabled, walkman, ACTIONS};
        let mut config = super::AppConfig {
            settings: walkman::SyncSettings::default(),
            credentials: Default::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        };
        config.settings.active_profile_mut().device_kind = walkman::KIND_IPOD.into();
        assert!(action_enabled(&config, "ipod_db"));
        assert!(action_enabled(&config, "scrobbles"));
        assert!(action_enabled(&config, "audiomuse"));
        config.settings.active_profile_mut().device_kind = walkman::KIND_CINDER.into();
        assert!(!action_enabled(&config, "ipod_db"));
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, _)| *k == "b" && *a == "ipod_db"));
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, _)| *k == "e" && *a == "eject"));
        assert!(action_enabled(&config, "eject"));
        let keys: std::collections::HashSet<_> = ACTIONS.iter().map(|(k, _, _, _)| *k).collect();
        assert_eq!(keys.len(), ACTIONS.len(), "menu keys are unique");
        // each group's items sit together, so each group gets one heading
        let mut seen: Vec<&str> = Vec::new();
        for (_, _, _, g) in ACTIONS {
            if seen.last() != Some(g) {
                assert!(!seen.contains(g), "group {g} is split");
                seen.push(g);
            }
        }
        // AudioMuse and Navidrome are pulled from Playlists, not their own items
        assert!(!ACTIONS
            .iter()
            .any(|(_, _, a, _)| *a == "audiomuse" || *a == "navidrome"));
        config.settings.active_profile_mut().device_kind = walkman::KIND_IPOD.into();
        assert!(crate::playlists::pull_sources(&config).is_empty());
        config.credentials.audiomuse_url = "http://am".into();
        assert_eq!(crate::playlists::pull_sources(&config), vec!["AudioMuse"]);
        config.credentials.navidrome_url = "http://nd".into();
        config.credentials.navidrome_api_key = "key".into();
        assert_eq!(
            crate::playlists::pull_sources(&config),
            vec!["AudioMuse", "Navidrome"]
        );
        config.settings.active_profile_mut().device_kind = walkman::KIND_CINDER.into();
        assert_eq!(
            crate::playlists::pull_sources(&config),
            vec!["AudioMuse"],
            "Navidrome is iPod-only"
        );
        // Sync's switches: likes and Navidrome on, AudioMuse off; each flips
        assert!(super::sync_step_on(&config, "step_likes"));
        assert!(super::sync_step_on(&config, "step_navidrome"));
        assert!(!super::sync_step_on(&config, "step_audiomuse"));
        assert_eq!(super::sync_step_value(&config, "step_navidrome"), "on");
        config.credentials.navidrome_api_key.clear();
        let idle = super::sync_step_value(&config, "step_navidrome");
        assert_eq!(idle, "on, but Navidrome is not set up");
        for kind in [
            "step_likes",
            "step_navidrome",
            "step_audiomuse",
            "step_lb_plays",
        ] {
            let was = super::sync_step_on(&config, kind);
            assert_eq!(super::toggle_sync_step(&mut config, kind), !was, "{kind}");
            assert_eq!(super::sync_step_on(&config, kind), !was, "{kind}");
        }
        assert!(
            !config
                .settings
                .active_profile()
                .unwrap()
                .ipod_listenbrainz_plays
        );
        // the defaults are not written to sync.json; a changed switch is
        let json = serde_json::to_string(&walkman::SyncSettings::default()).unwrap();
        assert!(!json.contains("sync_steps"), "{json}");
        assert!(serde_json::to_string(&config.settings)
            .unwrap()
            .contains("\"audiomuse\":true"));
        // labels name tasks, not services or one kind of player
        for (_, label, _, _) in ACTIONS {
            assert!(
                !label.contains("Walkman") && !label.contains("ListenBrainz"),
                "{label}"
            );
        }
    }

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
    fn android_menu_dims_cinder_only_actions() {
        assert!(cinder_only("audiomuse"));
        assert!(cinder_only("scrobbles"));
        assert!(!cinder_only("sync"));
        assert!(!cinder_only("likes"));
        let dim = menu_item_style(false, false);
        assert!(dim.add_modifier.contains(ratatui::style::Modifier::DIM));
        let live = menu_item_style(true, true);
        assert!(live.add_modifier.contains(ratatui::style::Modifier::BOLD));
    }

    #[test]
    fn remote_dest_is_not_probed_while_busy() {
        assert!(should_probe_dest(false, "adb://serial/sdcard/Music"));
        assert!(!should_probe_dest(true, "adb://serial/sdcard/Music"));
        assert!(!should_probe_dest(true, "mtp://WALKMAN/SD/Music"));
        assert!(should_probe_dest(true, r"E:\MUSIC"));
        assert!(!should_probe_dest(false, ""));
    }

    #[test]
    fn cap_text_rows_truncates_with_summary() {
        let rows: Vec<String> = (0..600).map(|i| i.to_string()).collect();
        let capped = cap_text_rows(rows);
        assert_eq!(capped.len(), 500);
        assert!(capped.last().unwrap().contains("more"));
    }

    #[test]
    fn ghost_extends_past_current_when_adding() {
        let (solid, ghost, empty) = dest_bar_segments(10, 40, 100, 10);
        assert_eq!(solid, 1);
        assert_eq!(ghost, 3);
        assert_eq!(empty, 6);
    }

    #[test]
    fn no_ghost_when_current_already_at_projected() {
        let (solid, ghost, empty) = dest_bar_segments(40, 40, 100, 10);
        assert_eq!(solid, 4);
        assert_eq!(ghost, 0);
        assert_eq!(empty, 6);
    }

    fn progress_at(elapsed: Duration, done: u64, total: u64, unit: ProgressUnit) -> Progress {
        let bps = if unit == ProgressUnit::Bytes {
            10.0 * 1024.0 * 1024.0
        } else {
            50.0
        };
        let remaining = total.saturating_sub(done) as f64 / bps;
        Progress {
            done,
            total,
            unit,
            started: Instant::now().checked_sub(elapsed),
            bps: Some(bps),
            ticks: 4,
            eta_secs: Some(remaining),
            eta_at: Some(Instant::now()),
            ..Progress::default()
        }
    }

    #[test]
    fn meter_shows_percent_and_counts_without_times() {
        let p = progress_at(Duration::from_secs(90), 120, 300, ProgressUnit::Count);
        let label = meter_label(&p);
        assert!(label.contains("40%"), "{label}");
        assert!(label.contains("120 / 300"), "{label}");
        assert!(!label.contains("elapsed"), "{label}");
        assert!(!label.contains("left"), "{label}");
    }

    #[test]
    fn meter_shows_sizes_for_byte_copies() {
        let p = progress_at(
            Duration::from_secs(12),
            50 * 1024 * 1024,
            100 * 1024 * 1024,
            ProgressUnit::Bytes,
        );
        let label = meter_label(&p);
        assert!(label.contains("50%"), "{label}");
        assert!(label.contains("MB"), "{label}");
        assert!(!label.contains("elapsed"), "{label}");
        assert!(!label.contains("left"), "{label}");
    }

    #[test]
    fn art_panel_hidden_on_narrow_frame() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 50,
            height: 24,
        };
        assert!(super::art_panel_rect(area).is_none());
    }

    #[test]
    fn art_panel_uses_remaining_height_to_stay_square() {
        let body = Rect {
            x: 0,
            y: 9,
            width: 120,
            height: 21,
        };
        let art = super::art_panel_rect(body).expect("wide remaining area shows art");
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
        let art = super::art_panel_rect(body).expect("still room for a square");
        assert!(art.width + super::ART_MIN_LOGS <= body.width);
        assert_eq!(art.height, (art.width + 2) / 2);
        assert!(art.height < body.height);
    }

    #[test]
    fn meter_shows_working_before_totals_arrive() {
        let p = Progress {
            started: Instant::now().checked_sub(Duration::from_secs(8)),
            ..Progress::default()
        };
        let label = meter_label(&p);
        assert_eq!(label, "working…");
    }

    #[test]
    fn stall_does_not_collapse_bps() {
        let mut p = Progress {
            done: 8 * 1024 * 1024,
            total: 80 * 1024 * 1024,
            unit: ProgressUnit::Bytes,
            started: Instant::now().checked_sub(Duration::from_secs(5)),
            last_at: Instant::now().checked_sub(Duration::from_secs(1)),
            last_bytes: 8 * 1024 * 1024,
            bps: Some(10.0 * 1024.0 * 1024.0),
            ticks: 4,
            ..Progress::default()
        };
        let before = p.bps;
        sample_rate(&mut p, 8 * 1024 * 1024);
        assert_eq!(p.bps, before);
    }

    #[test]
    fn eta_ticks_down_without_new_samples() {
        let mut p = progress_at(Duration::from_secs(12), 50, 150, ProgressUnit::Count);
        p.eta_secs = Some(50.0);
        p.eta_at = Some(Instant::now());
        let start = displayed_eta_secs(&p).unwrap();
        p.eta_at = Instant::now().checked_sub(Duration::from_secs(3));
        let later = displayed_eta_secs(&p).unwrap();
        assert!(later < start, "later={later} start={start}");
        let (label, _) = eta_label(&p).expect("eta");
        assert!(label.contains("left"), "{label}");
        assert_ne!(label, "50s left");
    }

    #[test]
    fn small_slowdown_does_not_raise_eta() {
        let mut p = Progress {
            done: 50 * 1024 * 1024,
            total: 150 * 1024 * 1024,
            unit: ProgressUnit::Bytes,
            started: Instant::now().checked_sub(Duration::from_secs(10)),
            bps: Some(10.0 * 1024.0 * 1024.0),
            ticks: 4,
            eta_secs: Some(10.0),
            eta_at: Some(Instant::now()),
            ..Progress::default()
        };
        p.bps = Some(8.0 * 1024.0 * 1024.0);
        commit_eta(&mut p);
        let shown = displayed_eta_secs(&p).unwrap();
        assert!(shown <= 10.5, "small dip raised ETA to {shown}");
    }

    #[test]
    fn insert_and_backspace_keep_typed_text() {
        let (buf, cur) = insert_at("ac", 1, 'b');
        assert_eq!((buf.as_str(), cur), ("abc", 2));
        let (buf, cur) = backspace_at("abc", 2);
        assert_eq!((buf.as_str(), cur), ("ac", 1));
    }

    #[test]
    fn prompt_echoes_plain_text_and_masks_secrets() {
        assert_eq!(prompt_shown("secret", false), "secret");
        assert_eq!(prompt_shown("secret", true), "••••••");
        let line = prompt_line("D:\\Music", 8, false, true);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("D:\\Musi"), "{text}");
    }

    #[test]
    fn a_first_run_asks_for_the_music_folder() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut super::App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = super::App::new();
        app.config.settings = crate::walkman::SyncSettings::default();
        app.start();
        assert!(app.screen == super::Screen::Welcome && !app.busy);
        app.usual_folder = Some("/Users/a/Music".into());
        for (w, h) in [(140, 45), (80, 24), (40, 12)] {
            let backend = ratatui::backend::TestBackend::new(w, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|f| super::draw(f, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("Where is your music?"), "{w}x{h}");
            assert!(text.contains("Use /Users/a/Music"), "{w}x{h}");
        }

        // a folder dragged in opens the prompt with all it typed
        for c in "/no such/".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert!(app.screen == super::Screen::Prompt);
        assert_eq!(app.prompt_buf, "/no such/");
        // one that won't do leaves the question up, with nothing saved
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == super::Screen::Welcome && !app.toast.is_empty());
        app.finish_first_folder("/x".into(), Err("no songs".into()));
        assert!(app.screen == super::Screen::Welcome && app.toast == "no songs");
        assert!(app.config.source_dir().is_empty());

        // with a library, or a file that can't be read, it isn't asked
        app.config.settings.problem = "sync.json is damaged".into();
        app.screen = super::Screen::Dashboard;
        app.busy = true; // so no scan starts
        app.start();
        assert!(app.screen == super::Screen::Dashboard);
    }

    #[test]
    fn spinner_frames_advance() {
        assert_ne!(spinner_frame(0), spinner_frame(80));
        assert_eq!(spinner_frame(0), spinner_frame(800));
    }

    #[test]
    fn prompt_screen_shows_what_was_typed() {
        let mut app = super::App::new();
        app.screen = super::Screen::Prompt;
        app.overlay_parent = super::Screen::Settings;
        app.prompt_label = "Source library".into();
        app.prompt_kind = "source_dir".into();
        app.prompt_buf = "D:\\Music\\Library".into();
        app.prompt_cursor = app.prompt_buf.chars().count();
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut body = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                body.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(body.contains("Source library"), "{body}");
        assert!(body.contains("D:\\Music\\Library"), "{body}");
        assert!(body.contains("Type"), "{body}");
    }

    #[test]
    fn preview_groups_changes_by_why() {
        use crate::selection::{Mode, Rule, Selection};
        use crate::sync::{AlbumChange, PlanDiff};
        let album = |name: &str, add: u32, rm: u32| AlbumChange {
            name: name.into(),
            add_files: add,
            remove_files: rm,
            add_bytes: add as u64 * 1000,
            remove_bytes: rm as u64 * 1000,
        };
        let diff = PlanDiff {
            added: vec![
                album("Boards of Canada/Geogaddi", 23, 0),
                album("Massive Attack/Mezzanine", 2, 0),
            ],
            removed: vec![
                album("Aphex Twin/Drukqs", 0, 30),
                album("Radiohead/Amnesiac", 0, 11),
            ],
            unchanged: 100,
            ..PlanDiff::default()
        };
        let mut why = std::collections::HashMap::new();
        for i in 0..23 {
            why.insert(
                format!("boards of canada/geogaddi/{i}.flac"),
                "artist Boards of Canada".to_string(),
            );
        }
        why.insert(
            "massive attack/mezzanine/1.flac".into(),
            "library playlist “Late”".into(),
        );
        why.insert(
            "massive attack/mezzanine/2.flac".into(),
            "library playlist “Late”".into(),
        );
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist {
                    artist: "Boards of Canada".into(),
                },
                Rule::Album {
                    album: "Gone/Away".into(),
                },
            ],
            exclude: vec![Rule::Album {
                album: "Radiohead/Amnesiac".into(),
            }],
            ..Selection::default()
        };
        let page = super::preview_from(&diff, &why, &sel);
        let titles: Vec<&str> = page.groups.iter().map(|g| g.title.as_str()).collect();
        assert!(
            titles[0].starts_with("Newly chosen  +23 tracks"),
            "{titles:?}"
        );
        assert!(
            titles[1].starts_with("Pulled in by playlists  +2 tracks"),
            "{titles:?}"
        );
        assert!(
            titles[2].starts_with("No longer chosen  −41 tracks"),
            "{titles:?}"
        );
        assert_eq!(titles[3], "Kept / not copied");
        assert_eq!(page.groups[0].rows[0].why, "artist Boards of Canada");
        assert_eq!(
            page.groups[1].rows[0].name,
            "2 tracks for library playlist “Late”"
        );
        assert_eq!(page.groups[1].rows[0].why, "from 1 album not chosen");
        let gone: Vec<&str> = page.groups[2].rows.iter().map(|r| r.why.as_str()).collect();
        assert_eq!(gone, ["not in any rule", "excluded album"]);
        assert!(
            page.groups[3].rows[0].name.contains("album Gone/Away"),
            "a rule that chooses nothing is listed"
        );
        assert_eq!((page.add, page.remove), (25, 41));
    }

    #[test]
    fn shrink_confirm_is_drawn_over_the_preview() {
        let mut app = super::App::new();
        app.preview = Some(super::preview_from(
            &crate::sync::PlanDiff::default(),
            &Default::default(),
            &Default::default(),
        ));
        app.screen = super::Screen::Preview;
        app.ask(
            "Remove 412 of 3400 files (13% of the player's music)?",
            super::ConfirmAction::SyncLarge,
        );
        app.confirm_note = super::shrink_note(true);
        let body = render(&app, 120, 34);
        assert!(body.contains("MEDIA FERRY › PREVIEW"), "{body}");
        assert!(body.contains("Kept / not copied"), "{body}");
        assert!(body.contains("Remove 412 of 3400 files"), "{body}");
        assert!(body.contains("iTunesDB entries"), "{body}");
        assert!(body.contains("Type yes to sync:"), "{body}");
    }

    #[test]
    fn plan_diff_is_cached_per_report_and_config() {
        use std::sync::Arc;
        let mut app = super::App::new();
        assert!(app.plan_diff().is_none());
        let report = || crate::sync::ScanReport {
            plan: Some(crate::sync::LibraryPlan::default()),
            ..Default::default()
        };
        app.set_report(Some(report()));
        let a = app.plan_diff().unwrap();
        // drawing again reuses it
        assert!(Arc::ptr_eq(&a, &app.plan_diff().unwrap()));
        // a new report rebuilds it
        app.set_report(Some(report()));
        let b = app.plan_diff().unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        // so does a config change it depends on
        app.config.settings.source_dir = "/elsewhere".into();
        assert!(!Arc::ptr_eq(&b, &app.plan_diff().unwrap()));
        app.set_report(None);
        assert!(app.plan_diff().is_none());
    }

    /// `draw` panics in tests when a screen asks a drive (`storage::Drawing`),
    /// so this only has to give each screen something to show.
    #[test]
    fn no_screen_asks_a_drive() {
        use super::Screen;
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
            app.set_report(Some(crate::sync::ScanReport {
                plan: Some(crate::sync::LibraryPlan::default()),
                ..Default::default()
            }));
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
        }
    }

    /// Asking what a volume is starts `diskutil` on a Mac, which takes about
    /// 90 ms for each: a task does that, never the thread that draws.
    #[test]
    fn no_key_asks_what_a_volume_is() {
        use super::{ConfirmAction, Screen};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut super::App, code| {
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

    #[test]
    fn a_drive_with_a_limit_is_not_asked_for_its_free_space() {
        let mut app = settings_app("cinder");
        app.config.set_internal_max_gb(2.0);
        let asked = || panic!("asked");
        assert_eq!(app.config.budget_bytes(true, 0, asked), 2 << 30);
        // no limit on the card; a drive that says nothing sets none either
        assert_eq!(app.config.budget_bytes(false, 5, || None), 0);
    }

    #[test]
    fn this_sync_waits_for_a_preview_or_a_music_change() {
        let mut app = super::App::new();
        let text = |app: &super::App| {
            super::sync_change_lines(app)
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(text(&app).starts_with("No changes yet"), "{}", text(&app));
        // a preview (or a saved music change) asks for the plan
        app.plan_shown = true;
        assert!(!text(&app).contains("No changes yet"), "{}", text(&app));
    }

    fn render(app: &super::App, w: u16, h: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut body = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                body.push_str(buf[(x, y)].symbol());
            }
            body.push('\n');
        }
        body
    }

    #[test]
    fn settings_show_credentials_masked() {
        let mut app = super::App::new();
        app.config.credentials = crate::credentials::Credentials {
            listenbrainz_token: "abcd1234-secret".into(),
            listenbrainz_user: "walkfan".into(),
            audiomuse_url: "http://audiomuse.local:8000".into(),
            audiomuse_token: "am-secret-token".into(),
            podcastindex_key: "PIKEY-visible-start".into(),
            podcastindex_secret: "pisecret-tail".into(),
            ..Default::default()
        };
        app.screen = super::Screen::Settings;
        for kind in ["pi_key", "pi_secret"] {
            assert!(super::is_secret_prompt(kind));
            assert_eq!(super::prompt_seed(&app, kind), "");
            assert_eq!(super::settings_value(&app, kind), "saved");
        }
        app.page.go_to("lb_token");
        app.load_settings();
        let body = render(&app, 120, 60);
        assert!(
            body.contains("▸ Token") && body.contains("ListenBrainz"),
            "{body}"
        );
        for hidden in ["abcd", "am-s", "PIKE", "pise"] {
            assert!(!body.contains(hidden), "{body}");
        }
        assert!(body.contains("walkfan"), "{body}");
        assert!(body.contains("https://api.listenbrainz.org"), "{body}");
        assert!(body.contains("http://audiomuse.local:8000"), "{body}");
        assert!(body.contains("http: not encrypted"), "{body}");
        assert!(body.contains("listenbrainz walkfan"), "{body}");
        // accents once crashed it, and a short password must not show either
        for secret in ["abcé", "pässwörd", "x"] {
            app.config.credentials.navidrome_password = secret.into();
            assert_eq!(super::settings_value(&app, "nd_password"), "saved");
        }

        // a long result is not cut off beside the keys
        app.toast = "Podcast Index refused the key or secret: check both in Settings".into();
        for width in [80, 110, 160] {
            let body = render(&app, width, 40);
            assert!(body.contains(&app.toast), "{body}");
        }
        app.toast.clear();

        app.screen = super::Screen::Prompt;
        app.overlay_parent = super::Screen::Settings;
        app.prompt_label = "ListenBrainz token (- clears)".into();
        app.prompt_kind = "lb_token".into();
        app.prompt_buf = "pasted-token".into();
        app.prompt_cursor = app.prompt_buf.chars().count();
        let body = render(&app, 120, 40);
        assert!(!body.contains("pasted-token"), "{body}");
        assert!(body.contains("••••"), "{body}");
    }

    #[test]
    fn ipod_shows_no_sd_card_and_rebuild_item() {
        let mut app = super::App::new();
        let profile = app.config.settings.active_profile_mut();
        profile.device_kind = crate::walkman::KIND_IPOD.into();
        profile.sd_drive = "/Volumes/OTHER/Music".into();
        let body = render(&app, 120, 40);
        assert!(body.contains("none — an iPod has no card slot"), "{body}");
        assert!(body.contains("Rebuild the iPod database"), "{body}");
        app.page.go_to("internal_max");
        app.open_settings();
        app.load_settings();
        let body = render(&app, 120, 60);
        assert!(
            body.contains("Storage") && body.contains("iPod firmware"),
            "{body}"
        );
        assert!(!body.contains("SD card"), "{body}");
        assert!(!body.contains("/Volumes/OTHER"), "{body}");
    }

    fn devices_app() -> super::App {
        use crate::walkman::{DetectedDevice, DeviceProfile, KIND_CINDER, KIND_IPOD, KIND_STOCK};
        let mut app = super::App::new();
        let settings = &mut app.config.settings;
        settings.devices.clear();
        settings.devices.insert(
            "aaaa0001".into(),
            DeviceProfile {
                name: "Black Walkman".into(),
                internal_serial: "aaaa0001".into(),
                device_kind: KIND_CINDER.into(),
                ..DeviceProfile::default()
            },
        );
        settings.devices.insert(
            "cccc0003".into(),
            DeviceProfile {
                name: "WM1A".into(),
                internal_serial: "cccc0003".into(),
                device_kind: KIND_STOCK.into(),
                model: "NW-WM1A".into(),
                ..DeviceProfile::default()
            },
        );
        settings.active_device = "aaaa0001".into();
        app.config.detected = vec![
            DetectedDevice {
                internal: "/Volumes/WALKMAN/MUSIC".into(),
                sd: "/Volumes/SD/MUSIC".into(),
                kind: KIND_CINDER.into(),
                label: "WALKMAN".into(),
                internal_serial: "aaaa0001".into(),
                sd_serial: "bbbb0002".into(),
                total: 64 << 30,
                free: 12 << 30,
                model: "NW-ZX300".into(),
                evident_kind: KIND_CINDER.into(),
            },
            DetectedDevice {
                internal: "/Volumes/IPOD/Music".into(),
                kind: KIND_IPOD.into(),
                label: "IPOD".into(),
                internal_serial: "dddd0004".into(),
                total: 160 << 30,
                free: 90 << 30,
                ..DetectedDevice::default()
            },
        ];
        app.screen = super::Screen::Devices;
        app
    }

    #[test]
    fn devices_c_copies_another_players_music_here() {
        use crate::selection::{Mode, Rule, Selection};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = devices_app();
        let chosen = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Artist {
                artist: "Bjork".into(),
            }],
            exclude: vec![],
            likes: false,
        };
        app.config
            .settings
            .devices
            .get_mut("cccc0003")
            .unwrap()
            .selection = chosen.clone();
        let entries = super::device_entries(&app.config, app.drives.view());
        let wm1a = entries.iter().position(|e| e.name == "WM1A").unwrap();
        assert_eq!(
            entries[wm1a].music, "chosen: 1 artist",
            "the card shows its music"
        );
        assert!(entries.iter().find(|e| e.active).unwrap().music.is_empty());
        // on the active player itself, c only explains
        app.devices_idx = entries.iter().position(|e| e.active).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(
            app.screen == super::Screen::Devices && app.toast.contains("another player"),
            "{}",
            app.toast
        );
        // on another player, it asks first
        app.devices_idx = wm1a;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.screen == super::Screen::Confirm);
        assert!(
            app.confirm_q.contains("WM1A (chosen: 1 artist)")
                && app.confirm_q.contains("Black Walkman"),
            "{}",
            app.confirm_q
        );
        assert_eq!(app.copy_from.as_deref(), Some("cccc0003"));
        // the copy itself (the app then saves sync.json, which a test must not)
        assert_eq!(
            super::copy_selection_from(&mut app.config, "cccc0003").as_deref(),
            Some("chosen: 1 artist")
        );
        assert_eq!(
            app.config.settings.active_profile().unwrap().selection,
            chosen
        );
    }

    #[test]
    fn devices_screen_lists_plugged_then_saved_players() {
        let app = devices_app();
        let entries = super::device_entries(&app.config, app.drives.view());
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Black Walkman", "IPOD", "WM1A"]);
        assert!(entries[0].active && entries[0].device.is_some());
        assert!(
            entries[1].key.is_none(),
            "new iPod has no saved profile yet"
        );
        assert!(entries[2].device.is_none(), "saved WM1A is not plugged in");

        let body = render(&app, 90, 30);
        assert!(body.contains("Players — 2 connected, 1 saved"), "{body}");
        assert!(body.contains("iPod · Rockbox"), "{body}");
        assert!(body.contains("NW-ZX300 · Cinder"), "{body}");
        assert!(body.contains("NW-WM1A · stock"), "{body}");
        assert!(body.contains("not connected"), "{body}");
        assert!(body.contains("Black Walkman ●"), "{body}");
        assert!(body.contains("/Volumes/WALKMAN + SD"), "{body}");
        assert!(body.contains("12.00 GB free"), "{body}");
        // Sprites are whole coloured cells: no half-block glyphs anywhere.
        assert!(!body.contains('▀') && !body.contains('▄'), "{body}");
        let backend = ratatui::backend::TestBackend::new(90, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
        let painted = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter(|c| matches!(c.bg, ratatui::style::Color::Rgb(..)))
            .count();
        assert!(painted > 500, "sprites drawn: {painted} cells");

        // A short terminal falls back to one line per player.
        let small = render(&app, 90, 12);
        assert!(small.contains("◉ IPOD"), "{small}");
        assert!(small.contains("▮ WM1A"), "{small}");
    }

    /// The saved WM1A (third card) is drawn whole, in greys bright enough to
    /// stand out from a dark terminal: no near-black rims that hide its shape.
    #[test]
    fn unplugged_player_sprite_is_whole_and_visible() {
        use ratatui::style::Color;
        let app = devices_app();
        // The window size the app asks for.
        let backend = ratatui::backend::TestBackend::new(140, 45);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let inner = ratatui::layout::Rect {
            x: 1,
            y: 2,
            width: 138,
            height: 41,
        };
        let (px, card_w, _) = super::card_layout(inner, 3, false).unwrap();
        assert_eq!(px, crate::sprites::ART_HEIGHT, "room for the large art");
        let card_x = 1 + 2 * card_w;
        let mut columns = std::collections::BTreeSet::new();
        for y in 0..buf.area.height {
            for x in card_x..card_x + card_w {
                let cell = &buf[(x, y)];
                let sprite =
                    matches!(cell.symbol(), "▀" | "▄") || matches!(cell.bg, Color::Rgb(..));
                if !sprite {
                    continue;
                }
                columns.insert(x);
                for colour in [cell.fg, cell.bg] {
                    if let Color::Rgb(r, g, b) = colour {
                        let spread = r.max(g).max(b) - r.min(g).min(b);
                        assert!(spread < 60, "({x},{y}) not muted: {colour:?}");
                        assert!(r.max(g).max(b) >= 36, "({x},{y}) too dark: {colour:?}");
                    }
                }
            }
        }
        let width = crate::sprites::sprite_for(crate::walkman::KIND_STOCK, px).width();
        assert_eq!(columns.len(), width, "columns drawn: {columns:?}");
    }

    /// In a terminal that shows pictures, each card asks for its PNG, sized
    /// to its shape, and draws no text sprite under it; a dialog on top of
    /// the screen takes the pictures away.
    #[test]
    fn picture_terminals_get_the_pngs() {
        use crate::walkman::{KIND_ANDROID, KIND_IPOD, KIND_STOCK};
        let mut app = devices_app();
        super::IMAGE_PROTOCOL.set(Some(crate::termimg::Protocol::Kitty));
        super::PLACEMENTS.with_borrow_mut(Vec::clear);
        let body = render(&app, 120, 40);
        let placed = super::PLACEMENTS.take();
        let kinds: Vec<(&str, bool)> = placed.iter().map(|(_, k, c)| (k.as_str(), *c)).collect();
        // The Cinder NW-ZX300 gets the ZX picture.
        assert_eq!(
            kinds,
            [(KIND_ANDROID, true), (KIND_IPOD, true), (KIND_STOCK, false)]
        );
        let ids: std::collections::HashSet<u32> = placed.iter().map(|p| p.0.image).collect();
        assert_eq!(ids.len(), 3);
        for (p, kind, _) in &placed {
            assert!(
                p.rows > crate::sprites::ART_HEIGHT as u16 / 2,
                "{kind}: bigger than text art"
            );
            let ratio = f64::from(p.cols) * 0.5 / f64::from(p.rows);
            assert!(
                (ratio - crate::sprites::aspect(kind)).abs() < 0.1,
                "{kind}: {ratio}"
            );
        }
        assert!(
            !body.contains('▀') && !body.contains('▄'),
            "no text sprites: {body}"
        );

        app.overlay_parent = super::Screen::Devices;
        app.screen = super::Screen::Confirm;
        let _ = render(&app, 120, 40);
        assert!(
            super::PLACEMENTS.take().is_empty(),
            "no pictures under a dialog"
        );
        super::IMAGE_PROTOCOL.set(None);
    }

    /// A plugged-in iPod shows as an iPod even if its saved profile was
    /// left with another kind (and so does any kind its files prove).
    #[test]
    fn plugged_in_ipod_card_trusts_its_marker() {
        use crate::walkman::{DetectedDevice, KIND_ANDROID, KIND_IPOD};
        let mut app = devices_app();
        let profile = app.config.settings.devices.get_mut("aaaa0001").unwrap();
        profile.device_kind = KIND_ANDROID.into();
        app.config.detected[0].kind = KIND_IPOD.into();
        app.config.detected[0].evident_kind = KIND_IPOD.into();
        let entries = super::device_entries(&app.config, app.drives.view());
        assert_eq!(entries[0].kind, KIND_IPOD);
        // With no marker to prove a kind, the profile's kind still wins.
        app.config.detected[0] = DetectedDevice {
            kind: "cinder".into(),
            evident_kind: String::new(),
            ..app.config.detected[0].clone()
        };
        assert_eq!(
            super::device_entries(&app.config, app.drives.view())[0].kind,
            KIND_ANDROID
        );
    }

    #[test]
    fn cards_grow_into_spare_room_without_hiding_players() {
        use ratatui::layout::Rect;
        let area = |w, h| Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        // Too small for any sprite.
        assert_eq!(super::card_layout(area(20, 40), 3, true), None);
        assert_eq!(super::card_layout(area(100, 20), 3, true), None);
        // Just room for the smallest cards.
        let (px, w, h) = super::card_layout(area(78, 24), 3, true).unwrap();
        assert_eq!(
            (px, w, h),
            (crate::sprites::HEIGHT, super::CARD_W, super::CARD_H)
        );
        // A tall window: bigger sprites, still all five players on one page.
        let tall = area(155, 31);
        let (px, w, h) = super::card_layout(tall, 5, true).unwrap();
        assert!(px > crate::sprites::HEIGHT);
        assert!(h <= tall.height && (tall.width / w) >= 5, "{px} {w} {h}");
        // One player alone gets the biggest sprite that fits.
        let (px, _, h) = super::card_layout(area(155, 50), 1, true).unwrap();
        assert_eq!(px, super::SPRITE_MAX);
        assert!(h <= 50);
        // Text sprites use the hand-drawn sizes only.
        let (px, _, _) = super::card_layout(area(155, 50), 1, false).unwrap();
        assert_eq!(px, crate::sprites::ART_HEIGHT);
        // Six players in the app's 140×45 window: the large art, four to a
        // page, rather than the small art five to a page.
        let window = area(138, 41);
        let (px, w, _) = super::card_layout(window, 6, false).unwrap();
        assert_eq!((px, window.width / w), (crate::sprites::ART_HEIGHT, 4));
        // Too short for the large art: the small, never anything in between.
        let (px, _, _) = super::card_layout(area(138, 26), 6, false).unwrap();
        assert_eq!(px, crate::sprites::HEIGHT);
    }

    #[test]
    fn loading_screen_shows_spinner_and_title() {
        let mut app = super::App::new();
        app.screen = super::Screen::Loading;
        app.busy = true;
        {
            let mut p = app.progress.lock().unwrap();
            p.title = "Scanning".into();
            p.message = "Detecting Walkman...".into();
            p.started = Some(Instant::now());
        }
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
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

    fn indexing_screen(width: u16) -> String {
        let mut app = super::App::new();
        app.screen = super::Screen::Loading;
        app.busy = true;
        {
            let mut p = app.progress.lock().unwrap();
            p.title = "Indexing library".into();
            p.message = "library: Talk Talk/Spirit of Eden".into();
            p.done = 12;
            p.total = 400;
            p.started = Some(Instant::now());
        }
        let backend = ratatui::backend::TestBackend::new(width, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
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
        use super::{note, rain};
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
        let mut app = super::App::new();
        app.screen = super::Screen::Loading;
        app.busy = true;
        let cover = [(250, 1, 2); crate::ferry::COVER * crate::ferry::COVER];
        {
            let mut p = app.progress.lock().unwrap();
            p.title = "Applying likes".into();
            p.message = "Reading likes from device, ListenBrainz and MusicBee".into();
            p.started = Some(Instant::now());
            p.covers = std::sync::Arc::new(vec![cover]);
        }
        assert!(super::is_likes(&app.progress.lock().unwrap()));
        let backend = ratatui::backend::TestBackend::new(120, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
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
        let mut app = super::App::new();
        app.screen = super::Screen::Loading;
        app.busy = true;
        super::note(&app.progress, "Removing stale files", 3, 10);
        app.progress.lock().unwrap().title = "Cleanup".into();
        let backend = ratatui::backend::TestBackend::new(120, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| super::draw(f, &app)).unwrap();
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
    fn a_tall_dashboard_has_the_ferry_beside_the_title() {
        let shot = |h: u16| {
            let app = super::App::new();
            let backend = ratatui::backend::TestBackend::new(120, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|f| super::draw(f, &app)).unwrap();
            let buf = terminal.backend().buffer().clone();
            let row = |y: u16| {
                (0..120)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            };
            (0..2).map(row).collect::<Vec<_>>()
        };
        let tall = shot(30);
        assert!(tall[1][..40].contains('▀'), "{tall:?}");
        assert!(tall[1].contains("MEDIA FERRY"), "{tall:?}");
        let short = shot(28);
        assert!(short[0].contains("MEDIA FERRY"), "{short:?}");
        assert!(!short.concat().contains('▀'), "{short:?}");
    }

    #[test]
    fn ferry_panel_fits_beside_the_logs() {
        let body = ratatui::layout::Rect::new(0, 0, 120, 20);
        let r = super::ferry_panel_rect(body).unwrap();
        assert_eq!(r.height, body.height);
        assert_eq!(r.right(), body.right());
        assert!(body.width - r.width >= super::ART_MIN_LOGS);
        assert_eq!(r.width, crate::ferry::MAX_WIDTH + 2);
        assert!(super::ferry_panel_rect(ratatui::layout::Rect::new(0, 0, 70, 20)).is_none());
        assert!(super::ferry_panel_rect(ratatui::layout::Rect::new(0, 0, 120, 13)).is_none());
    }

    /// Enough of an App for Settings, with nothing of this computer's in it.
    fn settings_app(kind: &str) -> super::App {
        let mut app = super::App::new();
        app.config.settings = crate::walkman::SyncSettings::default();
        app.config.credentials = Default::default();
        app.config.set_device_kind(kind);
        app
    }

    #[test]
    fn settings_open_where_they_were_left() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut super::App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = settings_app("cinder");
        app.screen = super::Screen::Dashboard;
        // l goes to the ListenBrainz token, and asks for it without showing it
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == super::Screen::Prompt && app.prompt_kind == "lb_token");
        assert!(app.prompt_label.contains("ListenBrainz") && app.prompt_label.contains("- clears"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('4'));
        press(&mut app, KeyCode::Esc);
        assert!(app.screen == super::Screen::Dashboard);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.page.section(), crate::settings::Section::Sync);
        // the list of player types starts at this one; esc changes nothing
        app.page.go_to("kind");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.page.choosing.as_ref().map(|c| c.at), Some(0));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Esc);
        assert!(app.page.choosing.is_none() && app.config.is_cinder());
        // moving secrets is asked about first
        app.page.go_to("secret_store");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == super::Screen::Confirm && !app.busy);
        assert!(app.confirm_action == super::ConfirmAction::MoveSecrets);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == super::Screen::Settings && !app.busy);
    }

    #[test]
    fn every_setting_has_a_value_and_a_list_has_what_is_saved() {
        for kind in ["cinder", "android-walkman", "stock", "ipod", "zune"] {
            let app = settings_app(kind);
            let loaded = super::loaded_settings(&app);
            for row in crate::settings::ROWS
                .iter()
                .filter(|r| r.applies(&loaded.facts))
            {
                let bare = ["index_library_full", "zune_check"].contains(&row.id);
                assert_eq!(loaded.values[row.id].is_empty(), bare, "{kind} {}", row.id);
                let list = crate::settings::choices(row.id);
                let saved = super::saved_choice(&app.config, row.id);
                let there = list.iter().any(|(value, ..)| *value == saved);
                assert!(there || list.is_empty(), "{kind} {} {saved}", row.id);
            }
        }
        let mut app = settings_app("cinder");
        assert!(super::library_status(&app).amber, "no folder");
        assert!(!super::accounts_status(&app).amber);
        app.token_refused = true;
        assert!(super::accounts_status(&app).amber);
        assert_eq!(
            super::accounts_status(&settings_app("ipod")).text,
            "none set up"
        );
        assert_eq!(super::grouped(4210), "4,210");
        assert_eq!(
            (super::grouped(999), super::grouped(1234567)),
            ("999".into(), "1,234,567".into())
        );
    }

    #[test]
    fn an_update_is_offered_installed_and_restarted_only_on_a_yes() {
        use super::{ConfirmAction, Screen};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut super::App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = settings_app("cinder");
        app.updates = crate::update::Updates::default();
        app.screen = Screen::Dashboard;
        press(&mut app, KeyCode::Char('u'));
        assert!(app.screen == Screen::Dashboard, "nothing to update to");
        assert!(!render(&app, 120, 40).contains("is ready"));

        app.updates = crate::update::Updates::knowing("999.0.0", 6_400_000);
        for (w, h) in [(140, 45), (80, 24)] {
            let body = render(&app, w, h);
            assert!(body.contains("Media Ferry 999.0.0 is ready"), "{body}");
            assert!(body.contains("Sync library to the player"), "{body}");
        }
        press(&mut app, KeyCode::Char('u'));
        app.load_settings();
        let body = render(&app, 140, 45);
        assert!(body.contains("▸ Install update") && body.contains("999.0.0 is ready"));
        // a copy that is not the installed one says how instead
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == Screen::Text);
        assert!(app.text_rows.contains(&crate::update::install_line()));

        app.updates.installed = true;
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        assert!(app.confirm_action == ConfirmAction::InstallUpdate && !app.busy);
        let body = render(&app, 80, 24);
        assert!(
            body.contains("6.1 MB") && body.contains("Your settings are kept."),
            "{body}"
        );
        press(&mut app, KeyCode::Char('n'));
        assert!(!app.busy && app.toast == "cancelled");

        // esc stops the download, not the app
        app.begin(super::UPDATING);
        press(&mut app, KeyCode::Esc);
        assert!(!app.should_quit);
        assert!(app
            .updates
            .cancel
            .load(std::sync::atomic::Ordering::Relaxed));
        app.busy = false;
        app.screen = Screen::Settings;
        app.finish_update("999.0.0".into(), Err("the download is damaged".into()));
        assert_eq!(app.toast, "not updated: the download is damaged");
        assert!(super::update_line(&app).unwrap().0.contains("is ready"));

        app.finish_update("999.0.0".into(), Ok(()));
        assert!(app.confirm_action == ConfirmAction::Restart);
        press(&mut app, KeyCode::Char('n'));
        assert!(!app.should_quit && !app.restart);
        app.screen = Screen::Dashboard;
        assert!(render(&app, 120, 40).contains("is installed"));
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'));
        assert!(app.should_quit && app.restart);
    }

    #[test]
    fn settings_say_where_secrets_are() {
        use crate::secrets::Store;
        let mut app = super::App::new();
        app.config.credentials = Default::default();
        let value = |app: &super::App, kind| super::settings_value(app, kind);
        assert!(value(&app, "secret_store").contains("only by you"));
        assert_eq!(value(&app, "lb_token"), "(empty)");
        let place = &mut app.config.credentials.place;
        place.store = Store::OnePassword;
        place
            .held
            .insert("listenbrainz_token".into(), "op://Private/LB/token".into());
        assert_eq!(value(&app, "lb_token"), "from op://Private/LB/token");
        assert!(value(&app, "secret_store").contains("1Password"));
        assert_eq!(
            super::saved_choice(&app.config, "secret_store"),
            "1password"
        );

        let parse = |s: &str| super::parse_store(s);
        let none = String::new;
        assert_eq!(parse(" File "), Some((Store::File, none(), none())));
        assert_eq!(parse("keychain"), Some((Store::Keychain, none(), none())));
        assert_eq!(
            parse("1Password My Vault@my.1password.com"),
            Some((
                Store::OnePassword,
                "My Vault".into(),
                "my.1password.com".into()
            ))
        );
        assert_eq!(
            parse("1password"),
            Some((Store::OnePassword, none(), none()))
        );
        assert_eq!(
            (parse("dropbox"), parse(""), parse("file x")),
            (None, None, None)
        );
    }

    #[test]
    fn the_old_copy_is_asked_about_and_failures_say_so() {
        use crate::credentials::Moved;
        use crate::secrets::{Place, Store};
        let mut app = super::App::new();
        app.screen = super::Screen::Settings;
        app.finish_move(Store::Keychain, Err("1Password was not unlocked".into()));
        assert_eq!(app.toast, "nothing was moved: 1Password was not unlocked");
        assert!(app.screen == super::Screen::Settings);
        let left = Place {
            store: Store::OnePassword,
            item: "i".into(),
            ..Place::default()
        };
        app.finish_move(
            Store::File,
            Ok(Moved {
                count: 2,
                left: Some(left),
                note: String::new(),
            }),
        );
        assert!(app.screen == super::Screen::Confirm);
        assert!(render(&app, 120, 34).contains("Archive the Media Ferry item"));
    }

    #[test]
    fn nothing_is_offered_without_a_library() {
        let poll = |result: super::TaskResult| {
            let mut app = super::App::new();
            app.task = Some(std::thread::spawn(move || result));
            while app.task.is_some() {
                app.poll_task();
            }
            app
        };
        let report = || crate::sync::ScanReport {
            blocked: "The library folder is not there".into(),
            ..Default::default()
        };
        let config = super::App::new().config;
        for result in [
            super::TaskResult::SyncPreview {
                logs: vec!["The library folder is not there".into()],
                config: config.clone(),
                report: report(),
            },
            super::TaskResult::CleanupPreview {
                logs: Vec::new(),
                config: config.clone(),
                report: report(),
            },
        ] {
            let app = poll(result);
            assert!(app.screen != super::Screen::Confirm);
            let body = render(&app, 120, 34);
            assert!(body.contains("The library folder is not there"), "{body}");
        }

        // with a plan, what was shown is remembered for the real run
        let app = poll(super::TaskResult::CleanupPreview {
            logs: Vec::new(),
            config,
            report: crate::sync::ScanReport {
                plan: Some(Default::default()),
                stale_files: vec!["A/Gone.flac".into()],
                ..Default::default()
            },
        });
        assert!(app.screen == super::Screen::Confirm);
        assert!(app
            .confirmed
            .contains(&crate::storage::fold_rel("A/Gone.flac")));
    }

    #[test]
    fn large_removals_need_a_typed_yes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        assert_eq!(super::large_removal(10, 50), None, "a few files never ask");
        assert_eq!(super::large_removal(30, 1000), None, "3 % is not large");
        assert_eq!(super::large_removal(120, 1000), Some(12));
        let mut app = super::App::new();
        app.ask("This removes …", super::ConfirmAction::SyncLarge);
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(
            app.screen == super::Screen::Confirm && !app.busy,
            "a lone y does not start the sync"
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.screen == super::Screen::Confirm, "y is not yes");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.screen != super::Screen::Confirm);
    }

    #[test]
    fn menu_offers_choose_music_on_key_4() {
        assert!(super::ACTIONS
            .iter()
            .any(|(k, _, a, g)| *k == "4" && *a == "choose" && *g == "Sync"));
        assert!(crate::settings::ROWS.iter().any(|r| r.id == "selection"));
    }

    #[test]
    fn podcasts_are_on_key_7_for_players_that_take_them() {
        assert!(super::ACTIONS
            .iter()
            .any(|(k, _, a, g)| *k == "7" && *a == "podcasts" && *g == "Sync"));
        let mut config = super::App::new().config;
        for (kind, on) in [("ipod", true), ("zune", true), ("cinder", false)] {
            config.set_device_kind(kind);
            assert_eq!(super::action_enabled(&config, "podcasts"), on, "{kind}");
        }
    }

    #[test]
    fn dashboard_and_preview_name_the_podcasts() {
        let row = |sign, i: usize| super::PreviewRow {
            sign,
            name: format!("Episode {i} · The Tide"),
            count: "1.0 MB".into(),
            why: "rule".into(),
        };
        let mut note = super::PodcastNote {
            followed: 2,
            on: 1,
            fresh: 3,
            chosen: 12,
            add: (0..12).map(|i| row("+", i)).collect(),
            remove: vec![row("−", 90), row("−", 91)],
            add_bytes: 12 << 20,
            synced: false,
        };
        let group = note.group().unwrap();
        assert_eq!(group.rows.len(), super::PREVIEW_ROWS + 1);
        assert_eq!(group.rows.iter().filter(|r| r.sign == "−").count(), 2);
        assert_eq!(group.rows.last().unwrap().name, "6 more episodes");
        let mut app = super::App::new();
        note.add.truncate(1);
        assert_eq!(note.group().unwrap().rows.len(), 3);
        app.podcast_note = Some(note);
        let body = render(&app, 126, 42);
        assert!(body.contains("12 episodes chosen"), "{body}");
        assert!(body.contains("3 new"), "{body}");
        assert!(body.contains("not synced yet"), "{body}");
        app.podcast_note.as_mut().unwrap().synced = true;
        let body = render(&app, 126, 42);
        assert!(!body.contains("not synced yet"), "{body}");
        assert!(body.contains("−2 remove"), "{body}");
        app.podcast_note.as_mut().unwrap().add.clear();
        app.podcast_note.as_mut().unwrap().remove.clear();
        assert!(app.podcast_note.as_ref().unwrap().group().is_none());
    }
}

#[cfg(test)]
mod readme_shots;

#[cfg(test)]
mod zune_tests {
    use super::zune_action;

    #[test]
    fn a_zune_offers_only_what_this_build_can_do() {
        for on in [
            "choose",
            "sync",
            "plan",
            "refresh",
            "index_walkman",
            "devices",
            "index_library",
            "settings",
            "accounts",
            "quit",
            "playlists",
            "likes",
            "scrobbles",
            "cleanup",
        ] {
            assert!(zune_action(on), "{on}");
        }
        for off in ["eject", "ipod_db", "audiomuse", "navidrome"] {
            assert!(!zune_action(off), "{off}");
        }
    }
}
