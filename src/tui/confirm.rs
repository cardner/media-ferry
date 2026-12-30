//! Questions to say yes or no to, and what a yes does.

use std::collections::HashSet;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::Frame;

use super::forget::Going;
use super::{App, Screen};
use crate::playlists::{IpodPlan, SyncPlaylists};
use crate::secrets::Place;
use crate::storage;
use crate::sync::ScanReport;
use crate::ui::theme::{AMBER, MUTED, RED, TEXT};
use crate::ui::widgets::Form;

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
    /// Take the second music folder out of the library.
    DropSecondFolder,
    /// End the pairing with a Walkman (`ConfirmState::forget`).
    ForgetWalkman,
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
    /// The iPod playlists the last sync preview showed.
    pub(super) sync_playlists: Option<SyncPlaylists>,
    /// A previewed iPod playlist plan.
    pub(super) playlists: Option<IpodPlan>,
    /// Where secrets are to be moved (`parse_store`).
    pub(super) move_to: String,
    /// Where secrets were kept before they were moved.
    pub(super) old_copy: Option<Place>,
    /// The player whose chosen music is to be copied.
    pub(super) copy_from: Option<String>,
    pub(super) forget: Option<Going>,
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

    /// Yes: goes back to where the question was asked, and does it.
    fn finish_confirm(&mut self) {
        let action = std::mem::take(&mut self.confirm.action);
        self.screen = self.overlay_back();
        match action {
            ConfirmAction::None => {}
            ConfirmAction::Sync | ConfirmAction::SyncLarge => self.start_sync(),
            ConfirmAction::Cleanup => self.start_cleanup(),
            ConfirmAction::Scrobbles => self.start_scrobbles(),
            ConfirmAction::AudioMuse => self.start_audiomuse(),
            ConfirmAction::PullPlaylists if self.config.is_ipod() => self.pull_playlists(),
            // a Walkman: AudioMuse's own preview and confirm
            ConfirmAction::PullPlaylists => self.do_audiomuse(),
            ConfirmAction::ApplyPlaylists => self.write_playlists(),
            ConfirmAction::LikesApply => self.start_likes_apply(false),
            ConfirmAction::IpodDb => self.start_ipod_db(),
            ConfirmAction::Eject => self.start_eject(),
            ConfirmAction::DeleteOldCredentials => {
                self.toast = match crate::credentials::delete_old_file() {
                    Ok(()) => "old credentials file deleted".into(),
                    Err(e) => format!("could not delete it: {e}"),
                };
            }
            ConfirmAction::InstallUpdate => self.install_update(),
            ConfirmAction::Restart => {
                self.restart = true;
                self.should_quit = true;
            }
            ConfirmAction::MoveSecrets => {
                let answer = std::mem::take(&mut self.confirm.move_to);
                self.move_secrets(&answer);
            }
            ConfirmAction::ArchiveOldCopy => self.archive_old_copy(),
            ConfirmAction::CopySelection => self.copy_selection(),
            ConfirmAction::DropSecondFolder => self.drop_second_folder(),
            ConfirmAction::ForgetWalkman => self.start_forgetting(),
        }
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

/// Removing more than 10 % of the songs on the player (and more than a few)
/// asks for a typed "yes": the share removed, in percent.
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
            "Remove 412 of 3400 songs (13% of the player's music)?",
            ConfirmAction::SyncLarge,
        );
        app.confirm.note = shrink_note(true);
        let body = render(&app, 120, 34);
        assert!(body.contains("MEDIA FERRY › PREVIEW"), "{body}");
        assert!(body.contains("Kept / not copied"), "{body}");
        assert!(body.contains("Remove 412 of 3400 songs"), "{body}");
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
