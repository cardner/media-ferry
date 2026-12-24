//! Background tasks: starting one, the progress it reports and the time it has
//! left, and what each result does once it is in.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use ratatui::style::Color;

use super::confirm::{large_removal, shown_removals, ConfirmAction};
use super::dashboard::volume_used;
use super::devices::device_entries;
use super::drives::DriveView;
use super::preview::shrink_note;
use super::scanned::{PlayerNotes, Scanned, Target};
use super::{drives, space, App, Screen};
use crate::audiomuse;
use crate::credentials::{Credentials, Moved};
use crate::ferry;
use crate::likes;
use crate::navidrome;
use crate::rain;
use crate::secrets::{self, Store};
use crate::storage;
use crate::sync::{self, AppConfig, ScanReport};
use crate::ui::theme::{AMBER, FAINT};
use crate::util::format::{self, plural};
use crate::util::{clock, ProgressFn};
use crate::walkman::DetectedDevice;

pub(super) enum TaskResult {
    /// Made with `TaskResult::scan`, and the previews in the same way.
    Scan(Scanned, PlayerNotes),
    Logs {
        title: String,
        logs: Vec<String>,
        rescan: bool,
    },
    SyncPreview(Vec<String>, Scanned, Target),
    CleanupPreview(Vec<String>, Scanned, Target),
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
        scanned: Scanned,
        notes: PlayerNotes,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProgressUnit {
    #[default]
    Count,
    Bytes,
}

/// A background task. Only those that the progress screen treats in their own
/// way have a name here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskKind {
    Sync,
    SyncPreview,
    Cleanup,
    CleanupPreview,
    IndexLibrary,
    IndexPlayer,
    LikesApply,
    LikesDryRun,
    /// Puts a new version of the app in place.
    Update,
    /// Any other, by its title.
    Other(&'static str),
}

impl Default for TaskKind {
    fn default() -> Self {
        TaskKind::Other("")
    }
}

impl From<&'static str> for TaskKind {
    fn from(title: &'static str) -> Self {
        TaskKind::Other(title)
    }
}

impl TaskKind {
    pub(super) fn title(self) -> &'static str {
        match self {
            TaskKind::Sync => "Syncing",
            TaskKind::SyncPreview => "Sync preview",
            TaskKind::Cleanup => "Cleanup",
            TaskKind::CleanupPreview => "Cleanup preview",
            TaskKind::IndexLibrary => "Indexing library",
            TaskKind::IndexPlayer => "Indexing Walkman",
            TaskKind::LikesApply => "Applying likes",
            TaskKind::LikesDryRun => "Likes dry run",
            TaskKind::Update => "Updating Media Ferry",
            TaskKind::Other(title) => title,
        }
    }

    /// Whether it shows how full the player is.
    fn shows_space(self) -> bool {
        match self {
            TaskKind::Sync
            | TaskKind::SyncPreview
            | TaskKind::Cleanup
            | TaskKind::CleanupPreview => true,
            TaskKind::IndexLibrary
            | TaskKind::IndexPlayer
            | TaskKind::LikesApply
            | TaskKind::LikesDryRun
            | TaskKind::Update
            | TaskKind::Other(_) => false,
        }
    }

    /// Indexing shows the ferry instead of album art.
    pub(super) fn is_indexing(self) -> bool {
        matches!(self, TaskKind::IndexLibrary | TaskKind::IndexPlayer)
    }

    /// Applying likes shows the ferry too, carrying album covers.
    pub(super) fn is_likes(self) -> bool {
        matches!(self, TaskKind::LikesApply | TaskKind::LikesDryRun)
    }
}

#[derive(Default, Clone)]
pub(super) struct Progress {
    pub(super) kind: TaskKind,
    pub(super) message: String,
    pub(super) lines: Vec<String>,
    pub(super) done: u64,
    pub(super) total: u64,
    pub(super) unit: ProgressUnit,
    pub(super) started: Option<Instant>,
    pub(super) last_at: Option<Instant>,
    pub(super) last_bytes: u64,
    pub(super) bps: Option<f64>,
    pub(super) ticks: u32,
    pub(super) eta_secs: Option<f64>,
    pub(super) eta_at: Option<Instant>,
    pub(super) dest_total: u64,
    pub(super) dest_projected: u64,
    pub(super) dest_freed: u64,
    pub(super) probe_used: u64,
    pub(super) probe_done: u64,
    pub(super) probe_at: Option<Instant>,
    /// Covers of the albums being liked, for the likes ferry.
    pub(super) covers: Arc<Vec<ferry::Cover>>,
    /// What the sync will copy, for the art panel's track rain.
    pub(super) copy_plan: Arc<rain::CopyPlan>,
    /// Where the copy loop is within each album.
    pub(super) album_run: rain::AlbumRun,
    /// Log lines so far, and when the last one came, for the night music.
    pub(super) steps: u64,
    pub(super) step_at: Option<Instant>,
    /// Picks the night music's notes, fresh for each task.
    pub(super) run_seed: u64,
}

