//! The look every screen shares (from the design mockup): an ink background,
//! soft text, thin gray rules, amber for what needs the eye, and keys drawn
//! as keycaps.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};
use ratatui::Frame;

/// A colour from its red, green and blue, as the artwork has them.
pub const fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

pub const INK: Color = rgb((13, 16, 20));
pub const TEXT: Color = rgb((215, 221, 228));
pub const MUTED: Color = rgb((154, 163, 173));
/// Group headings and column heads.
pub const GROUP: Color = rgb((139, 148, 158));
/// Empty boxes and rows that cannot be chosen.
pub const FAINT: Color = rgb((110, 118, 129));
/// Separators such as the `›` between title parts.
pub const SEP: Color = rgb((91, 99, 109));
pub const LINE: Color = rgb((58, 65, 75));
pub const RULE: Color = rgb((38, 44, 52));
/// Keycaps and pop-up backgrounds.
pub const CAP: Color = rgb((22, 27, 34));
/// The row under the cursor.
pub const CURSOR: Color = rgb((43, 36, 18));
/// Behind a row marked together with others, whose mark is blue.
pub const MARK_BG: Color = rgb((30, 40, 58));
pub const AMBER: Color = rgb((255, 176, 32));
/// The app's name in the title rows: amber, or blue in a dev build.
pub const LOGO: Color = rgb(crate::channel::LOGO);
pub const AMBER_SOFT: Color = rgb((255, 207, 115));
pub const GREEN: Color = rgb((74, 222, 128));
pub const RED: Color = rgb((255, 138, 138));
pub const YELLOW: Color = AMBER_SOFT;

/// What cannot be used now, such as a menu row of another kind of player.
pub const DISABLED: Color = SEP;
pub const DISABLED_BG: Color = RULE;

/// The part of a bar that is not filled.
pub const TRACK_BG: Color = rgb((48, 54, 61));
/// The part of a bar this sync is still to fill.
pub const COMING: Color = rgb((48, 120, 64));
pub const COMING_BG: Color = rgb((12, 36, 18));
/// A bar that is nearly full.
pub const NEAR_LIMIT: Color = rgb((255, 159, 67));
/// A bar with more in it than fits, or a drive with no room left.
pub const OVER_LIMIT: Color = rgb((255, 107, 107));

pub const BLUE: Color = rgb((121, 192, 255));
pub const SILVER: Color = rgb((168, 200, 230));
pub const TEAL: Color = rgb((60, 220, 190));

/// The terminal's own colours, for the Devices screen. It has no ink behind
/// it, as its pictures are drawn on whatever background the terminal has, so
/// its words must be readable on a light one too.
pub mod terminal {
    use ratatui::style::Color;

    pub const OK: Color = Color::Green;
    pub const HERE: Color = Color::Cyan;
    pub const MUTED: Color = Color::Gray;
    pub const FAINT: Color = Color::DarkGray;
}

pub fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

/// Dark words on amber: the tab, menu row or choice that is on.
pub fn chosen() -> Style {
    bold(INK).bg(AMBER)
}

/// Behind a row of a list: lit under the cursor.
pub fn row(here: bool) -> Style {
    match here {
        true => Style::default().bg(CURSOR),
        false => Style::default(),
    }
}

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
        fg(AMBER).bg(CAP).add_modifier(Modifier::BOLD),
    )
}

/// A keycap and its muted label.
pub fn hint(key: &str, label: &str) -> Vec<Span<'static>> {
    vec![keycap(key), Span::styled(format!(" {label}   "), fg(MUTED))]
}

/// A thin border and nothing else, for what fills it to the edge.
pub fn border(color: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(fg(color))
}

/// A panel: a thin border (gray, or `accent` for the one that needs the
/// eye), a muted title, and a column of space inside each side.
pub fn panel(title: &str, accent: Color) -> Block<'static> {
    let block = border(accent).padding(Padding::horizontal(1));
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(format!(" {title} "), fg(MUTED)))
    }
}

/// A pop-up over a screen: dark cap background, `accent` border and title.
pub fn popup(title: &str, accent: Color) -> Block<'static> {
    border(accent)
        .style(Style::default().bg(CAP).fg(TEXT))
        .padding(Padding::horizontal(1))
        .title(Span::styled(format!(" {title} "), bold(accent)))
}

/// The title of a screen past the menu: `esc ‹ Menu   MEDIA FERRY › NAME   detail`.
pub fn page_title(name: &str, detail: &str) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        keycap("esc"),
        Span::styled(" ‹ Menu   ", fg(TEXT)),
        Span::styled("MEDIA FERRY", bold(LOGO)),
        Span::styled(" › ", fg(SEP)),
        Span::styled(
            name.to_uppercase(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    if !detail.is_empty() {
        spans.push(Span::styled(format!("   {detail}"), fg(MUTED)));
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
        spans.push(Span::styled(note.to_string(), fg(YELLOW)));
    }
    let keys = Line::from(spans);
    let lines = if area.height >= 2 {
        vec![
            Line::from(Span::styled("─".repeat(area.width as usize), fg(RULE))),
            keys,
        ]
    } else {
        vec![keys]
    };
    frame.render_widget(Paragraph::new(lines), area);
}
