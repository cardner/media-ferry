//! Likes: what is liked where, and what applying them would change.

use std::sync::Arc;

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::confirm::ConfirmAction;
use super::progress::{liked_covers, tagged_line};
use super::task::{TaskKind, TaskResult};
use super::{draw_page_header, App, Screen};
use crate::likes;
use crate::sync::{self, AppConfig};
use crate::ui::theme::{fg, GREEN, LINE, MUTED, RED};
use crate::ui::widgets;
use crate::util::format::plural;
use crate::util::ProgressFn;

/// The Likes screen: what was read, what would be applied, and the row it is on.
#[derive(Default)]
pub(super) struct LikesView {
    pub(super) session: Option<likes::Session>,
    pub(super) plan: Option<likes::Plan>,
    pub(super) row: usize,
}

impl LikesView {
    /// What was just read, from its first row.
    pub(super) fn of(session: likes::Session, plan: likes::Plan) -> Self {
        Self {
            session: Some(session),
            plan: Some(plan),
            row: 0,
        }
    }

    /// To be read again: another player, or likes that a sync has changed.
    pub(super) fn forget(&mut self) {
        self.session = None;
        self.plan = None;
    }
}

impl App {
    fn ensure_likes(&mut self) {
        if self.likes.session.is_none() {
            self.likes.session = Some(likes::Session::new());
        }
    }

    fn refresh_likes(&mut self) {
        self.start_likes_refresh();
    }

    pub(super) fn start_likes_refresh(&mut self) {
        if self.busy {
            return;
        }
        let mut session = self.likes.session.take().unwrap_or_default();
        let mut config = self.config.clone();
        self.spawn("Loading likes", move |p| {
            reach(&mut config, &mut session, p);
            let mut status = |msg: &str| p(msg, 0, 0);
            let plan = session.refresh(&mut status);
            TaskResult::LikesReady { session, plan }
        });
    }