impl App {
    /// Shows the progress screen for a task. Gives the folder whose free space
    /// it shows, if any.
    pub(super) fn begin(&mut self, kind: TaskKind) -> Option<String> {
        let now = Instant::now();
        let mut progress = Progress {
            kind,
            started: Some(now),
            ..Progress::default()
        };
        let mut shown = None;
        if kind.shows_space() {
            let view = self.drives.view();
            let (dest, space) = match view.connected {
                Some(_) => (view.dest.clone(), view.space(&view.dest)),
                // not read yet, as just after a scan
                None => {
                    let dest = self.config.dest_drive();
                    let space = storage::disk_usage(&dest);
                    (dest, space)
                }
            };
            let (total, used) = match space {
                Some((total, free)) => (total, total.saturating_sub(free)),
                None => (0, volume_used(self, &dest)),
            };
            let (add, remove) = match (kind, self.changes()) {
                (TaskKind::Sync, Some(c)) => (c.add, c.remove),
                (TaskKind::Cleanup, Some(c)) => (0, c.remove),
                _ => (0, 0),
            };
            progress.dest_total = total;
            progress.dest_projected = used.saturating_add(add).saturating_sub(remove);
            progress.dest_freed = remove;
            progress.probe_used = used;
            progress.probe_at = Some(now);
            shown = (total > 0).then_some(dest);
        }
        *self.progress.lock().unwrap() = progress;
        self.remember_parent();
        self.screen = Screen::Loading;
        self.busy = true;
        shown
    }

    pub(super) fn spawn<F>(&mut self, task: impl Into<TaskKind>, work: F)
    where
        F: FnOnce(ProgressFn) -> TaskResult + Send + 'static,
    {
        if self.busy {
            return;
        }
        // whoever said no to the last task may say yes to this one
        secrets::forget_trouble();
        let kind = task.into();
        let shown = self.begin(kind);
        let progress = Arc::clone(&self.progress);
        crate::trace::mark(&format!("task.start {}", kind.title()));
        let player = self.drives.player();
        self.task = Some(thread::spawn(move || {
            let _player = drives::hold(&player);
            let _space = shown.and_then(|dest| space::watch(&progress, dest));
            let _span = crate::trace::span("task");
            // Sleep suspends USB and drops a disk-mode player mid-copy.
            let _awake = crate::keepawake::KeepAwake::new();
            let mut cb = |msg: &str, done: u64, total: u64| note(&progress, msg, done, total);
            work(&mut cb)
        }));
    }

    pub(super) fn poll_task(&mut self) {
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
            Ok(TaskResult::Scan(scanned, notes)) => {
                self.apply_scan(scanned, notes);
                self.scanned = true;
            }
            Ok(TaskResult::Ejected {
                name,
                scanned,
                notes,
                devices,
            }) => {
                self.apply_scan(scanned, notes);
                self.config.detected = devices;
                self.likes.forget();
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
            Ok(TaskResult::SyncPreview(logs, scanned, target)) => {
                let held = target.files;
                let removing = scanned.report.stale_files.len();
                let planned = scanned.report.plan.is_some();
                self.confirm.removals = shown_removals(&scanned.report);
                self.apply_dest_report(scanned);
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
                        self.confirm.note = shrink_note(self.config.is_ipod());
                    }
                    None => self.ask("Run the real sync now?", ConfirmAction::Sync),
                }
                if target.is_new {
                    let first = format!("First sync to {}.", target.line);
                    self.confirm.note = format!("{first} {}", self.confirm.note);
                }
            }
            Ok(TaskResult::CleanupPreview(logs, scanned, target)) => {
                let report = &scanned.report;
                let blocked = report.plan.is_none().then(|| report.blocked.clone());
                self.confirm.removals = shown_removals(report);
                self.apply_dest_report(scanned);
                if let Some(why) = blocked {
                    self.show_text("Cleanup preview", vec![why, "Nothing was changed.".into()]);
                    return;
                }
                self.show_text("Cleanup preview", logs);
                self.ask(
                    "Delete the stale files listed above?",
                    ConfirmAction::Cleanup,
                );
                self.confirm.note = format!("They are in {}.", target.line);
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
                    self.confirm.playlists = Some(pulled.plan);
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
                self.likes.session = Some(session);
                self.likes.plan = Some(plan);
                self.likes.row = 0;
                self.screen = Screen::Likes;
            }
            Ok(TaskResult::LikesLogs {
                session,
                plan,
                title,
                logs,
            }) => {
                self.likes.session = Some(session);
                self.likes.plan = Some(plan);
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
                    (n, true) => format!("saved: {} found", plural(n, "song")),
                    (n, false) => format!("saved: more than {} found", plural(n, "song")),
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
}

pub(super) fn spinner_frame(ms: u128) -> &'static str {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[(ms / 80) as usize % FRAMES.len()]
}

