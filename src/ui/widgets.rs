//! The pieces screens are built from: keys drawn as keycaps, panels, popups,
//! bars and check boxes.

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::text::{tail, wrap};
use super::theme::{
    bold, chosen, fg, AMBER, AMBER_SOFT, CAP, FAINT, GROUP, INK, LINE, LOGO, MUTED, RED, RULE, SEP,
    TEXT, YELLOW,
};
use crate::util::clock;

// ---------------------------------------------------------------- keys

/// A key drawn as a keycap: amber on a dark cap.
pub fn keycap(key: &str) -> Span<'static> {
    Span::styled(format!(" {key} "), bold(AMBER).bg(CAP))
}

/// A keycap and its muted label.
pub fn hint(key: &str, label: &str) -> [Span<'static>; 2] {
    [keycap(key), Span::styled(format!(" {label}   "), fg(MUTED))]
}

pub fn hints(keys: &[(&str, &str)]) -> Vec<Span<'static>> {
    keys.iter().flat_map(|(k, l)| hint(k, l)).collect()
}

/// Of keys with a priority, those a footer of `w` columns has room for: the
/// lowest give way first.
pub fn keys_that_fit<'a>(
    mut keys: Vec<(&'a str, &'a str, i32)>,
    w: u16,
) -> Vec<(&'a str, &'a str)> {
    let short = |keys: &[(&'a str, &'a str, i32)]| -> Vec<(&'a str, &'a str)> {
        keys.iter().map(|k| (k.0, k.1)).collect()
    };
    // the space after the last one may go
    while Line::from(hints(&short(&keys))).width() > usize::from(w) + 2 {
        let Some(at) = (0..keys.len()).min_by_key(|&i| keys[i].2) else {
            break;
        };
        keys.remove(at);
    }
    short(&keys)
}

/// A footer: a thin rule (when there are two rows), then the keys as
/// keycaps, then `note` in yellow.
pub fn footer(frame: &mut Frame, area: Rect, keys: &[(&str, &str)], note: &str) {
    let mut spans = hints(keys);
    spans.push(Span::styled(note.to_string(), fg(YELLOW)));
    footer_line(frame, area, spans);
}

/// The footer of a screen that says something else in it.
pub fn footer_line(frame: &mut Frame, area: Rect, mut spans: Vec<Span<'static>>) {
    spans.insert(0, Span::raw(" "));
    let mut lines = vec![Line::from(spans)];
    if area.height >= 2 {
        lines.insert(0, rule(area.width));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------- pages

/// A screen past the menu: its title row, the row under it, its body and its
/// footer.
pub fn page(area: Rect) -> [Rect; 4] {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(2),
    ])
    .areas(area)
}

/// The title of a screen past the menu: `esc ‹ Menu   MEDIA FERRY › NAME   detail`.
pub fn page_title(name: &str, detail: &str) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        keycap("esc"),
        Span::styled(" ‹ Menu   ", fg(TEXT)),
        Span::styled("MEDIA FERRY", bold(LOGO)),
        Span::styled(" › ", fg(SEP)),
        Span::styled(name.to_uppercase(), bold(TEXT)),
    ];
    if !detail.is_empty() {
        spans.push(Span::styled(format!("   {detail}"), fg(MUTED)));
    }
    Line::from(spans)
}

/// `right` at the end of a row, and of `left` what there is room for.
pub fn ends(frame: &mut Frame, area: Rect, left: Line, right: Line) {
    let taken = match right.width() as u16 {
        0 => 0,
        w => w + 1,
    };
    let start = Rect {
        width: area.width.saturating_sub(taken),
        ..area
    };
    frame.render_widget(Paragraph::new(left), start);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), area);
}

/// A thin line across `w` columns.
pub fn rule(w: u16) -> Line<'static> {
    Line::from(Span::styled("─".repeat(usize::from(w)), fg(RULE)))
}

