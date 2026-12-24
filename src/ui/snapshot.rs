//! Saved pictures of the screens, as text: `tests/screens/*.txt`. A test draws
//! a made-up screen and compares it with the saved one, so a change to shared
//! drawing code shows on which screens it is seen.
//!
//! After a change that is meant, save them again and look at the difference:
//!
//! ```text
//! SAVE_SCREENS=1 cargo test screens_look
//! git diff tests/screens
//! ```
//!
//! Only on a Mac: elsewhere some words differ, such as the name of the place
//! that keeps secrets.

use std::fmt::Write as _;
use std::path::Path;

use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use ratatui::{Frame, Terminal};
use unicode_width::UnicodeWidthStr;

/// The window the app opens is a little larger, a plain terminal is this small.
pub const SMALL: (u16, u16) = (80, 24);
pub const LARGE: (u16, u16) = (140, 42);

/// Draws a screen and compares it with the saved `name`.
pub fn check(name: &str, (w, h): (u16, u16), draw: impl FnOnce(&mut Frame)) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(draw).unwrap();
    let now = picture(terminal.backend().buffer());
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/screens")
        .join(format!("{name}-{w}x{h}.txt"));
    if std::env::var_os("SAVE_SCREENS").is_some() {
        std::fs::write(&path, now).unwrap();
        return;
    }
    let saved = std::fs::read_to_string(&path).unwrap_or_default();
    if saved == now {
        return;
    }
    let mut changed = String::new();
    let (mut a, mut b) = (saved.lines(), now.lines());
    loop {
        match (a.next(), b.next()) {
            (None, None) => break,
            (a, b) if a == b => {}
            (a, b) => {
                let _ = writeln!(changed, "- {}\n+ {}", a.unwrap_or(""), b.unwrap_or(""));
            }
        }
    }
    panic!(
        "{name} ({w}x{h}) does not look as it did (- saved, + now):\n{changed}\n\
         If that is meant: SAVE_SCREENS=1 cargo test screens_look"
    );
}

/// The words of a screen, then where each of its styles starts.
fn picture(buf: &Buffer) -> String {
    let buf = &as_released(buf);
    let (w, h) = (buf.area.width, buf.area.height);
    let mut words = String::new();
    let mut styles = String::new();
    let base = base_of(buf);
    let on_base = format!("on {}", ground(&base));
    for y in 0..h {
        let mut line = String::new();
        let mut runs: Vec<(u16, String)> = Vec::new();
        let mut x = 0;
        while x < w {
            let cell = &buf[(x, y)];
            line.push_str(cell.symbol());
            let style = style_of(cell);
            let last = runs.last().map_or(&base, |r| &r.1);
            // a space goes with the words before it: its colour is not seen
            let goes_on = cell.symbol() == " " && ground(last) == ground(&style);
            if last != &style && !goes_on {
                runs.push((x, style));
            }
            // a wide character takes the cell after it too
            x += (cell.symbol().width() as u16).max(1);
        }
        let _ = writeln!(words, "{}", line.trim_end());
        if !runs.is_empty() {
            let short = |s: &str| match s.strip_suffix(&on_base) {
                Some("") => "blank".to_string(),
                Some(s) => s.trim_end().to_string(),
                // straight on the terminal's own background
                None if ground(s) == "plain" => format!("{s} on terminal"),
                None => s.to_string(),
            };
            let runs: Vec<String> = runs
                .iter()
                .map(|(x, s)| format!("{x} {}", short(s)))
                .collect();
            let _ = writeln!(styles, "{y:>2}: {}", runs.join(", "));
        }
    }
    format!("{words}\nstyles, where not {base}\n{styles}")
}

/// A build made here calls itself Dev, in blue. Shows it as GitHub builds it.
fn as_released(buf: &Buffer) -> Buffer {
    const DEV: &str = "MEDIA FERRY DEV";
    let mut buf = buf.clone();
    for y in 0..buf.area.height {
        let line: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        let at = (0..line.len()).find(|&x| line[x..].concat().starts_with(DEV));
        for x in at.into_iter().flat_map(|x| x + 11..x + DEV.len()) {
            buf[(x as u16, y)].set_symbol(" ");
        }
    }
    buf
}

/// The style most of the screen has.
fn base_of(buf: &Buffer) -> String {
    let mut counts = std::collections::BTreeMap::new();
    for cell in buf.content() {
        *counts.entry(style_of(cell)).or_insert(0) += 1;
    }
    let most = counts.into_iter().max_by_key(|(_, n)| *n);
    most.map(|(s, _)| s).unwrap_or_default()
}

fn style_of(cell: &Cell) -> String {
    let bg = name_of(cell.bg);
    let own = bg.starts_with('#');
    if matches!(cell.symbol(), "▀" | "▄") || (cell.symbol() == " " && own) {
        return "art".into();
    }
    // the colour of a space cannot be seen
    let mut out = match cell.symbol() {
        " " => String::new(),
        _ => name_of(cell.fg),
    };
    if cell.modifier.contains(Modifier::BOLD) && cell.symbol() != " " {
        out.push_str(" bold");
    }
    if cell.bg != Color::Reset {
        let _ = write!(out, " on {bg}");
    }
    match out.trim() {
        "" => "plain".into(),
        s => s.into(),
    }
}

/// What is behind the words of a style.
fn ground(style: &str) -> &str {
    match style.split_once("on ") {
        Some((_, ground)) => ground,
        None if style == "art" => style,
        None => "plain",
    }
}

/// The colours by the names they have on every screen, whatever the constant
/// in the code is called.
fn name_of(color: Color) -> String {
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Reset => return "plain".into(),
        ansi => return format!("terminal-{ansi:?}").to_lowercase(),
    };
    match (r, g, b) {
        (13, 16, 20) => "ink",
        (215, 221, 228) => "text",
        (154, 163, 173) => "muted",
        (139, 148, 158) => "group",
        (110, 118, 129) => "faint",
        (91, 99, 109) => "sep",
        (58, 65, 75) => "line",
        (38, 44, 52) => "rule",
        (22, 27, 34) => "cap",
        (43, 36, 18) => "cursor",
        (255, 176, 32) => "amber",
        (255, 207, 115) => "yellow",
        (74, 222, 128) => "green",
        (255, 138, 138) => "red",
        (121, 192, 255) => "blue",
        (30, 40, 58) => "mark",
        (48, 54, 61) => "track",
        (48, 120, 64) => "coming",
        (12, 36, 18) => "coming-back",
        (255, 159, 67) => "near-limit",
        (255, 107, 107) => "over-limit",
        logo if logo == crate::channel::LOGO => "amber",
        logo if logo == crate::channel::LOGO_SOFT => "yellow",
        _ => return format!("#{r:02x}{g:02x}{b:02x}"),
    }
    .into()
}
