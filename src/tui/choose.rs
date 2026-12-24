//! Opens the Choose music screen (`crate::picker`) and saves what was chosen.

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::Frame;

use super::task::TaskResult;
use super::{draw_status, App, Screen};

impl App {
    pub(super) fn open_picker(&mut self) {
        let (held, budget) = crate::picker::Picker::inputs(&self.config, self.report.as_ref());
        let config = self.config.clone();
        self.spawn("Loading library", move |progress| {
            progress("Reading the library index", 0, 0);
            TaskResult::Picker(Box::new(crate::picker::Picker::load(
                &config, &held, budget,
            )))
        });
    }

    pub(super) fn handle_picker(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            self.screen = Screen::Dashboard;
            return;
        };
        match picker.key(key) {
            crate::picker::Outcome::Stay => {}
            crate::picker::Outcome::Save { leave } => {
                picker.sel.normalize();
                let sel = picker.sel.clone();
                let summary = sel.summary();
                self.config.settings.active_profile_mut().selection = sel;
                match self.config.persist() {
                    Ok(_) => {
                        picker.mark_saved();
                        self.toast = format!("music on this player: {summary}");
                        if leave {
                            self.picker = None;
                            self.screen = Screen::Dashboard;
                        }
                        // the preview and This sync follow the new choice
                        self.replan();
                    }
                    Err(e) => self.toast = format!("could not save sync.json: {e}"),
                }
            }
            crate::picker::Outcome::Leave => {
                self.picker = None;
                self.screen = Screen::Dashboard;
            }
            crate::picker::Outcome::PullPlaylists => {
                let config = self.config.clone();
                self.spawn("Pulling playlists", move |progress| {
                    let mut status = |msg: &str| progress(msg, 0, 0);
                    let notes = crate::playlists::refresh_remote(&config, &mut status);
                    let cache = crate::playlists::RemoteCache::load_matched(&config.source_dir());
                    TaskResult::PickerPlaylists { notes, cache }
                });
            }
        }
    }
}

pub(super) fn draw_picker(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(picker) = &app.picker {
        crate::picker::draw(frame, area, picker);
    }
    draw_status(frame, area, app);
}
