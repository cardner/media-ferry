//! The box to type an answer in, and where each answer goes.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::Frame;

use super::accounts::is_reference;
use super::settings_screen::limit;
use super::task::TaskResult;
use super::{App, Screen};
use crate::storage;
use crate::ui::theme::{AMBER, MUTED};
use crate::ui::widgets::Form;
use crate::walkman;

impl App {
    pub(super) fn prompt(&mut self, label: &str, kind: &str) {
        self.remember_parent();
        self.prompt_label = label.into();
        self.prompt_kind = kind.into();
        self.prompt_buf = prompt_seed(self, kind);
        self.prompt_cursor = self.prompt_buf.chars().count();
        self.screen = Screen::Prompt;
    }

    pub(super) fn prompt_insert(&mut self, c: char) {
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

    pub(super) fn apply_prompt(&mut self) {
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

    pub(super) fn handle_prompt(&mut self, key: KeyEvent) {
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

pub(super) fn prompt_seed(app: &App, kind: &str) -> String {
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

/// Typed into a credential prompt to clear the saved value.
pub(super) const CLEAR: &str = "-";

pub(super) fn credential_field(kind: &str) -> &'static str {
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

pub(super) fn is_secret_prompt(kind: &str) -> bool {
    matches!(
        kind,
        "lb_token" | "am_token" | "nd_password" | "nd_key" | "pi_key" | "pi_secret" | "fanart_key"
    )
}

pub(super) fn draw_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let form = Form {
        title: "Type",
        accent: AMBER,
        words: &[(&app.prompt_label, MUTED)],
        typed: &app.prompt_buf,
        cursor: app.prompt_cursor,
        hidden: is_secret_prompt(&app.prompt_kind),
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
        app.prompt_label = "Source library".into();
        app.prompt_kind = "source_dir".into();
        app.prompt_buf = "D:\\Music\\Library".into();
        app.prompt_cursor = app.prompt_buf.chars().count();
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
