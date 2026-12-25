//! The first-run screen, which asks for the music folder (`crate::welcome`).

use crate::settings::PromptKind;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use super::task::TaskResult;
use super::{App, Screen};
use crate::storage;
use crate::sync;
use crate::ui::theme::{bold, fg, AMBER, MUTED};
use crate::ui::widgets;
use crate::util::format::plural;
use crate::walkman;

impl App {
    /// At launch: asks for the library folder if there is none, else scans.
    pub(super) fn start(&mut self) {
        let settings = &self.config.settings;
        if settings.problem.is_empty() && self.config.source_dir().is_empty() {
            self.usual_folder =
                crate::welcome::usual_folder().map(|p| p.to_string_lossy().into_owned());
            self.screen = Screen::Welcome;
        } else {
            self.rescan();
        }
    }

    pub(super) fn handle_welcome(&mut self, code: KeyCode) {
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
                    "type" => self.prompt(WELCOME_PROMPT, PromptKind::FirstFolder),
                    _ => self.skip_welcome(),
                }
            }
            KeyCode::Esc => self.skip_welcome(),
            KeyCode::Char('q') => self.should_quit = true,
            // a folder dragged into the window arrives as typed text
            KeyCode::Char(c @ ('/' | '\\' | '~' | '"' | '\'')) => {
                self.toast.clear();
                self.prompt(WELCOME_PROMPT, PromptKind::FirstFolder);
                self.prompt.insert(c);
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
    pub(super) fn try_first_folder(&mut self, typed: &str) {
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

    pub(super) fn finish_first_folder(
        &mut self,
        folder: String,
        found: Result<(usize, bool), String>,
    ) {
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
        self.toast = format!("{more}{} found", plural(songs, "song"));
        self.screen = Screen::Dashboard;
        self.do_index_library(false);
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

pub(super) fn draw_welcome(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(4).clamp(20, 84);
    let muted = fg(MUTED);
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
            true => bold(AMBER),
            false => Style::default(),
        };
        let mark = widgets::pointer(on);
        lines.push(Line::from(Span::styled(format!("{mark}{words}"), style)));
    }
    lines.push(Line::default());
    lines.push(match app.toast.as_str() {
        "" => Line::from(Span::styled("↑↓ move   ⏎ choose   q quit", muted)),
        toast => Line::from(Span::styled(toast.to_string(), fg(AMBER))),
    });
    let text = Paragraph::new(lines).wrap(Wrap { trim: false });
    // room for the longer lines to wrap
    let inner = widgets::popup(frame, area, (width, 15), "Welcome to Media Ferry", AMBER);
    frame.render_widget(text, inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::draw;
    use crate::tui::testing::{render, sync_preview};

    #[test]
    fn a_first_run_asks_for_the_music_folder() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = App::new();
        app.config.settings = crate::walkman::SyncSettings::default();
        app.start();
        assert!(app.screen == Screen::Welcome && !app.busy);
        app.usual_folder = Some("/Users/a/Music".into());
        for (w, h) in [(140, 45), (80, 24), (40, 12)] {
            let backend = ratatui::backend::TestBackend::new(w, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, &app)).unwrap();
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
        assert!(app.screen == Screen::Prompt);
        assert_eq!(app.prompt.typed, "/no such/");
        // one that won't do leaves the question up, with nothing saved
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == Screen::Welcome && !app.toast.is_empty());
        app.finish_first_folder("/x".into(), Err("no songs".into()));
        assert!(app.screen == Screen::Welcome && app.toast == "no songs");
        assert!(app.config.source_dir().is_empty());

        // with a library, or a file that can't be read, it isn't asked
        app.config.settings.problem = "sync.json is damaged".into();
        app.screen = Screen::Dashboard;
        app.busy = true; // so no scan starts
        app.start();
        assert!(app.screen == Screen::Dashboard);
    }

    #[test]
    fn nothing_is_offered_without_a_library() {
        let poll = |result: TaskResult| {
            let mut app = App::new();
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
        let config = App::new().config;
        let said = vec!["The library folder is not there".into()];
        for result in [
            sync_preview(said, config.clone(), report()),
            TaskResult::cleanup_preview(Vec::new(), config.clone(), report()),
        ] {
            let app = poll(result);
            assert!(app.screen != Screen::Confirm);
            let body = render(&app, 120, 34);
            assert!(body.contains("The library folder is not there"), "{body}");
        }

        // with a plan, what was shown is remembered for the real run
        let report = crate::sync::ScanReport {
            plan: Some(Default::default()),
            stale_files: vec!["A/Gone.flac".into()],
            ..Default::default()
        };
        let app = poll(TaskResult::cleanup_preview(Vec::new(), config, report));
        assert!(app.screen == Screen::Confirm);
        assert!(app
            .confirm
            .removals
            .contains(&crate::storage::fold_rel("A/Gone.flac")));
    }
}
