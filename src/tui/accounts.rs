//! Accounts: saving them, checking them with their server, and moving their
//! secrets to another store.

use anyhow::Result;

use super::confirm::ConfirmAction;
use super::task::{SettingResult, TaskResult};
use super::App;
use crate::credentials::{Credentials, Moved};
use crate::listenbrainz::ListenBrainz;
use crate::navidrome;
use crate::secrets::{self, Place, Store};
use crate::settings;
use crate::util::format::plural;

impl App {
    /// Asks before secrets are moved to `answer` (`parse_store`).
    pub(super) fn ask_to_move(&mut self, answer: String) {
        let Some((to, ..)) = parse_store(&answer) else {
            self.toast = "type a vault, or Vault@account".into();
            return;
        };
        self.confirm.move_to = answer;
        self.ask(
            &format!("Move your secrets to {}?", to.name()),
            ConfirmAction::MoveSecrets,
        );
        self.confirm.note = "They are checked there before the old ones are removed.".into();
    }

    /// Saves accounts, then says `done`. A secret kept in another store is
    /// saved by a task, as that store may ask the user.
    pub(super) fn save_accounts(&mut self, pairs: &[(&'static str, &str)], done: String) {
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
                TaskResult::Setting(SettingResult::AccountsSaved(save().map(Box::new), done))
            });
        } else {
            self.finish_accounts(save(), done);
        }
    }

    pub(super) fn finish_accounts(&mut self, result: Result<Credentials, String>, done: String) {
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
    pub(super) fn move_secrets(&mut self, answer: &str) {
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
            TaskResult::Setting(SettingResult::SecretsMoved(
                to,
                Credentials::move_secrets(to, &vault, &account),
            ))
        });
    }

    pub(super) fn finish_move(&mut self, to: Store, result: Result<Moved, String>) {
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
            n => format!("{} moved to {}", plural(n, "secret"), to.name()),
        };
        if !moved.note.is_empty() {
            self.toast = format!("{}, but {}", self.toast, moved.note);
        }
        if moved.left.is_some() {
            self.confirm.old_copy = moved.left;
            self.ask(
                "Archive the Media Ferry item in 1Password?",
                ConfirmAction::ArchiveOldCopy,
            );
            self.confirm.note = "It still holds a copy of the secrets just moved.".into();
        }
    }

    pub(super) fn check_token(&mut self, token: String) {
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
            TaskResult::Setting(SettingResult::TokenChecked { token, result })
        });
    }

    pub(super) fn check_navidrome_key(&mut self, key: String) {
        let url = self.config.credentials.navidrome_url.clone();
        if url.trim().is_empty() {
            self.toast = "set the Navidrome URL first — key not saved".into();
            return;
        }
        self.spawn("Checking Navidrome API key", move |p| {
            p("Contacting Navidrome...", 0, 0);
            let result = navidrome::check_api_key(&url, &key);
            TaskResult::Setting(SettingResult::NavidromeKeyChecked { key, result })
        });
    }

    pub(super) fn finish_navidrome_key(
        &mut self,
        key: String,
        result: Result<String, navidrome::KeyProblem>,
    ) {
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

    pub(super) fn finish_token_check(&mut self, token: String, result: Result<String, String>) {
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

    /// Archives the app's 1Password item, once its secrets are elsewhere.
    pub(super) fn archive_old_copy(&mut self) {
        let Some(old) = self.confirm.old_copy.take() else {
            return;
        };
        self.spawn("Archiving the old copy", move |p| {
            p("Asking 1Password...", 0, 0);
            let done = secrets::discard(&old).map_err(|t| t.to_string());
            TaskResult::Setting(SettingResult::OldCopyArchived(done))
        });
    }
}

pub(super) fn accounts_status(app: &App) -> settings::Status {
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

/// A server's address, saying so when its secret is sent unencrypted.
pub(super) fn server_value(creds: &Credentials, field: &str, shown: String) -> String {
    if creds.sent_in_the_clear(field) {
        format!("{shown} · http: not encrypted")
    } else {
        shown
    }
}

/// Whether a secret is set and where, and nothing of what it is.
pub(super) fn secret_value(creds: &Credentials, field: &str) -> String {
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
pub(super) fn store_value(place: &Place) -> String {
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
pub(super) fn parse_store(answer: &str) -> Option<(Store, String, String)> {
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
pub(super) fn is_reference(typed: &str) -> bool {
    secrets::reference(typed).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testing::render;
    use crate::tui::Screen;

    #[test]
    fn the_old_copy_is_asked_about_and_failures_say_so() {
        use crate::credentials::Moved;
        use crate::secrets::{Place, Store};
        let mut app = App::new();
        app.screen = Screen::Settings;
        app.finish_move(Store::Keychain, Err("1Password was not unlocked".into()));
        assert_eq!(app.toast, "nothing was moved: 1Password was not unlocked");
        assert!(app.screen == Screen::Settings);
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
        assert!(app.screen == Screen::Confirm);
        assert!(render(&app, 120, 34).contains("Archive the Media Ferry item"));
    }
}