pub(super) fn elapsed_ms(p: &Progress) -> u128 {
    p.started.map(|t| clock::since(t).as_millis()).unwrap_or(0)
}

fn infer_unit(total: u64) -> ProgressUnit {
    if total >= 1024 * 1024 {
        ProgressUnit::Bytes
    } else {
        ProgressUnit::Count
    }
}

pub(super) fn note(progress: &Arc<Mutex<Progress>>, msg: &str, done: u64, total: u64) {
    let mut p = progress.lock().unwrap();
    p.message = msg.to_string();
    if p.started.is_none() {
        p.started = Some(Instant::now());
        p.run_seed = clock::ms();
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
        Some(at) => (prev - clock::since(at).as_secs_f64()).max(0.0),
        None => prev,
    };
    if raw < ticked || (raw > ticked * 1.25 && raw - ticked > 15.0) {
        p.eta_secs = Some(raw);
        p.eta_at = Some(now);
    }
}

pub(super) fn elapsed_secs(p: &Progress) -> f64 {
    p.started
        .map(|t| clock::since(t).as_secs_f64())
        .unwrap_or(0.0)
}

fn displayed_eta_secs(p: &Progress) -> Option<f64> {
    let secs = p.eta_secs?;
    let at = p.eta_at?;
    Some((secs - clock::since(at).as_secs_f64()).max(0.0))
}

pub(super) fn eta_label(p: &Progress) -> Option<(String, Color)> {
    if p.total == 0 {
        return None;
    }
    if p.done >= p.total {
        return Some(("finishing".into(), FAINT));
    }
    let elapsed = elapsed_secs(p);
    if p.ticks < 1 || elapsed < 0.4 {
        return Some(("estimating…".into(), FAINT));
    }
    let Some(secs) = displayed_eta_secs(p) else {
        return Some(("estimating…".into(), FAINT));
    };
    Some((format::human_eta_display(secs), AMBER))
}

fn rate_label(p: &Progress) -> Option<String> {
    let rate = blended_rate(p).filter(|b| *b > 0.0)?;
    match p.unit {
        ProgressUnit::Bytes if rate > 512.0 => Some(format::human_rate(rate)),
        ProgressUnit::Count if rate >= 10.0 => Some(format!("{rate:.0}/s")),
        ProgressUnit::Count if rate >= 0.05 => Some(format!("{rate:.1}/s")),
        _ => None,
    }
}

pub(super) fn meter_label(p: &Progress) -> String {
    if p.total == 0 {
        return "working…".into();
    }
    let ratio = (p.done as f64 / p.total as f64).clamp(0.0, 1.0);
    let amounts = match p.unit {
        ProgressUnit::Bytes => format!(
            "{} / {}",
            format::human_size(p.done),
            format::human_size(p.total)
        ),
        ProgressUnit::Count => format!("{} / {}", p.done, p.total),
    };
    let mut parts = vec![format!("{:.0}%", ratio * 100.0), amounts];
    if let Some(rate) = rate_label(p) {
        parts.push(rate);
    }
    parts.join("  ")
}

pub(super) fn dest_scan_report(config: &mut AppConfig, progress: ProgressFn) -> ScanReport {
    progress("Detecting Walkman...", 0, 0);
    let _ = config.refresh_drives();
    sync::build_scan_report(config, sync::ScanOpts::BEFORE_SYNC, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
    fn spinner_frames_advance() {
        assert_ne!(spinner_frame(0), spinner_frame(80));
        assert_eq!(spinner_frame(0), spinner_frame(800));
    }
}
