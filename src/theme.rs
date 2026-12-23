//! The look every screen shares (from the design mockup): an ink background,
//! soft text, thin gray rules, amber for what needs the eye, and keys drawn
//! as keycaps.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};
use ratatui::Frame;

pub const INK: Color = Color::Rgb(13, 16, 20);
pub const TEXT: Color = Color::Rgb(215, 221, 228);
pub const MUTED: Color = Color::Rgb(154, 163, 173);
/// Group headings and column heads.
pub const GROUP: Color = Color::Rgb(139, 148, 158);
/// Empty boxes and rows that cannot be chosen.
pub const FAINT: Color = Color::Rgb(110, 118, 129);
/// Separators such as the `›` between title parts.
pub const SEP: Color = Color::Rgb(91, 99, 109);
pub const LINE: Color = Color::Rgb(58, 65, 75);
pub const RULE: Color = Color::Rgb(38, 44, 52);
/// Keycaps and pop-up backgrounds.
pub const CAP: Color = Color::Rgb(22, 27, 34);
/// The row under the cursor.
pub const CURSOR: Color = Color::Rgb(43, 36, 18);
pub const AMBER: Color = Color::Rgb(255, 176, 32);
/// The app's name in the title rows: amber, or blue in a dev build.
pub const LOGO: Color = {
    let (r, g, b) = crate::channel::LOGO;
    Color::Rgb(r, g, b)
};
pub const AMBER_SOFT: Color = Color::Rgb(255, 207, 115);
pub const GREEN: Color = Color::Rgb(74, 222, 128);
pub const RED: Color = Color::Rgb(255, 138, 138);
pub const YELLOW: Color = Color::Rgb(255, 207, 115);

/// Fill `area` with the ink background and soft text.
pub fn paint(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Block::default().style(Style::default().bg(INK).fg(TEXT)),
        area,
    );
}

/// A key drawn as a keycap: amber on a dark cap.
pub fn keycap(key: &str) -> Span<'static> {
    Span::styled(
        format!(" {key} "),
        Style::default()
            .fg(AMBER)
            .bg(CAP)
            .add_modifier(Modifier::BOLD),
    )
}

/// A keycap and its muted label.
pub fn hint(key: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        keycap(key),
        Span::styled(format!(" {label}   "), Style::default().fg(MUTED)),
    ]
}

/// A panel: a thin border (gray, or `accent` for the one that needs the
/// eye), a muted title, and a column of space inside each side.
pub fn panel(title: &str, accent: Color) -> Block<'static> {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .padding(Padding::horizontal(1));
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(
            format!(" {title} "),
            Style::default().fg(MUTED),
        ))
    }
}

/// A pop-up over a screen: dark cap background, `accent` border and title.
pub fn popup(title: &str, accent: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(CAP).fg(TEXT))
        .padding(Padding::horizontal(1))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
}

/// The title of a screen past the menu: `esc ‹ Menu   MEDIA FERRY › NAME   detail`.
pub fn page_title(name: &str, detail: &str) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        keycap("esc"),
        Span::styled(" ‹ Menu   ", Style::default().fg(TEXT)),
        Span::styled(
            "MEDIA FERRY",
            Style::default().fg(LOGO).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" › ", Style::default().fg(SEP)),
        Span::styled(
            name.to_uppercase(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    if !detail.is_empty() {
        spans.push(Span::styled(
            format!("   {detail}"),
            Style::default().fg(MUTED),
        ));
    }
    Line::from(spans)
}

/// A footer: a thin rule (when there are two rows), then the keys as
/// keycaps, then `note` in yellow.
pub fn footer(frame: &mut Frame, area: Rect, keys: &[(&str, &str)], note: &str) {
    let mut spans = vec![Span::raw(" ")];
    for (k, l) in keys {
        spans.extend(hint(k, l));
    }
    if !note.is_empty() {
        spans.push(Span::styled(note.to_string(), Style::default().fg(YELLOW)));
    }
    let keys = Line::from(spans);
    let lines = if area.height >= 2 {
        vec![
            Line::from(Span::styled(
                "─".repeat(area.width as usize),
                Style::default().fg(RULE),
            )),
            keys,
        ]
    } else {
        vec![keys]
    };
    frame.render_widget(Paragraph::new(lines), area);
}
