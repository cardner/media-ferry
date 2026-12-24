//! The box to type an answer in, and where each answer goes.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::Frame;

use super::accounts::is_reference;
use super::settings_screen::limit;
use super::task::{SettingResult, TaskResult};
use super::{App, Screen};
use crate::credentials::Credentials;
use crate::settings::{Account, PromptKind};
use crate::storage;
use crate::ui::theme::{AMBER, MUTED};
use crate::ui::widgets::Form;
use crate::walkman;

/// What is asked for, and what is typed so far.
#[derive(Default)]
pub(super) struct PromptState {
    pub(super) label: String,
    pub(super) kind: PromptKind,
    pub(super) typed: String,
    /// In characters, not bytes.
    pub(super) cursor: usize,
}

impl PromptState {
    fn len(&self) -> usize {
        self.typed.chars().count()
    }

    /// Keeps what an edit gave: the text and where the cursor went.
    fn set(&mut self, (typed, cursor): (String, usize)) {
        self.typed = typed;
        self.cursor = cursor;
    }

    pub(super) fn insert(&mut self, c: char) {
        self.set(insert_at(&self.typed, self.cursor, c));
    }

    fn clear(&mut self) {
        self.set((String::new(), 0));
    }
}

impl App {
    pub(super) fn prompt(&mut self, label: &str, kind: PromptKind) {
        self.remember_parent();
        let typed = prompt_seed(self, kind);
        self.prompt = PromptState {
            label: label.into(),
            kind,
            cursor: typed.chars().count(),
            typed,
        };
        self.screen = Screen::Prompt;
    }

