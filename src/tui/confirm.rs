//! Questions to say yes or no to, and what a yes does.

use std::collections::HashSet;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::Frame;

use super::scanned::{music_held, PlayerNotes, Scanned};
use super::task::{dest_scan_report, TaskKind, TaskResult};
use super::{App, Screen};
use crate::audiomuse;
use crate::eject;
use crate::likes;
use crate::playlists::IpodPlan;
use crate::rain;
use crate::secrets::{self, Place};
use crate::storage;
use crate::sync::{self, ScanReport};
use crate::ui::theme::{AMBER, MUTED, RED, TEXT};
use crate::ui::widgets::Form;
use crate::util::format::plural;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ConfirmAction {
    #[default]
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
    /// Move the secrets to another store (`ConfirmState::move_to`).
    MoveSecrets,
    /// Archive the app's 1Password item (`ConfirmState::old_copy`), its secrets moved.
    ArchiveOldCopy,
    /// Copy another player's chosen music (`ConfirmState::copy_from`) to the active one.
    CopySelection,
}

/// The question asked now, and what its yes needs.
#[derive(Default)]
pub(super) struct ConfirmState {
    pub(super) question: String,
    /// More words under the question (the shrink confirm's why).
    pub(super) note: String,
    pub(super) typed: String,
    pub(super) action: ConfirmAction,
    /// The removals the last sync or cleanup preview showed (folded paths).
    pub(super) removals: Arc<HashSet<String>>,
    /// A previewed iPod playlist plan.
    pub(super) playlists: Option<IpodPlan>,
    /// Where secrets are to be moved (`parse_store`).
    pub(super) move_to: String,
    /// Where secrets were kept before they were moved.
    pub(super) old_copy: Option<Place>,
    /// The player whose chosen music is to be copied.
    pub(super) copy_from: Option<String>,
}

impl App {
    pub(super) fn ask(&mut self, question: &str, action: ConfirmAction) {
        self.remember_parent();
        self.confirm.question = question.into();
        self.confirm.note.clear();
        self.confirm.typed.clear();
        self.confirm.action = action;
        self.screen = Screen::Confirm;
    }