    pub(super) fn start_likes_apply(&mut self, dry_run: bool) {
        if self.busy {
            return;
        }
        let mut session = self.likes.session.take().unwrap_or_default();
        let mut config = self.config.clone();
        let progress = Arc::clone(&self.progress);
        let kind = match dry_run {
            true => TaskKind::LikesDryRun,
            false => TaskKind::LikesApply,
        };
        self.spawn(kind, move |p| {
            reach(&mut config, &mut session, p);
            let mut status = |msg: &str| p(msg, 0, 0);
            if session.plan.is_none() {
                session.refresh(&mut status);
            }
            if let Some(plan) = &session.plan {
                status("Finding album covers");
                let covers = liked_covers(&config.library(), plan);
                progress.lock().unwrap().covers = Arc::new(covers);
            }
            let (result, more) = match dry_run {
                true => (session.apply(true, &mut status), Vec::new()),
                false => sync::apply_likes(&config, &mut session, p),
            };
            let mut logs = result.logs;
            logs.extend(more);
            // iPod: write the new ratings to the iTunesDB, and with liked songs
            // always on copy the liked tracks it lacks
            if !dry_run && config.is_ipod() {
                logs.extend(sync::sync_playlist_tracks(&config, p).logs);
            }
            let mut status = |msg: &str| p(msg, 0, 0);
            let plan = session.refresh(&mut status);
            if !result.listenbrainz_failed.is_empty() {
                logs.push(format!(
                    "{} failed",
                    plural(result.listenbrainz_failed.len(), "ListenBrainz call")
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

    pub(super) fn handle_likes(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.likes.row = self.likes.row.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => self.likes.row += 1,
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
                if let Some(session) = self.likes.session.as_mut() {
                    session.config.conflict = if session.config.conflict == "liked" {
                        "latest".into()
                    } else {
                        "liked".into()
                    };
                    session.config.save_conflict();
                    self.toast = format!("conflict rule: {} wins", session.config.conflict);
                    self.refresh_likes();
                }
            }
            _ => {}
        }
    }

    pub(super) fn reload_likes_credentials(&mut self) {
        if let Some(session) = self.likes.session.as_mut() {
            session.reload_credentials();
        }
        self.likes.plan = None;
    }
}

/// Looks for a Walkman that syncs over Wi-Fi, as it may have come or gone since.
/// Its likes never go to another player that is plugged in.
fn reach(config: &mut AppConfig, session: &mut likes::Session, p: ProgressFn) {
    let player = config.settings.active_profile();
    if player.is_some_and(|p| !p.wifi_serial.is_empty()) {
        p("Looking for the Walkman", 0, 0);
        let _ = config.refresh_active();
    }
    session.follow(config);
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
        "Merged list: {}",
        plural(plan.desired.len(), "liked track")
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

pub(super) fn likes_summary_lines(app: &App) -> Vec<Line<'static>> {
    let Some(plan) = &app.likes.plan else {
        return vec![
            Line::from(Span::styled("not loaded — open Likes (5)", fg(MUTED))),
            Line::from(""),
            Line::from(Span::styled("device ⇄ ListenBrainz ⇄ MusicBee", fg(MUTED))),
        ];
    };
    let mut lines = vec![Line::from(format!(
        "Merged    {}",
        plural(plan.desired.len(), "liked track")
    ))];
    for name in ["device", "listenbrainz", "musicbee"] {
        let view = plan.views.get(name);
        let sink = plan.sinks.get(name);
        let available = view.map(|v| v.available).unwrap_or(false);
        let count = view.map(|v| v.count()).unwrap_or(0);
        let mut spans = vec![
            Span::styled(
                if available { "ok " } else { "-- " },
                if available { fg(GREEN) } else { fg(MUTED) },
            ),
            Span::raw(format!("{name:<9} {count:>4}")),
        ];
        if let Some(sink) = sink {
            if available && sink.enabled && (!sink.add.is_empty() || !sink.remove.is_empty()) {
                spans.push(Span::styled(format!("  +{}", sink.add.len()), fg(GREEN)));
                spans.push(Span::styled(format!(" -{}", sink.remove.len()), fg(RED)));
            }
        }
        lines.push(Line::from(spans));
    }
    let on_device: usize = plan.playlist.values().map(|p| p.len()).sum();
    lines.push(Line::from(format!(
        "Playlist  {} on the Walkman",
        plural(on_device, "track")
    )));
    lines
}

pub(super) fn draw_likes(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = widgets::page(area);
    draw_page_header(
        frame,
        chunks[0],
        app,
        "Likes",
        "device ⇄ ListenBrainz ⇄ MusicBee",
    );
    let rows = app
        .likes
        .plan
        .as_ref()
        .map(likes_rows)
        .unwrap_or_else(|| vec!["not loaded".into()]);
    let start = app.likes.row.min(rows.len().saturating_sub(1));
    let lines: Vec<Line> = rows[start..].iter().map(|s| tagged_line(s)).collect();
    frame.render_widget(
        Paragraph::new(lines).block(widgets::panel("", LINE)),
        chunks[2],
    );
    widgets::footer(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::sync::config::PLUGGED_IN;
    use crate::walkman::DetectedDevice;

    /// The user said yes for the Walkman, which does not answer.
    #[test]
    fn likes_for_a_walkman_never_go_to_an_ipod_that_is_plugged_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".sony-sync-serial"), "an-ipod").unwrap();
        std::fs::create_dir_all(dir.path().join("iPod_Control/iTunes")).unwrap();
        let ipod = dir.path().to_string_lossy();
        let ipod = DetectedDevice::new(&ipod, "", PlayerKind::Ipod);
        PLUGGED_IN.set(Some(vec![ipod]));

        let mut config = crate::tui::testing::settings_app(PlayerKind::Stock).config;
        config.settings.auto_detect_drives = true;
        // never paired here, so nobody is asked on the network
        let mut profile = config.settings.active_profile_mut().clone();
        profile.wifi_serial = "away01".into();
        let walkman = "musicos-away01".to_string();
        config.settings.devices = [(walkman.clone(), profile)].into();
        config.settings.active_device.clone_from(&walkman);
        let mut session = likes::Session::with_loves(&config, None);
        let mut other = config.clone();
        reach(&mut config, &mut session, &mut |_, _, _| {});
        assert_eq!(config.settings.active_device, walkman);
        assert!(!config.is_ipod() && config.settings.wifi_route().is_none());

        // a rescan may take it
        let _ = other.refresh_drives();
        assert!(other.is_ipod());
        PLUGGED_IN.set(None);
    }
}
