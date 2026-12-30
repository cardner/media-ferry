//! Forgetting a Walkman on Wi-Fi: the reverse of pairing with it (`tui::wifi`).
//!
//! The approval is withdrawn on the Walkman if it answers, and removed here in
//! any case. Only then does its profile change, so that one that could not be
//! forgotten whole is still there to be forgotten.

use std::path::{Path, PathBuf};

use super::confirm::ConfirmAction;
use super::task::TaskResult;
use super::{App, Screen};
use crate::credentials::{walkman_field, Credentials};
use crate::musicos::client::Kind;
use crate::musicos::{find, player, saved, Token};
use crate::sync;

/// The Walkman to forget, and where the screen goes after.
#[derive(Clone)]
pub(super) struct Going {
    serial: String,
    /// The address it had last.
    last: String,
    name: String,
    /// Where the outcome is saved.
    pub(super) settings: PathBuf,
    pub(super) credentials: PathBuf,
    back: Screen,
}

/// What became of its approval.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Approval {
    /// It ended, or had ended before.
    Over,
    /// The Walkman could not be told: why.
    StillThere(String),
}

impl App {
    /// Asks whether to forget the player saved as `key`.
    pub(super) fn ask_to_forget(&mut self, key: &str) {
        if self.busy {
            self.toast = "wait for the current task to finish first".into();
            return;
        }
        let devices = &self.config.settings.devices;
        let Some(player) = devices.get(key).filter(|p| !p.wifi_serial.is_empty()) else {
            self.toast = "it was never paired over Wi-Fi: there is nothing to forget".into();
            return;
        };
        let name = match player.name.is_empty() {
            true => "this Walkman".into(),
            false => player.name.clone(),
        };
        let by_cable = player.is_known_by_cable();
        let going = Going {
            serial: player.wifi_serial.clone(),
            last: player.wifi_address.clone(),
            name,
            settings: crate::paths::settings_path(),
            credentials: Credentials::path(),
            back: self.screen,
        };
        let (question, note) = match by_cable {
            true => (
                format!("Stop syncing {} over Wi-Fi?", going.name),
                "Its chosen music and settings stay, for its cable. To sync it over Wi-Fi again, pair it again.",
            ),
            false => (
                format!("Forget {}?", going.name),
                "The music chosen for it here is forgotten too. What is on the Walkman stays there.",
            ),
        };
        self.ask(&question, ConfirmAction::ForgetWalkman);
        self.confirm.note = note.into();
        self.confirm.forget = Some(going);
    }

    pub(super) fn start_forgetting(&mut self) {
        let Some(going) = self.confirm.forget.take() else {
            return;
        };
        crate::secrets::forget_trouble();
        let creds = self.config.credentials.clone();
        self.spawn("Forgetting the Walkman", move |p| {
            p("Withdrawing its approval...", 0, 0);
            let done = withdraw(creds, &going.credentials, &going.serial, &going.last);
            TaskResult::Forgotten { going, done }
        });
    }

    pub(super) fn finish_forgetting(
        &mut self,
        going: &Going,
        done: Result<(Box<Credentials>, Approval), String>,
    ) {
        self.screen = going.back;
        self.page.loaded = None;
        let (creds, approval) = match done {
            Ok(done) => done,
            Err(why) => {
                self.toast = format!("{} is not forgotten: {why}", going.name);
                return;
            }
        };
        self.config.credentials = *creds;
        let before = self.config.settings.clone();
        let active = before.active_profile();
        let was_active = active.is_some_and(|p| p.wifi_serial == going.serial);
        saved::forget(&mut self.config.settings, &going.serial);
        if let Err(e) = self.config.settings.save_to(&going.settings) {
            self.config.settings = before;
            self.toast = format!("could not save sync.json: {e}");
            return;
        }
        player::forget(&going.serial);
        sync::forget_unsaved(&going.serial);
        self.devices_idx = 0;
        if was_active {
            self.config.settings.over_wifi = Default::default();
            self.set_report(None);
            self.plan_shown = false;
            self.likes.forget();
        }
        match approval {
            Approval::Over => {
                self.toast = format!("{} is forgotten, and its approval withdrawn", going.name);
            }
            Approval::StillThere(why) => self.show_text(
                "Forgotten on this computer",
                vec![
                    format!("{} is forgotten here, but could not be told: {why}.", going.name),
                    String::new(),
                    "Its side of the approval ends by itself, 30 days after you gave it. To end it now,".into(),
                    "open the Walkman's web page and withdraw Media Ferry's access there.".into(),
                ],
            ),
        }
    }
}

/// Ends the approval on the Walkman, and removes the token here. An error when
/// the token stays here.
fn withdraw(
    mut creds: Credentials,
    file: &Path,
    serial: &str,
    last: &str,
) -> Result<(Box<Credentials>, Approval), String> {
    let store = creds.place.store.name();
    let token = creds
        .walkman_token(serial)
        .map_err(|why| format!("its approval cannot be read: {why}"))?;
    let Some(token) = token else {
        let why = "its approval is not saved here any more".into();
        return Ok((Box::new(creds), Approval::StillThere(why)));
    };
    let told = find::locate_soon(serial, last)
        .and_then(|found| found.sign_in(serial, Token::new(token)))
        .and_then(|client| client.sign_out());
    let approval = match told {
        Ok(()) => Approval::Over,
        Err(t) if t.kind == Kind::SignedOut => Approval::Over,
        Err(t) => Approval::StillThere(t.text.trim_end_matches('.').to_string()),
    };
    creds
        .store_in(file, &walkman_field(serial), "")
        .map_err(|why| format!("its approval could not be removed from {store}: {why}"))?;
    Ok((Box::new(creds), approval))
}
