//! A page of lines to scroll through: results, notes and lists.

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use super::progress::tagged_line;
use super::{draw_page_header, App, Screen};
use crate::sync;
use crate::ui::theme::LINE;
use crate::ui::widgets;

/// The page shown, and how far down it is.
#[derive(Default)]
pub(super) struct TextView {
    pub(super) title: String,
    pub(super) rows: Vec<String>,
    pub(super) scroll: usize,
    /// A finished task's log, the newest line at the top.
    pub(super) feed: bool,
}

impl App {
    pub(super) fn show_text(&mut self, title: &str, rows: Vec<String>) {
        self.text = TextView {
            title: title.into(),
            rows: cap_text_rows(rows),
            scroll: 0,
            feed: false,
        };
        self.screen = Screen::Text;
    }

    /// The log of a finished task, the last thing done first.
    pub(super) fn show_log(&mut self, title: &str, logs: Vec<String>) {
        self.show_text(title, newest_first(logs));
        self.text.feed = true;
    }

    pub(super) fn handle_text(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.text.scroll = self.text.scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.text.scroll = self.text.scroll.saturating_add(1);
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.screen = Screen::Dashboard;
            }
            _ => {}
        }
    }
}

pub(super) fn draw_text(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = widgets::page(area);
    let (name, detail) = app
        .text
        .title
        .split_once(" — ")
        .unwrap_or((app.text.title.as_str(), ""));
    draw_page_header(frame, chunks[0], app, name, detail);
    let start = app.text.scroll.min(app.text.rows.len().saturating_sub(1));
    let body: Vec<Line> = app.text.rows[start..]
        .iter()
        .map(|s| tagged_line(s))
        .collect();
    let block = match app.text.feed {
        true => widgets::feed("", LINE),
        false => widgets::panel("", LINE),
    };
    frame.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: false }).block(block),
        chunks[2],
    );
    widgets::footer(
        frame,
        chunks[3],
        &[("↑↓", "scroll"), ("esc", "back to the menu")],
        &app.toast,
    );
}

/// A line and the indented ones under it, which belong to it.
fn with_details(rows: Vec<String>) -> Vec<Vec<String>> {
    let mut entries: Vec<Vec<String>> = Vec::new();
    for row in rows {
        match entries.last_mut() {
            Some(entry) if row.starts_with(' ') => entry.push(row),
            _ => entries.push(vec![row]),
        }
    }
    entries
}

/// The log of a finished task in the order of the list shown while it ran:
/// the last thing done first. Details stay under the line they belong to.
fn newest_first(logs: Vec<String>) -> Vec<String> {
    with_details(logs).into_iter().rev().flatten().collect()
}

/// What a task would do: where it writes, how much and any warnings, then its
/// files in the order the finished log will have them, the last one first.
pub(super) fn preview_order(logs: Vec<String>) -> Vec<String> {
    let of_files = |entry: &Vec<String>| {
        let line = &entry[0];
        // "... 12 more copies" stands for the files before those listed
        sync::is_file_line(line) || line.starts_with("...") || line.starts_with('…')
    };
    let (files, about): (Vec<_>, Vec<_>) = with_details(logs).into_iter().partition(of_files);
    about
        .into_iter()
        .chain(files.into_iter().rev())
        .flatten()
        .collect()
}

fn cap_text_rows(mut rows: Vec<String>) -> Vec<String> {
    const CAP: usize = 500;
    if rows.is_empty() {
        return vec!["(empty)".into()];
    }
    if rows.len() > CAP {
        let keep = CAP.saturating_sub(1);
        let extra = rows.len() - keep;
        rows.truncate(keep);
        rows.push(format!("… and {extra} more"));
    }
    rows
}

#[cfg(test)]
mod tests {

    use super::*;

    fn lines(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|r| r.to_string()).collect()
    }

    #[test]
    fn a_finished_log_is_newest_first_with_details_under_their_line() {
        let log = lines(&[
            "Playlists:",
            "  2 playlist(s): 1 written",
            "  Late.m3u8 — 9 track(s)",
            "- A/x/1.flac",
            "+ B/y/2.flac",
            "Likes: 67 hearts set",
            "Log saved: sync.log",
        ]);
        assert_eq!(
            newest_first(log),
            [
                "Log saved: sync.log",
                "Likes: 67 hearts set",
                "+ B/y/2.flac",
                "- A/x/1.flac",
                "Playlists:",
                "  2 playlist(s): 1 written",
                "  Late.m3u8 — 9 track(s)",
            ]
        );
    }

    #[test]
    fn a_preview_says_what_it_is_about_then_its_files_newest_first() {
        let log = lines(&[
            "Writes to MEDIA",
            "Two folders differ only in case",
            "  3 file(s) are left as they are",
            "2 file(s) would remove, 0 would modify, 90 would add",
            "- A/x/1.flac",
            "- A/x/2.flac",
            "... 88 more copies",
            "+ B/y/1.flac",
            "+ B/y/2.flac",
            "Podcasts: 0 episode(s) would be removed, 1 added (48 MB)",
            "+ podcast: The Harbour at Night",
        ]);
        assert_eq!(
            preview_order(log),
            [
                "Writes to MEDIA",
                "Two folders differ only in case",
                "  3 file(s) are left as they are",
                "2 file(s) would remove, 0 would modify, 90 would add",
                "Podcasts: 0 episode(s) would be removed, 1 added (48 MB)",
                "+ podcast: The Harbour at Night",
                "+ B/y/2.flac",
                "+ B/y/1.flac",
                "... 88 more copies",
                "- A/x/2.flac",
                "- A/x/1.flac",
            ]
        );
    }

    #[test]
    fn only_a_finished_log_has_a_blank_row_above_its_first_line() {
        let first_row = |app: &App| {
            let screen = crate::tui::testing::render(app, 60, 24);
            let mut rows = screen.lines().skip_while(|row| !row.starts_with('┌'));
            rows.nth(1).unwrap().trim_matches(['│', ' ']).to_string()
        };
        let mut app = App::new();
        app.show_log("Sync complete", lines(&["- A/1.flac", "+ B/2.flac"]));
        assert_eq!(first_row(&app), "");
        // the page is not a feed any more
        app.show_text("Scrobbles", lines(&["3 pending"]));
        assert_eq!(first_row(&app), "3 pending");
    }

    #[test]
    fn cap_text_rows_truncates_with_summary() {
        let rows: Vec<String> = (0..600).map(|i| i.to_string()).collect();
        let capped = cap_text_rows(rows);
        assert_eq!(capped.len(), 500);
        assert!(capped.last().unwrap().contains("more"));
    }
}