    fn finish_confirm(&mut self) {
        match self.confirm.action {
            ConfirmAction::Sync | ConfirmAction::SyncLarge => {
                let mut config = self.config.clone();
                // an iPod's likes (5-star ratings) ride along in the same iTunesDB write
                self.likes.forget();
                let progress = Arc::clone(&self.progress);
                let confirmed = Arc::clone(&self.confirm.removals);
                let held = music_held(&self.config, self.report.as_ref());
                self.spawn(TaskKind::Sync, move |p| {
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
                        return TaskResult::sync_preview(logs, config, report);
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
                let confirmed = Arc::clone(&self.confirm.removals);
                self.spawn(TaskKind::Cleanup, move |p| {
                    let report = dest_scan_report(&mut config, p);
                    let extra = sync::unconfirmed_removals(&report, &confirmed);
                    if !extra.is_empty() {
                        let mut logs = removals_changed(&extra);
                        logs.extend(sync::cleanup_stale(&config, &report, true, p).logs);
                        return TaskResult::cleanup_preview(logs, config, report);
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
                let Some(plan) = self.confirm.playlists.take() else {
                    self.screen = self.overlay_back();
                    self.confirm.action = ConfirmAction::None;
                    return;
                };
                let mut config = self.config.clone();
                self.spawn("Writing playlists", move |p| {
                    let _ = config.refresh_drives();
                    let mut logs = Vec::new();
                    let done = match config.target_refusal() {
                        Some(why) => Err(why),
                        None => {
                            match config.refusal_for(&plan.root.join(&plan.dir).to_string_lossy()) {
                                Some(why) => Err(why),
                                None => crate::playlists::apply(&plan),
                            }
                        }
                    };
                    let written = match done {
                        Ok((written, removed)) => {
                            logs.push(format!(
                                "{} written, {} unchanged, {removed} removed",
                                plural(written, "playlist file"),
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
                let answer = std::mem::take(&mut self.confirm.move_to);
                self.move_secrets(&answer);
            }
            ConfirmAction::ArchiveOldCopy => {
                self.screen = self.overlay_back();
                if let Some(old) = self.confirm.old_copy.take() {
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
                                    notes: PlayerNotes::read(&config, &report),
                                    scanned: Scanned::new(config, report),
                                    devices,
                                }
                            });
                        }
                    }
                }
            }
            ConfirmAction::None => self.screen = self.overlay_back(),
        }
        self.confirm.action = ConfirmAction::None;
    }

    fn cancel_confirm(&mut self) {
        self.toast = match self.confirm.action {
            ConfirmAction::Restart => "it starts when you next open Media Ferry".into(),
            _ => "cancelled".into(),
        };
        self.confirm.action = ConfirmAction::None;
        self.confirm.typed.clear();
        self.screen = self.overlay_back();
    }

    fn submit_confirm(&mut self) {
        let answer = self.confirm.typed.trim().to_ascii_lowercase();
        if self.confirm.action == ConfirmAction::SyncLarge {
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

    pub(super) fn handle_confirm(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.cancel_confirm(),
            KeyCode::Enter => self.submit_confirm(),
            KeyCode::Backspace => {
                self.confirm.typed.pop();
            }
            KeyCode::Char('y') | KeyCode::Char('Y')
                if self.confirm.typed.is_empty()
                    && self.confirm.action != ConfirmAction::SyncLarge =>
            {
                self.confirm.typed = "y".into();
                self.finish_confirm();
            }
            KeyCode::Char('n') | KeyCode::Char('N') if self.confirm.typed.is_empty() => {
                self.cancel_confirm();
            }
            KeyCode::Char(c) if !c.is_control() => self.confirm.typed.push(c),
            _ => {}
        }
    }
}

/// Asks before something is done. A sync that removes much of what is on the
/// player asks in red, over the preview, and only for a typed "yes".
pub(super) fn draw_confirm(frame: &mut Frame, area: Rect, app: &App) {
    let (question, why) = (app.confirm.question.as_str(), app.confirm.note.as_str());
    let form = Form {
        title: "Confirm",
        accent: AMBER,
        words: match why {
            "" => &[(question, TEXT), ("", TEXT)],
            _ => &[(question, TEXT), ("", TEXT), (why, MUTED), ("", TEXT)],
        },
        typed: &app.confirm.typed,
        cursor: app.confirm.typed.chars().count(),
        hidden: false,
        keys: &[("y", "confirm"), ("n", "cancel")],
        note: "or type yes / no and ⏎",
    };
    let form = match app.confirm.action {
        ConfirmAction::SyncLarge => Form {
            title: question,
            accent: RED,
            words: &[(why, TEXT), ("", TEXT), ("Type yes to sync:", MUTED)],
            keys: &[("⏎", "confirm"), ("esc", "cancel")],
            note: "",
            ..form
        },
        _ => form,
    };
    form.draw(frame, area);
}

/// Removing more than 10 % of the files on the player (and more than a few)
/// asks for a typed "yes": the share removed, in percent.
/// The removals a preview showed, to hold the real run to.
pub(super) fn shown_removals(report: &ScanReport) -> Arc<HashSet<String>> {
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
            "Stopped: {} you were not shown would be removed too, such as {}.",
            plural(extra.len(), "file"),
            extra[0]
        ),
        "The library, playlists or player changed since the preview. No music was changed; this is the new preview:".into(),
        String::new(),
    ]
}

pub(super) fn large_removal(removing: usize, held: usize) -> Option<usize> {
    (held > 0 && removing > 20 && removing * 10 > held).then(|| (removing * 100).div_ceil(held))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::preview::{preview_from, shrink_note};
    use crate::tui::testing::render;

    #[test]
    fn shrink_confirm_is_drawn_over_the_preview() {
        let mut app = App::new();
        app.preview = Some(preview_from(
            &crate::sync::PlanDiff::default(),
            &Default::default(),
            &Default::default(),
        ));
        app.screen = Screen::Preview;
        app.ask(
            "Remove 412 of 3400 files (13% of the player's music)?",
            ConfirmAction::SyncLarge,
        );
        app.confirm.note = shrink_note(true);
        let body = render(&app, 120, 34);
        assert!(body.contains("MEDIA FERRY › PREVIEW"), "{body}");
        assert!(body.contains("Kept / not copied"), "{body}");
        assert!(body.contains("Remove 412 of 3400 files"), "{body}");
        assert!(body.contains("iTunesDB"), "{body}");
        assert!(body.contains("Type yes to sync:"), "{body}");
    }

    #[test]
    fn large_removals_need_a_typed_yes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        assert_eq!(large_removal(10, 50), None, "a few files never ask");
        assert_eq!(large_removal(30, 1000), None, "3 % is not large");
        assert_eq!(large_removal(120, 1000), Some(12));
        let mut app = App::new();
        app.ask("This removes …", ConfirmAction::SyncLarge);
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(
            app.screen == Screen::Confirm && !app.busy,
            "a lone y does not start the sync"
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.screen == Screen::Confirm, "y is not yes");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.screen != Screen::Confirm);
    }
}
