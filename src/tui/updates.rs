//! Offering a new version, putting it in place and starting it.

use crate::settings::{Job, SettingId};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;

use super::confirm::ConfirmAction;
use super::task::{SettingResult, TaskKind, TaskResult};
use super::{App, Screen};
use crate::secrets::Store;
use crate::update;
use crate::util::format;

impl App {
    /// After the first scan, when nothing else runs: clears up after an update
    /// that worked, and looks for the next one. Each turn of the main loop.
    pub(super) fn poll_updates(&mut self) {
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

    pub(super) fn ask_to_update(&mut self) {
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
            format::human_size(new.size)
        );
        self.ask(&question, ConfirmAction::InstallUpdate);
        let keychain = self.config.credentials.place.store == Store::Keychain;
        self.confirm.note = match keychain && cfg!(target_os = "macos") {
            true => "Your settings are kept. macOS will ask again before the new version may read your keychain.",
            false => "Your settings are kept.",
        }
        .into();
    }

    pub(super) fn install_update(&mut self) {
        let Some(new) = self.updates.available().cloned() else {
            return;
        };
        let cancel = Arc::clone(&self.updates.cancel);
        cancel.store(false, Ordering::Relaxed);
        self.spawn(TaskKind::Update, move |p| {
            let source = update::Source::of_this_app();
            let program = crate::paths::program_dir();
            let done = update::install(&source, &new, &program, &cancel, p);
            TaskResult::Setting(SettingResult::Updated(new.version, done))
        });
    }

    pub(super) fn finish_update(&mut self, version: String, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.updates.replaced = Some(version);
                self.page.go_to(SettingId::Job(Job::Restart));
                self.ask_to_restart();
            }
            Err(why) if why == update::CANCELLED => self.toast = "update cancelled".into(),
            Err(why) => self.toast = format!("not updated: {why}"),
        }
    }

    pub(super) fn ask_to_restart(&mut self) {
        if let Some(version) = &self.updates.replaced {
            let question = format!("Media Ferry {version} is installed. Restart now?");
            self.ask(&question, ConfirmAction::Restart);
        }
    }
}

/// How this version stands to the latest.
pub(super) fn version_value(app: &App) -> String {
    let updates = &app.updates;
    let stands = match (&updates.replaced, updates.available()) {
        (Some(new), _) => format!("{new} starts after a restart"),
        (None, Some(new)) => format!("{} is ready", new.version),
        _ if updates.checking() => "checking…".into(),
        _ if updates.checked_at() == 0 => "not checked yet".into(),
        _ => {
            let when = format::ago_short(updates.checked_at() as f64);
            format!("up to date · checked {when}")
        }
    };
    format!("{} · {stands}", update::CURRENT)
}

/// The dashboard's line about an update, and what `u` does.
pub(super) fn update_line(app: &App) -> Option<(String, &'static str)> {
    if let Some(new) = &app.updates.replaced {
        return Some((format!("Media Ferry {new} is installed"), "restart"));
    }
    let new = app.updates.available()?;
    Some((format!("Media Ferry {} is ready", new.version), "update"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::PlayerKind;
    use crate::tui::testing::{render, settings_app};

    #[test]
    fn an_update_is_offered_installed_and_restarted_only_on_a_yes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = settings_app(PlayerKind::Cinder);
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
        assert!(app.text.rows.contains(&crate::update::install_line()));

        app.updates.installed = true;
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        assert!(app.confirm.action == ConfirmAction::InstallUpdate && !app.busy);
        let body = render(&app, 80, 24);
        assert!(
            body.contains("6.1 MB") && body.contains("Your settings are kept."),
            "{body}"
        );
        press(&mut app, KeyCode::Char('n'));
        assert!(!app.busy && app.toast == "cancelled");

        // esc stops the download, not the app
        app.begin(TaskKind::Update);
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
        assert!(update_line(&app).unwrap().0.contains("is ready"));

        app.finish_update("999.0.0".into(), Ok(()));
        assert!(app.confirm.action == ConfirmAction::Restart);
        press(&mut app, KeyCode::Char('n'));
        assert!(!app.should_quit && !app.restart);
        app.screen = Screen::Dashboard;
        assert!(render(&app, 120, 40).contains("is installed"));
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'));
        assert!(app.should_quit && app.restart);
    }
}