/// A thin border and nothing else, for what fills it to the edge. A title in
/// it is muted, or it would be drawn in the colour of the line.
pub fn border(color: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(fg(color))
        .title_style(fg(MUTED))
}

/// A panel: a thin border (gray, or `accent` for the one that needs the
/// eye), a muted title, and a column of space inside each side.
pub fn panel(title: &str, accent: Color) -> Block<'static> {
    let block = border(accent).padding(Padding::horizontal(1));
    match title {
        "" => block,
        _ => block.title(format!(" {title} ")),
    }
}

/// A [`panel`] for a list with the newest line at the top: a blank row keeps
/// that line off the title.
pub fn feed(title: &str, accent: Color) -> Block<'static> {
    panel(title, accent).padding(Padding::new(1, 1, 1, 0))
}

// ---------------------------------------------------------------- lists

/// Before a row of a list.
pub fn pointer(here: bool) -> &'static str {
    match here {
        true => "▸ ",
        false => "  ",
    }
}

/// The first row to show, so that `cursor` is among the `height` in view. The
/// list moves no more than it has to from where it `was`.
pub fn first_row(was: usize, cursor: usize, height: usize) -> usize {
    let first = was.min(cursor);
    match height {
        0 => first,
        _ => first.max((cursor + 1).saturating_sub(height)),
    }
}

/// The box before what can be chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    On,
    /// Some of what is under it.
    Part,
    Off,
    /// By hand, whatever a rule says.
    LeftOut,
    NoRoom,
    /// This row cannot be chosen.
    Blank,
}

impl Check {
    /// The box and a space, in a row of style `base`.
    pub fn span(self, base: Style) -> Span<'static> {
        let (text, color) = match self {
            Self::On => ("[x] ", AMBER),
            Self::Part => ("[~] ", AMBER_SOFT),
            Self::Off => ("[ ] ", FAINT),
            Self::LeftOut => ("[-] ", RED),
            Self::NoRoom => ("[!] ", RED),
            Self::Blank => ("    ", FAINT),
        };
        Span::styled(text, base.patch(bold(color)))
    }
}

// ---------------------------------------------------------------- bars

/// `part` of `whole`, from 0; nothing of nothing is 0.
pub fn share(part: u64, whole: u64) -> f64 {
    match whole {
        0 => 0.0,
        _ => part as f64 / whole as f64,
    }
}

/// A bar of `w` columns: each part as its share of the whole, in its colour,
/// then the empty rest. A part with a little in it still takes a column.
pub fn bar(parts: &[(f64, Color)], w: usize, rest: Color) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let (mut sum, mut used) = (0.0, 0);
    for (part, color) in parts {
        sum += part.max(0.0);
        let least = used + usize::from(*part > 0.0);
        let to = (sum.min(1.0) * w as f64).round() as usize;
        let to = to.max(least).min(w);
        spans.push(Span::styled("█".repeat(to - used), fg(*color)));
        used = to;
    }
    spans.push(Span::styled("░".repeat(w - used), fg(rest)));
    spans
}

// ---------------------------------------------------------------- popups

/// A popup of at most this size in the middle of `area`. Returns its inside.
pub fn popup(
    frame: &mut Frame,
    area: Rect,
    (w, h): (u16, u16),
    title: &str,
    accent: Color,
) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let on = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    popup_on(frame, on, title, accent)
}

/// A popup that takes all of `area`.
pub fn popup_on(frame: &mut Frame, area: Rect, title: &str, accent: Color) -> Rect {
    let block = border(accent)
        .style(fg(TEXT).bg(CAP))
        .padding(Padding::horizontal(1))
        .title(Span::styled(format!(" {title} "), bold(accent)));
    let inside = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    inside
}

/// The keys of a popup, on the last row of its `inside`.
pub fn popup_keys(frame: &mut Frame, inside: Rect, keys: &[(&str, &str)]) {
    popup_line(frame, inside, hints(keys));
}