    pub(super) fn apply_prompt(&mut self) {
        let kind = self.prompt.kind;
        let answer = self.prompt.typed.trim().to_string();
        let back = self.overlay_back();
        // an empty vault is the usual one, and an empty list of albums is one to save
        let may_be_empty = matches!(kind, PromptKind::Vault | PromptKind::Excluded);
        if answer.is_empty() && !may_be_empty {
            self.screen = back;
            return;
        }
        match kind {
            PromptKind::Vault => {
                self.screen = back;
                return self.ask_to_move(format!("1password {answer}"));
            }
            PromptKind::FirstFolder => {
                self.screen = back;
                return self.try_first_folder(&answer);
            }
            PromptKind::MusicFolder | PromptKind::PlaylistFolder => {
                self.screen = back;
                return self.set_folder(kind == PromptKind::MusicFolder, &answer);
            }
            PromptKind::Account(account) => return self.set_account(account, &answer, back),
            PromptKind::Name => self.config.set_device_name(&answer),
            PromptKind::Internal | PromptKind::Sd => {
                let refusal = self.config.guard().refusal(&answer);
                if let Some(why) = refusal.as_ref().filter(|r| r.is_final()) {
                    self.toast = format!("not saved: {why}");
                    self.screen = back;
                    return;
                }
                if kind == PromptKind::Sd {
                    self.config.set_sd_drive(&answer);
                } else {
                    self.config.set_internal_drive(&answer);
                }
                if let Some(why) = refusal {
                    self.toast = format!("saved, but: {why}");
                }
            }
            PromptKind::InternalMax => {
                if let Ok(n) = answer.parse() {
                    self.config.set_internal_max_gb(n);
                }
            }
            PromptKind::SdMax => {
                if let Ok(n) = answer.parse() {
                    self.config.set_sd_max_gb(n);
                }
            }
            PromptKind::ZuneFfmpeg => {
                self.config.settings.zune_ffmpeg = unless_cleared(&answer).into();
                self.toast = crate::zune::convert::status(&self.config.settings.zune_ffmpeg);
            }
            PromptKind::ZuneKeys => {
                self.config.settings.zune_key_file = unless_cleared(&answer).into();
                self.toast = crate::zune::keys::status(&self.config.settings.zune_key_file);
            }
            PromptKind::Workers => {
                if let Ok(n) = answer.parse::<u32>() {
                    self.config.settings.copy_workers = n.max(1);
                }
            }
            PromptKind::PodcastMax => match answer.parse::<f64>() {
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
            PromptKind::Excluded => self.config.settings.excluded_albums = answer,
        }
        if self.save_settings() && self.toast.is_empty() {
            self.toast = "saved".into();
        }
        self.screen = back;
    }

    /// Saves an account's address, name or secret, or clears it. What its server
    /// can check is checked first.
    fn set_account(&mut self, account: Account, answer: &str, back: Screen) {
        use Account::{ListenBrainzToken, NavidromeKey, PodcastIndexKey, PodcastIndexSecret};
        let checked = matches!(
            account,
            ListenBrainzToken | NavidromeKey | PodcastIndexKey | PodcastIndexSecret
        );
        if checked && self.busy {
            return;
        }
        let value = unless_cleared(answer);
        // where 1Password has a secret is saved as it is
        let secret = !value.is_empty() && !is_reference(value);
        match account {
            ListenBrainzToken if secret => return self.check_token(value.into()),
            NavidromeKey if secret => return self.check_navidrome_key(value.into()),
            _ => self.screen = back,
        }
        let done = match (account, value.is_empty()) {
            (ListenBrainzToken, true) => "ListenBrainz token cleared",
            (ListenBrainzToken, false) => "saved — ⏎ on ListenBrainz user checks it",
            (NavidromeKey, true) => "Navidrome API key cleared",
            (_, true) => "cleared",
            (_, false) => "saved",
        };
        let mut pairs = vec![(account.field(), value)];
        if account == ListenBrainzToken {
            pairs.push(("listenbrainz_user", ""));
        }
        self.save_accounts(&pairs, done.into());
        // in another store it is still being saved
        let saved = !self.busy && !value.is_empty() && self.toast == done;
        if saved && matches!(account, PodcastIndexKey | PodcastIndexSecret) {
            self.check_podcast_index();
        }
    }

    /// Tries the Podcast Index key and secret just saved, once there are both.
    fn check_podcast_index(&mut self) {
        let creds = &self.config.credentials;
        if let Some((key, secret)) = creds.podcastindex() {
            self.spawn("Checking Podcast Index", move |p| {
                p("Contacting Podcast Index...", 0, 0);
                TaskResult::Setting(SettingResult::PodcastIndexChecked(
                    crate::podcast::search::check_index(key, secret),
                ))
            });
            return;
        }
        self.toast = match creds.has("podcastindex_key") {
            false => "saved — it needs the Podcast Index key too".into(),
            true => "saved — it needs the Podcast Index secret too".into(),
        };
    }

    /// Saves the library or playlist folder once it is one that can be used,
    /// then counts the library's songs, so a wrong folder shows at once.
    fn set_folder(&mut self, library: bool, typed: &str) {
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
        let field = if library {
            &mut settings.source_dir
        } else {
            &mut settings.playlist_dir
        };
        let before = std::mem::replace(field, path);
        if !self.save_settings() {
            let settings = &mut self.config.settings;
            if library {
                settings.source_dir = before;
            } else {
                settings.playlist_dir = before;
            }
            return;
        }
        if !there {
            self.toast = "saved, but not connected now".into();
        } else if library {
            let folder = self.config.source_dir();
            self.spawn("Checking the library folder", move |p| {
                p("Counting songs...", 0, 0);
                let time = std::time::Duration::from_secs(5);
                let (songs, all) = storage::count_audio(&folder, 10_000, time);
                TaskResult::Setting(SettingResult::LibraryCounted(songs, all))
            });
        } else {
            self.toast = "saved".into();
        }
    }

    pub(super) fn handle_prompt(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let asked = &mut self.prompt;
        match key.code {
            KeyCode::Esc => self.screen = self.overlay_back(),
            KeyCode::Enter => self.apply_prompt(),
            KeyCode::Backspace if ctrl => asked.clear(),
            KeyCode::Char('u') if ctrl => asked.clear(),
            KeyCode::Backspace => asked.set(backspace_at(&asked.typed, asked.cursor)),
            KeyCode::Delete => asked.set(delete_at(&asked.typed, asked.cursor)),
            KeyCode::Left => asked.cursor = asked.cursor.saturating_sub(1),
            KeyCode::Right => asked.cursor = (asked.cursor + 1).min(asked.len()),
            KeyCode::Home => asked.cursor = 0,
            KeyCode::End => asked.cursor = asked.len(),
            KeyCode::Char(c) if !c.is_control() && !ctrl => asked.insert(c),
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

/// What the box starts with: what is saved now.
pub(super) fn prompt_seed(app: &App, kind: PromptKind) -> String {
    let config = &app.config;
    let limit = |of| limit(config, of).to_string();
    match kind {
        PromptKind::FirstFolder | PromptKind::Vault => String::new(),
        PromptKind::MusicFolder => config.source_dir(),
        PromptKind::PlaylistFolder => config.playlist_dir(),
        PromptKind::Excluded => config.settings.excluded_albums.clone(),
        PromptKind::Name => config.device_name(),
        PromptKind::InternalMax => limit(|p| p.internal_max_gb),
        PromptKind::SdMax => limit(|p| p.sd_max_gb),
        PromptKind::PodcastMax => limit(|p| p.podcasts.max_gb),
        PromptKind::Internal => config.internal_drive(),
        PromptKind::Sd => config.sd_drive(),
        PromptKind::ZuneKeys => config.settings.zune_key_file.clone(),
        PromptKind::ZuneFfmpeg => config.settings.zune_ffmpeg.clone(),
        PromptKind::Workers => config.settings.copy_workers.to_string(),
        PromptKind::Account(account) => match account {
            Account::ListenBrainzUrl => config.credentials.listenbrainz_url.clone(),
            Account::AudioMuseUrl => config.credentials.audiomuse_url.clone(),
            Account::NavidromeUrl => config.credentials.navidrome_url.clone(),
            Account::NavidromeUser => config.credentials.navidrome_user.clone(),
            // secrets start empty: paste a new one, or type - to clear
            Account::ListenBrainzToken
            | Account::AudioMuseToken
            | Account::NavidromeKey
            | Account::NavidromePassword
            | Account::PodcastIndexKey
            | Account::PodcastIndexSecret
            | Account::FanartKey => String::new(),
        },
    }
}

/// Typed into a prompt to clear the saved value.
pub(super) const CLEAR: &str = "-";

fn unless_cleared(answer: &str) -> &str {
    match answer {
        CLEAR => "",
        value => value,
    }
}

/// Whether what is typed is hidden.
pub(super) fn is_secret_prompt(kind: PromptKind) -> bool {
    matches!(kind, PromptKind::Account(account) if Credentials::is_secret(account.field()))
}

pub(super) fn draw_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let form = Form {
        title: "Type",
        accent: AMBER,
        words: &[(&app.prompt.label, MUTED)],
        typed: &app.prompt.typed,
        cursor: app.prompt.cursor,
        hidden: is_secret_prompt(app.prompt.kind),
        keys: &[
            ("⏎", "save"),
            ("esc", "cancel"),
            ("←→", "move"),
            ("^U", "clear"),
        ],
        note: "",
    };
    form.draw(frame, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::draw;

    #[test]
    fn insert_and_backspace_keep_typed_text() {
        let (buf, cur) = insert_at("ac", 1, 'b');
        assert_eq!((buf.as_str(), cur), ("abc", 2));
        let (buf, cur) = backspace_at("abc", 2);
        assert_eq!((buf.as_str(), cur), ("ac", 1));
    }

    #[test]
    fn prompt_screen_shows_what_was_typed() {
        let mut app = App::new();
        app.screen = Screen::Prompt;
        app.overlay_parent = Screen::Settings;
        app.prompt.label = "Source library".into();
        app.prompt.kind = PromptKind::MusicFolder;
        app.prompt.typed = "D:\\Music\\Library".into();
        app.prompt.cursor = app.prompt.typed.chars().count();
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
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
}
