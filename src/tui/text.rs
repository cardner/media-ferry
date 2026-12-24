//! A page of lines to scroll through: results, notes and lists.

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use super::progress::tagged_line;
use super::{draw_page_header, App, Screen};
use crate::ui::theme::LINE;
use crate::ui::widgets;

/// The page shown, and how far down it is.
#[derive(Default)]
pub(super) struct TextView {
    pub(super) title: String,
    pub(super) rows: Vec<String>,
    pub(super) scroll: usize,
}

impl App {
    pub(super) fn show_text(&mut self, title: &str, rows: Vec<String>) {
        self.text = TextView {
            title: title.into(),
            rows: cap_text_rows(rows),
            scroll: 0,
        };
        self.screen = Screen::Text;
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
    frame.render_widget(
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .block(widgets::panel("", LINE)),
        chunks[2],
    );
    widgets::footer(
        frame,
        chunks[3],
        &[("↑↓", "scroll"), ("esc", "back to the menu")],
        &app.toast,
    );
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

    #[test]
    fn cap_text_rows_truncates_with_summary() {
        let rows: Vec<String> = (0..600).map(|i| i.to_string()).collect();
        let capped = cap_text_rows(rows);
        assert_eq!(capped.len(), 500);
        assert!(capped.last().unwrap().contains("more"));
    }
}