fn popup_line(frame: &mut Frame, inside: Rect, spans: Vec<Span<'static>>) {
    if inside.height == 0 {
        return;
    }
    let row = Rect {
        y: inside.bottom() - 1,
        height: 1,
        ..inside
    };
    frame.render_widget(Clear, row);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(CAP)),
        row,
    );
}

/// What each key does, then `notes`. An entry without a key goes on about the
/// one above it.
pub fn help(frame: &mut Frame, area: Rect, keys: &[(&str, &str)], notes: &[&str]) {
    let caps = keys.iter().map(|(k, _)| k.width() + 4).max().unwrap_or(0);
    let mut lines: Vec<Line> = keys
        .iter()
        .map(|(k, what)| {
            let cap = match *k {
                "" => Span::raw(""),
                k => keycap(k),
            };
            let gap = " ".repeat(caps - cap.width());
            Line::from(vec![cap, Span::raw(format!("{gap}{what}"))])
        })
        .collect();
    // the borders and the row of keys
    let around = 3;
    if lines.len() + 1 + notes.len() + around <= usize::from(area.height) {
        lines.push(Line::default());
    }
    let notes = notes.iter().map(|n| Span::styled(n.to_string(), fg(GROUP)));
    lines.extend(notes.map(Line::from));
    let w = lines.iter().map(Line::width).max().unwrap_or(0) + 4;
    let size = (w as u16, (lines.len() + around) as u16);
    let inside = popup(frame, area, size, "Keys", AMBER);
    frame.render_widget(Paragraph::new(lines), inside);
    popup_keys(frame, inside, &[("esc", "close")]);
}

/// Asks whether to save before a screen closes.
pub fn leave(frame: &mut Frame, area: Rect, unsaved: &str) {
    let inside = popup(frame, area, (66, 6), "Leave with unsaved changes?", AMBER);
    frame.render_widget(
        Paragraph::new(Span::styled(unsaved.to_string(), fg(MUTED))).wrap(Wrap { trim: true }),
        inside,
    );
    let keys = [
        ("s", "save and leave"),
        ("y", "discard"),
        ("n", "keep editing"),
    ];
    popup_keys(frame, inside, &keys);
}

/// A popup with a field to type in.
pub struct Form<'a> {
    pub title: &'a str,
    pub accent: Color,
    /// Above the field; an empty one is a gap.
    pub words: &'a [(&'a str, Color)],
    pub typed: &'a str,
    /// The character the caret is on.
    pub cursor: usize,
    /// It is a secret: dots are shown.
    pub hidden: bool,
    pub keys: &'a [(&'a str, &'a str)],
    /// After the keys.
    pub note: &'a str,
}

impl Form<'_> {
    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let w = area.width.saturating_sub(8).clamp(42, 100).min(area.width);
        let words: Vec<Line> = self
            .words
            .iter()
            .flat_map(|(text, color)| {
                let lines = wrap(text, usize::from(w.saturating_sub(4)));
                lines.into_iter().map(|l| Line::styled(l, fg(*color)))
            })
            .collect();
        // the field and the keys keep their rows on a short screen
        let (field_h, keys_h) = (3, 1);
        let h = words.len() as u16 + field_h + keys_h + 2;
        let inside = popup(frame, area, (w, h), self.title, self.accent);
        let [above, field, _] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(field_h),
            Constraint::Length(keys_h),
        ])
        .areas(inside);
        frame.render_widget(Paragraph::new(words), above);
        let typed = match self.hidden {
            true => "•".repeat(self.typed.chars().count()),
            false => self.typed.to_string(),
        };
        let block = border(LINE).style(Style::default().bg(INK));
        let room = usize::from(block.inner(field).width);
        let line = typed_line(&typed, self.cursor, room);
        frame.render_widget(Paragraph::new(line).block(block), field);
        let mut keys = hints(self.keys);
        keys.push(Span::styled(self.note.to_string(), fg(MUTED)));
        popup_line(frame, inside, keys);
    }
}

