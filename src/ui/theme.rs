//! The colours every screen shares (from the design mockup): an ink
//! background, soft text, thin gray rules and amber for what needs the eye.
//! No other file names a colour, apart from the artwork.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Block;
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