/// What is typed, with its caret, which stays in the `w` columns there are.
fn typed_line(typed: &str, cursor: usize, w: usize) -> Line<'static> {
    let at = typed.char_indices().nth(cursor);
    let (before, rest) = typed.split_at(at.map_or(typed.len(), |(i, _)| i));
    let mut rest = rest.chars();
    let under = rest.next().unwrap_or(' ').to_string();
    let caret = match (clock::ms() / 400) % 2 {
        0 => chosen(),
        _ => fg(AMBER),
    };
    let before = tail(before, w.saturating_sub(under.width()));
    Line::from(vec![
        Span::raw(before.to_string()),
        Span::styled(under, caret),
        Span::raw(rest.as_str().to_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn a_bar_shows_its_parts_and_is_always_as_wide() {
        let two = |a, b| {
            let spans = bar(&[(a, AMBER), (b, RED)], 10, RULE);
            let widths: Vec<usize> = spans.iter().map(Span::width).collect();
            assert_eq!(widths.iter().sum::<usize>(), 10, "{a} {b}");
            (widths[0], widths[1])
        };
        assert_eq!(two(0.1, 0.3), (1, 3));
        assert_eq!(two(0.4, 0.0), (4, 0));
        assert_eq!(two(0.001, 0.001), (1, 1), "a little is still something");
        assert_eq!(two(0.0, 0.0), (0, 0));
        assert_eq!(two(2.0, 1.0), (10, 0), "more than fits");
        assert_eq!(two(f64::NAN, -1.0), (0, 0));
        assert_eq!(text(&bar(&[(1.0, RED)], 0, RULE)), "");
        assert_eq!((share(1, 4), share(5, 0)), (0.25, 0.0));
    }

    #[test]
    fn a_title_does_not_take_the_colour_of_its_border() {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 3)).unwrap();
        let block = border(LINE).title("dest");
        terminal.draw(|f| f.render_widget(block, f.area())).unwrap();
        let cells = terminal.backend().buffer();
        assert_eq!((cells[(1, 0)].fg, cells[(9, 0)].fg), (MUTED, LINE));
    }

    #[test]
    fn the_caret_stays_in_view_of_a_long_text() {
        let shown = |typed: &str, cursor, w| {
            let line = typed_line(typed, cursor, w);
            // what is cut off at the right is after the caret
            assert!(line.spans[0].width() + line.spans[1].width() <= w);
            (text(&line.spans[..1]), text(&line.spans[1..2]))
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(shown("Music", 5, 20), s("Music", " "));
        assert_eq!(shown("Music", 2, 20), s("Mu", "s"));
        assert_eq!(shown("/Volumes/MEDIA/Music", 20, 8), s("A/Music", " "));
        assert_eq!(shown("/音楽/Library", 2, 20), s("/音", "楽"));
        assert_eq!(shown("", 0, 20), s("", " "));
    }

    #[test]
    fn the_least_needed_keys_give_way() {
        let keys = vec![("a", "first", 1), ("b", "second", 3), ("c", "third", 2)];
        let fit = |w| -> String {
            let keys = keys_that_fit(keys.clone(), w);
            keys.iter().map(|k| k.0).collect()
        };
        assert_eq!((fit(80), fit(28), fit(12), fit(0)).0, "abc");
        assert_eq!(
            (fit(28), fit(12), fit(0)),
            ("bc".into(), "b".into(), "".into())
        );
    }

    #[test]
    fn a_list_moves_no_more_than_it_has_to() {
        assert_eq!(first_row(0, 4, 5), 0);
        assert_eq!(first_row(0, 5, 5), 1);
        assert_eq!(first_row(3, 5, 5), 3);
        assert_eq!(first_row(3, 1, 5), 1);
        assert_eq!(first_row(3, 9, 0), 3);
    }
}
