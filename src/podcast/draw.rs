//! Draws the Podcasts screen (`screen.rs`): two panes from 100 columns, one
//! at a time below that.

use std::sync::Arc;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::art::{initials, Size};
use super::rules::{Action, Decision, Rule, Why};
use super::screen::{AddBox, Overlay, Pane, PodcastScreen, Row, RuleBox, CHOICES};
use super::store::Podcast;
use super::{now, Episode};
use crate::termimg::Placement;
use crate::theme::{self, AMBER, AMBER_SOFT, FAINT, GREEN, GROUP, MUTED, RED, TEXT, YELLOW};
use crate::walkman::human_size;

/// Narrower than this, one pane at a time.
pub const TWO_PANES: u16 = 100;

// ---------------------------------------------------------------- text

/// `s` cut or padded to `w` columns, whatever the width of its characters.
fn pad(s: &str, w: usize) -> String {
    let have = s.width();
    if have <= w {
        return format!("{s}{}", " ".repeat(w - have));
    }
    // measured whole: an emoji of several characters is narrower than their sum
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if out.width() + 1 > w {
            out.pop();
            break;
        }
    }
    if out.width() < w {
        out.push('…');
    }
    let used = out.width().min(w);
    out + &" ".repeat(w - used)
}

fn rpad(s: &str, w: usize) -> String {
    let have = s.width();
    if have > w {
        pad(s, w)
    } else {
        format!("{}{s}", " ".repeat(w - have))
    }
}

/// `10 h 54 min`, `47 min`; empty for nothing.
pub fn hours(secs: u64) -> String {
    match (secs / 3600, (secs % 3600) / 60) {
        (0, 0) if secs == 0 => String::new(),
        (0, 0) => "1 min".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m:02} min"),
    }
}

/// `24:10`, `1:02:03`.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `18 Dec`, or `Dec 2024` in another year; empty when not known.
fn day(at: i64, today: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if at == 0 {
        return String::new();
    }
    let (y, m, d) = civil(at);
    let month = MONTHS[m as usize - 1];
    if y == civil(today).0 {
        format!("{d} {month}")
    } else {
        format!("{month} {y}")
    }
}

/// Year, month and day (Howard Hinnant's `civil_from_days`).
pub(super) fn civil(at: i64) -> (i64, i64, i64) {
    let z = at.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, doy - (153 * mp + 2) / 5 + 1)
}

fn ago(at: i64, now: i64) -> String {
    match (now - at).max(0) {
        s if s < 90 => "just now".into(),
        s if s < 90 * 60 => format!("{} min ago", (s + 30) / 60),
        s if s < 36 * 3600 => format!("{} h ago", (s + 1800) / 3600),
        s => format!("{} days ago", (s + 43_200) / 86_400),
    }
}

fn fg(c: Color) -> Style {
    Style::default().fg(c)
}

fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

// ---------------------------------------------------------------- screen

/// Where this frame's covers go.
#[derive(Default)]
pub struct CoverSpots {
    /// A character's width over its height in a terminal that shows pictures;
    /// None in others, which get colours drawn as text.
    pub pictures: Option<f64>,
    /// The pictures to put on screen, for the caller.
    pub placed: Vec<(Placement, Arc<Vec<u8>>)>,
    /// A popup is over the screen: no picture may show through it.
    covered: bool,
}

impl CoverSpots {
    pub fn new(pictures: Option<f64>) -> Self {
        Self {
            pictures,
            ..Default::default()
        }
    }

    /// Draws a cover, or its podcast's initials, at the top left of `area`.
    /// Returns how many columns it takes.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        s: &PodcastScreen,
        url: &str,
        title: &str,
        size: Size,
        keep: bool,
    ) -> u16 {
        // square, whatever the shape of a character
        let cols = match self.pictures {
            Some(aspect) => (f64::from(size.rows()) / aspect).round() as u16,
            None => size.cols(),
        }
        .clamp(size.cols() - size.cols() / 3, size.cols() * 3 / 2);
        let spot = Rect {
            width: cols,
            height: size.rows(),
            ..area
        };
        if spot.intersection(area) != spot || spot.intersection(frame.area()) != spot {
            return cols;
        }
        let cover = s.covers.get(url, keep);
        let buf = frame.buffer_mut();
        let tile = Style::reset().bg(theme::RULE).fg(MUTED);
        for y in spot.top()..spot.bottom() {
            for x in spot.left()..spot.right() {
                buf[(x, y)].set_symbol(" ").set_style(tile);
            }
        }
        let Some(cover) = cover else {
            let text = initials(title);
            let x = spot.x + cols.saturating_sub(text.width() as u16) / 2;
            let y = spot.y + spot.height / 2;
            buf.set_stringn(x, y, text, cols as usize, tile.add_modifier(Modifier::BOLD));
            return cols;
        };
        let drawn = cover.at(size);
        if self.pictures.is_some() && !self.covered {
            // the cells under it never change: iTerm2 keeps a picture only
            // until its cells are drawn again
            self.placed.push((
                Placement {
                    image: drawn.id,
                    x: spot.x,
                    y: spot.y,
                    cols,
                    rows: spot.height,
                },
                Arc::clone(&drawn.png),
            ));
            return cols;
        }
        let color = |x: u16, y: u16| {
            let across = u32::from(x) * drawn.blocks.width() / u32::from(cols);
            let [r, g, b] = drawn.blocks.get_pixel(across, u32::from(y)).0;
            Color::Rgb(r, g, b)
        };
        for y in 0..spot.height {
            for x in 0..cols {
                let (top, low) = (color(x, y * 2), color(x, y * 2 + 1));
                let cell = &mut buf[(spot.x + x, spot.y + y)];
                cell.set_style(Style::reset().fg(top).bg(low));
                // some fonts leave a line above the half block
                cell.set_symbol(if top == low { " " } else { "▀" });
            }
        }
        cols
    }
}

pub fn draw(frame: &mut Frame, area: Rect, s: &PodcastScreen, covers: &mut CoverSpots) {
    covers.covered = !matches!(s.overlay, Overlay::None);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title
            Constraint::Length(1), // gap
            Constraint::Length(1), // add, check, save
            Constraint::Min(5),    // panes
            Constraint::Length(1), // totals
            Constraint::Length(1), // bar
            Constraint::Length(1), // note
            Constraint::Length(2), // keys
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(theme::page_title("Podcasts", &s.player.name)),
        rows[0],
    );
    draw_actions(frame, rows[2], s);
    if s.store.podcasts.is_empty() {
        draw_empty(frame, rows[3]);
    } else if area.width >= TWO_PANES {
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length((area.width * 3 / 8).clamp(40, 60)),
                Constraint::Min(50),
            ])
            .split(rows[3]);
        draw_podcasts(frame, panes[0], s);
        draw_episodes(frame, panes[1], s, covers);
    } else if s.pane == Pane::Podcasts {
        draw_podcasts(frame, rows[3], s);
    } else {
        draw_episodes(frame, rows[3], s, covers);
    }
    draw_totals(frame, [rows[4], rows[5], rows[6]], s);
    draw_keys(frame, rows[7], s);
    match &s.overlay {
        Overlay::None => {}
        Overlay::Help => draw_help(frame, area),
        Overlay::Leave => draw_leave(frame, area),
        Overlay::Unfollow(id) => draw_unfollow(frame, area, s.title_of(id), s.has_on_player(id)),
        Overlay::Rule(b) => draw_rule(frame, area, s, b),
        Overlay::Add(b) => {
            // its own covers are on top
            covers.covered = false;
            draw_add(frame, area, s, b, covers)
        }
    }
}

fn draw_actions(frame: &mut Frame, area: Rect, s: &PodcastScreen) {
    let state = if s.dirty() {
        Span::styled("● unsaved changes   ", fg(AMBER))
    } else {
        Span::raw("")
    };
    let save = Line::from(vec![state, theme::keycap("s"), Span::raw(" Save ")]);
    let save_w = save.width() as u16;
    let mut left = vec![Span::raw(" ")];
    left.extend(theme::hint("+", "Add a podcast"));
    if !s.store.podcasts.is_empty() {
        left.extend(theme::hint("u", "Check feeds"));
        let status = match &s.checking {
            Some((title, n, of)) if *of > 0 => format!("checking: {n} of {of}   {title}"),
            Some(_) => "checking…".into(),
            None => {
                let last = s.store.podcasts.iter().map(|p| p.checked).max();
                match last.unwrap_or(0) {
                    0 => "never checked".into(),
                    at => format!("checked {}", ago(at, now())),
                }
            }
        };
        let color = if s.checking.is_some() { YELLOW } else { FAINT };
        left.push(Span::styled(status, fg(color)));
    }
    let left_area = Rect {
        width: area.width.saturating_sub(save_w + 1),
        ..area
    };
    frame.render_widget(Paragraph::new(Line::from(left)), left_area);
    frame.render_widget(Paragraph::new(save).alignment(Alignment::Right), area);
}

fn draw_empty(frame: &mut Frame, area: Rect) {
    let lines = vec![
        Line::raw(""),
        Line::from(Span::styled("No podcasts yet", bold(TEXT))),
        Line::raw(""),
        Line::from(vec![
            theme::keycap("+"),
            Span::styled(" adds one by name or by its feed's address.", fg(MUTED)),
        ]),
        Line::from(vec![
            theme::keycap("o"),
            Span::styled(
                " brings in the list another podcast app exported (OPML).",
                fg(MUTED),
            ),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(theme::panel("Podcasts", theme::LINE)),
        area,
    );
}

/// The first row to show so that `cursor` is in view.
fn scroll(s: &PodcastScreen, pane: Pane, cursor: usize, height: usize) -> usize {
    let cell = &s.offsets[pane as usize];
    let mut off = cell.get().min(cursor);
    if height > 0 && cursor >= off + height {
        off = cursor + 1 - height;
    }
    cell.set(off);
    if s.pane == pane {
        s.page.set(height.saturating_sub(1).max(1));
    }
    off
}

fn filter_line(s: &PodcastScreen, pane: Pane) -> Option<Line<'static>> {
    let text = &s.filters[pane as usize];
    let typing = s.filtering && s.pane == pane;
    (typing || !text.is_empty()).then(|| {
        let mut spans = vec![theme::keycap("/"), Span::raw(format!(" {text}"))];
        if typing {
            spans.push(Span::styled("▏", fg(AMBER)));
        }
        spans.push(Span::styled(
            if typing {
                "  ⏎ done · esc clears"
            } else {
                "  esc clears"
            },
            fg(FAINT),
        ));
        Line::from(spans)
    })
}

/// A podcast's cover, who it is by, its rule and what is chosen. `area` is 8
/// rows high, 4 with the small cover, or 1 for the rule alone; the last row
/// of the first two is a gap.
fn draw_about(
    frame: &mut Frame,
    area: Rect,
    s: &PodcastScreen,
    p: &Podcast,
    covers: &mut CoverSpots,
) {
    let row = |x: u16, y: u16, h: u16| {
        Rect {
            x: area.x + x,
            y: area.y + y,
            width: area.width.saturating_sub(x),
            height: h,
        }
        .intersection(area)
    };
    let rule = s.rule_of(&p.id);
    let mut on = vec![
        theme::keycap("n"),
        Span::styled(" On this player  ", fg(MUTED)),
    ];
    let indent: usize = on.iter().map(Span::width).sum();
    on.push(Span::styled(
        format!(" {} ", rule.map_or("no".into(), |r| r.describe())),
        match rule {
            Some(_) => fg(theme::INK).bg(AMBER).add_modifier(Modifier::BOLD),
            None => fg(TEXT).bg(theme::CAP),
        },
    ));
    let by_hand: Vec<String> = rule
        .map(|r| [(r.pick.len(), "picked"), (r.skip.len(), "left out")])
        .into_iter()
        .flatten()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    let by_hand = by_hand.join(" · ");
    if area.height < 4 {
        on.push(Span::styled(format!("  {by_hand}"), fg(MUTED)));
        frame.render_widget(Paragraph::new(Line::from(on)), area);
        return;
    }

    let size = if area.height >= 8 {
        Size::Big
    } else {
        Size::Small
    };
    let x = covers.draw(
        frame,
        row(0, 0, size.rows()),
        s,
        &p.image,
        &p.title,
        size,
        true,
    ) + if size == Size::Big { 3 } else { 2 };
    let known = plural(s.show_range(&p.id).len(), "episode");
    let mut by = vec![Span::styled(known, fg(MUTED))];
    if !p.author.is_empty() {
        by.insert(0, Span::styled(p.author.clone(), bold(TEXT)));
        by.insert(1, Span::styled(" · ", fg(MUTED)));
    }
    frame.render_widget(Paragraph::new(Line::from(by)), row(x, 0, 1));
    let chosen = goes_on_line(s, &p.id);
    if size == Size::Small {
        on.push(Span::styled(format!("  {by_hand}"), fg(MUTED)));
        frame.render_widget(Paragraph::new(vec![Line::from(on), chosen]), row(x, 1, 2));
        return;
    }
    let about = p.description.as_deref().unwrap_or("");
    let two = two_lines(about, row(x, 1, 1).width as usize);
    frame.render_widget(Paragraph::new(two).style(fg(MUTED)), row(x, 1, 2));
    let lines = vec![
        Line::from(on),
        Line::from(Span::styled(
            format!("{}{by_hand}", " ".repeat(indent)),
            fg(MUTED),
        )),
        chosen,
    ];
    frame.render_widget(Paragraph::new(lines), row(x, 4, 3));
}

/// The start of `text` on two lines of `w` columns, broken between words.
fn two_lines(text: &str, w: usize) -> Vec<Line<'static>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut first = String::new();
    let mut used = 0;
    for word in &words {
        let gap = usize::from(used > 0);
        if used > 0 && first.width() + gap + word.width() > w {
            break;
        }
        if gap > 0 {
            first.push(' ');
        }
        first.push_str(word);
        used += 1;
    }
    let rest = words[used..].join(" ");
    vec![Line::raw(pad(&first, w)), Line::raw(pad(&rest, w))]
}

/// "Chosen: 3 episodes · 2 h 30 min · 120 MB"
fn goes_on_line(s: &PodcastScreen, show: &str) -> Line<'static> {
    let (n, bytes, secs) = s.goes_on(show);
    Line::from(match n {
        0 => vec![Span::styled(
            "Nothing from this podcast is chosen.",
            fg(FAINT),
        )],
        _ => vec![
            Span::styled("Chosen: ", fg(MUTED)),
            Span::styled(plural(n, "episode"), bold(TEXT)),
            Span::styled(
                format!(" · {} · {}", hours(secs), human_size(bytes)),
                fg(MUTED),
            ),
        ],
    })
}

/// Splits a filter row off the top of a pane when it has one.
fn with_filter(frame: &mut Frame, inner: Rect, s: &PodcastScreen, pane: Pane) -> Rect {
    let Some(line) = filter_line(s, pane) else {
        return inner;
    };
    if inner.height < 2 {
        return inner;
    }
    frame.render_widget(Paragraph::new(line), Rect { height: 1, ..inner });
    Rect {
        y: inner.y + 1,
        height: inner.height - 1,
        ..inner
    }
}

fn change_spans(add: u64, rm: u64, base: Style) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    if add > 0 {
        out.push(Span::styled(
            format!("+{}", human_size(add)),
            base.fg(GREEN),
        ));
    }
    if rm > 0 {
        let gap = if add > 0 { "  " } else { "" };
        out.push(Span::styled(
            format!("{gap}−{}", human_size(rm)),
            base.fg(RED),
        ));
    }
    out
}

fn draw_podcasts(frame: &mut Frame, area: Rect, s: &PodcastScreen) {
    let here = s.pane == Pane::Podcasts;
    let block = theme::panel("Podcasts", if here { AMBER } else { theme::LINE });
    let inner = with_filter(frame, block.inner(area), s, Pane::Podcasts);
    frame.render_widget(block, area);
    let rows = s.rows();
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("No matches.", fg(FAINT))),
            inner,
        );
        return;
    }
    let w = inner.width as usize;
    let cursor = s.row.min(rows.len() - 1);
    // two lines each
    let shown = (inner.height as usize / 2).max(1);
    let off = scroll(s, Pane::Podcasts, cursor, shown);
    let mut lines = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(off).take(shown) {
        let base = if i == cursor {
            Style::default().bg(theme::CURSOR)
        } else {
            Style::default()
        };
        let mark = Span::styled(
            if i == cursor { "▸ " } else { "  " },
            base.fg(if here { AMBER } else { FAINT })
                .add_modifier(Modifier::BOLD),
        );
        match row {
            Row::New => {
                let n = s.episodes.iter().filter(|e| s.is_fresh(e)).count();
                let count = if n > 0 {
                    format!("{n} new")
                } else {
                    "none".into()
                };
                lines.push(Line::from(vec![
                    mark,
                    Span::styled(pad("★   New episodes", w.saturating_sub(12)), base.fg(TEXT)),
                    Span::styled(rpad(&count, 10), base.fg(if n > 0 { GREEN } else { FAINT })),
                ]));
                lines.push(Line::from(Span::styled(" ".repeat(w), base)));
            }
            Row::Podcast(p) => {
                let p = &s.store.podcasts[*p];
                let rule = s.rule_of(&p.id);
                let (box_, color) = match rule {
                    None => ("[ ]", FAINT),
                    Some(r) if r.rule == Rule::PickedOnly => ("[~]", AMBER_SOFT),
                    Some(_) => ("[x]", AMBER),
                };
                let new = s.new_in(&p.id);
                let new = if new > 0 {
                    format!("{new} new")
                } else {
                    String::new()
                };
                lines.push(Line::from(vec![
                    mark,
                    Span::styled(
                        format!("{box_} "),
                        base.fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        pad(&p.title, w.saturating_sub(15)),
                        base.fg(if rule.is_some() { TEXT } else { MUTED }),
                    ),
                    Span::styled(rpad(&new, 9), base.fg(GREEN)),
                ]));
                let (detail, detail_color) = if !p.error.is_empty() {
                    (p.error.clone(), RED)
                } else {
                    match rule {
                        None => ("not on this player".into(), FAINT),
                        Some(r) => {
                            let picked = r.pick.len();
                            let extra = match (r.rule, picked) {
                                (_, 0) => String::new(),
                                (Rule::PickedOnly, n) => format!(": {n}"),
                                (_, n) => format!(" + {n} picked"),
                            };
                            (r.describe() + &extra, MUTED)
                        }
                    }
                };
                let (add, rm) = s.changes(Some(&p.id));
                let change = if p.error.is_empty() {
                    change_spans(add, rm, base)
                } else {
                    Vec::new()
                };
                let change_w: usize = change.iter().map(Span::width).sum();
                let mut second = vec![
                    Span::styled("      ", base),
                    Span::styled(
                        pad(&detail, w.saturating_sub(7 + change_w)),
                        base.fg(detail_color),
                    ),
                    Span::styled(" ", base),
                ];
                second.extend(change);
                lines.push(Line::from(second));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_episodes(frame: &mut Frame, area: Rect, s: &PodcastScreen, covers: &mut CoverSpots) {
    let here = s.pane == Pane::Episodes;
    let podcast = s.podcast();
    let title = podcast.map_or("New episodes", |p| p.title.as_str());
    let title = pad(
        title,
        title.width().min((area.width as usize).saturating_sub(6)),
    );
    let block = theme::panel(&title, if here { AMBER } else { theme::LINE });
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    let take = |inner: &mut Rect, n: u16| {
        let n = n.min(inner.height);
        let top = Rect {
            height: n,
            ..*inner
        };
        inner.y += n;
        inner.height -= n;
        top
    };

    if let Some(p) = podcast {
        let height = match () {
            _ if inner.height >= 24 && inner.width >= 60 => 8,
            _ if inner.height > 12 && inner.width >= 40 => 4,
            _ => 1,
        };
        draw_about(frame, take(&mut inner, height), s, p, covers);
    }
    let mut inner = with_filter(frame, inner, s, Pane::Episodes);

    // the highlighted episode's details take the bottom when there is room
    let listed = s.listed();
    let details = if inner.height >= 16 && !listed.is_empty() {
        8
    } else {
        0
    };
    let detail_area = Rect {
        y: inner.y + inner.height - details,
        height: details,
        ..inner
    };
    inner.height -= details;

    if listed.is_empty() {
        let text = match podcast {
            _ if !s.filters[1].is_empty() => "No matches.",
            None => "Nothing new since you last opened each podcast. u checks the feeds.",
            Some(p) if !p.error.is_empty() => "Its feed could not be read. r tries again.",
            Some(_) if s.checking.is_some() => "Reading its feed…",
            Some(_) => "No episodes yet. r reads its feed.",
        };
        frame.render_widget(
            Paragraph::new(Span::styled(text, fg(FAINT))).wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }

    // narrow panes give up the length, then the played state
    let w = inner.width as usize;
    let (w_date, w_why, w_on) = (9, 13, 3);
    let w_len = if w >= 72 { 7 } else { 0 };
    let w_played = if w >= 56 { 12 } else { 0 };
    let w_title = w.saturating_sub(6 + w_date + w_len + w_played + w_why + w_on);
    let mut head = pad("episode", w_title) + &pad("date", w_date);
    if w_len > 0 {
        head += &rpad("length ", w_len);
    }
    if w_played > 0 {
        head += &pad("  played", w_played);
    }
    head += &pad(" why", w_why);
    // "on" is short for on the player: ● now, + going on, − coming off
    head += &rpad("on", w_on);
    frame.render_widget(
        Paragraph::new(Span::styled(format!("      {head}"), fg(FAINT))),
        take(&mut inner, 1),
    );
    let cursor = s.episode.min(listed.len() - 1);
    let height = inner.height as usize;
    let off = scroll(s, Pane::Episodes, cursor, height);
    let today = now();
    let mut lines = Vec::new();
    for (n, &i) in listed.iter().enumerate().skip(off).take(height) {
        let e = &s.episodes[i];
        let d = s.decided[i].as_ref();
        let base = if here && n == cursor {
            Style::default().bg(theme::CURSOR)
        } else {
            Style::default()
        };
        let (box_, color) = box_of(d);
        let name = match podcast {
            Some(_) => e.title.clone(),
            None => format!("{} · {}", e.title, s.title_of(&e.show)),
        };
        let mut spans = vec![
            Span::styled(
                if here && n == cursor { "▸ " } else { "  " },
                base.fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{box_} "),
                base.fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                pad(&name, w_title.saturating_sub(2)) + "  ",
                base.fg(if box_ == "[x]" { TEXT } else { MUTED }),
            ),
            Span::styled(pad(&day(e.published, today), w_date), base.fg(FAINT)),
        ];
        if w_len > 0 {
            let len = match e.length_s {
                0 => String::new(),
                l => format!("{} min ", (l / 60).max(1)),
            };
            spans.push(Span::styled(rpad(&len, w_len), base.fg(MUTED)));
        }
        if w_played > 0 {
            let (text, color) = played(s, e);
            spans.push(Span::styled(
                pad(&format!("  {text}"), w_played),
                base.fg(color),
            ));
        }
        let (why, why_color) = why_of(d, s.on_player.contains(&(e.show.clone(), e.id.clone())));
        spans.push(Span::styled(
            pad(&format!(" {why}"), w_why),
            base.fg(why_color),
        ));
        spans.extend(on_player(d, base, w_on));
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    if details > 0 {
        draw_details(frame, detail_area, s, &s.episodes[listed[cursor]]);
    }
}

fn box_of(d: Option<&Decision>) -> (&'static str, Color) {
    match d {
        Some(d) if matches!(d.action, Action::Add | Action::Keep) => ("[x]", AMBER),
        Some(d) if d.why == Why::NoRoom => ("[!]", RED),
        Some(d) if d.why == Why::LeftOut => ("[-]", RED),
        _ => ("[ ]", FAINT),
    }
}

fn played(s: &PodcastScreen, e: &Episode) -> (String, Color) {
    if e.played {
        ("played".into(), FAINT)
    } else if e.half_played() {
        (format!("at {}", clock(e.position_ms)), YELLOW)
    } else if s.is_fresh(e) {
        ("new".into(), GREEN)
    } else {
        ("unplayed".into(), MUTED)
    }
}

/// Why it goes on or comes off. One that simply isn't chosen needs no reason.
fn why_of(d: Option<&Decision>, on: bool) -> (&'static str, Color) {
    match d {
        Some(d) if d.why == Why::NoRoom => (d.why.text(), RED),
        Some(d) if d.action != Action::Leave || d.why == Why::LeftOut || on => {
            (d.why.text(), MUTED)
        }
        _ => ("", FAINT),
    }
}

fn on_player(d: Option<&Decision>, base: Style, w: usize) -> Vec<Span<'static>> {
    let (text, color) = match d.map(|d| d.action) {
        Some(Action::Add) => ("+", GREEN),
        Some(Action::Keep) => ("●", GREEN),
        Some(Action::Remove) => ("●−", RED),
        _ => ("", FAINT),
    };
    vec![Span::styled(
        rpad(text, w),
        base.fg(color).add_modifier(Modifier::BOLD),
    )]
}

fn draw_details(frame: &mut Frame, area: Rect, s: &PodcastScreen, e: &Episode) {
    let w = area.width as usize;
    let mut facts = vec![day(e.published, now()), hours(e.length_s.into())];
    if e.size > 0 || e.file_size > 0 {
        facts.push(human_size(e.bytes()));
    }
    facts.retain(|f| !f.is_empty());
    let facts = facts.join(" · ");
    let mut lines = vec![
        Line::from(Span::styled("─".repeat(w), fg(theme::RULE))),
        Line::from(vec![
            Span::styled(
                pad(&e.title, w.saturating_sub(facts.width() + 2)),
                bold(TEXT),
            ),
            Span::styled(format!("  {facts}"), fg(MUTED)),
        ]),
    ];
    if e.half_played() {
        let total = u64::from(e.length_s) * 1000;
        let label = format!("stopped at {} ", clock(e.position_ms));
        let bar = w.saturating_sub(label.width());
        let done = match total {
            0 => 0,
            _ => (bar as u64 * e.position_ms.min(total) / total) as usize,
        };
        lines.push(Line::from(vec![
            Span::styled(label, fg(YELLOW)),
            Span::styled("━".repeat(done), fg(AMBER)),
            Span::styled("━".repeat(bar - done), fg(theme::LINE)),
        ]));
    }
    // the podcast's own panel says this at its top
    let foot = u16::from(s.podcast().is_none()).min(area.height.saturating_sub(lines.len() as u16));
    let top = Rect {
        height: lines.len() as u16,
        ..area
    };
    let text = Rect {
        y: area.y + top.height,
        height: area.height.saturating_sub(top.height + foot),
        ..area
    };
    let last = Rect {
        y: area.y + area.height - foot,
        height: foot,
        ..area
    };
    frame.render_widget(Paragraph::new(lines), top);
    let (text_value, color) = if e.error.is_empty() {
        (e.description.clone(), MUTED)
    } else {
        (format!("Download failed: {}", e.error), RED)
    };
    frame.render_widget(
        Paragraph::new(Span::styled(text_value, fg(color))).wrap(Wrap { trim: true }),
        text,
    );
    frame.render_widget(Paragraph::new(goes_on_line(s, &e.show)), last);
}

fn draw_totals(frame: &mut Frame, [totals, bar, note]: [Rect; 3], s: &PodcastScreen) {
    let (mut n, mut bytes, mut secs, mut no_room) = (0, 0u64, 0u64, 0);
    for d in s.decided.iter().flatten() {
        if matches!(d.action, Action::Add | Action::Keep) {
            n += 1;
            bytes += d.bytes;
            secs += u64::from(d.length_s);
        }
        no_room += usize::from(d.why == Why::NoRoom);
    }
    let mut spans = vec![
        Span::raw(" Chosen "),
        Span::styled(n.to_string(), bold(AMBER)),
        Span::raw(if n == 1 { " episode" } else { " episodes" }),
    ];
    if n > 0 {
        spans.push(Span::raw(format!(" · {} · ", hours(secs))));
        spans.push(Span::styled(
            human_size(bytes),
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    let (budget, music) = (s.player.budget, s.player.music);
    if budget > 0 {
        spans.push(Span::styled(
            format!(
                "   with music {} of {}",
                human_size(bytes + music),
                human_size(budget)
            ),
            fg(MUTED),
        ));
    }
    let (add, rm) = s.changes(None);
    let change = Line::from(vec![
        Span::styled(format!("+{} to copy", human_size(add)), fg(GREEN)),
        Span::raw("   "),
        Span::styled(format!("−{} to remove ", human_size(rm)), fg(RED)),
    ]);
    let left = Line::from(spans);
    if left.width() + change.width() + 2 <= totals.width as usize {
        frame.render_widget(Paragraph::new(change).alignment(Alignment::Right), totals);
        let left_w = left.width() as u16;
        frame.render_widget(
            Paragraph::new(left),
            Rect {
                width: left_w,
                ..totals
            },
        );
    } else {
        frame.render_widget(Paragraph::new(left), totals);
    }

    let over = no_room > 0 || (budget > 0 && bytes + music > budget);
    let w = (bar.width as usize).saturating_sub(2);
    let part = |b: u64| match budget {
        0 => 0,
        _ => ((b as f64 / budget as f64).min(1.0) * w as f64).round() as usize,
    };
    // a little is still something
    let pod = part(bytes).max(usize::from(bytes > 0 && budget > 0 && w > 0));
    let mus = part(music).min(w - pod.min(w));
    let red = Color::Rgb(255, 107, 107);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled("█".repeat(pod), fg(if over { red } else { YELLOW })),
            Span::styled("█".repeat(mus), fg(AMBER)),
            Span::styled("░".repeat(w - pod - mus), fg(Color::Rgb(48, 54, 61))),
        ])),
        bar,
    );

    let (text, color) = match &s.note {
        Err(e) => (e.clone(), RED),
        Ok(t) if !t.is_empty() => (t.clone(), GREEN),
        _ if no_room > 0 => (
            format!(
                "No room for {}, marked [!]",
                plural(no_room, "chosen episode")
            ),
            RED,
        ),
        _ if !s.player.not_synced.is_empty() && !s.store.podcasts.is_empty() => {
            (s.player.not_synced.into(), YELLOW)
        }
        _ if budget > 0 && bytes + music > budget => (
            "Podcasts take their space first; music fills what is left".into(),
            YELLOW,
        ),
        _ => (String::new(), FAINT),
    };
    frame.render_widget(
        Paragraph::new(Span::styled(format!(" {text}"), fg(color))),
        note,
    );
}

fn draw_keys(frame: &mut Frame, area: Rect, s: &PodcastScreen) {
    // (key, label, priority): the lowest give way on a narrow terminal
    let mut keys: Vec<(&str, &str, i32)> = if s.store.podcasts.is_empty() {
        vec![
            ("+", "add", 9),
            ("o", "import OPML", 8),
            ("esc", "back", 7),
            ("?", "keys", 10),
        ]
    } else if s.pane == Pane::Podcasts {
        vec![
            ("↑↓", "move", 2),
            ("⏎", "episodes", 7),
            ("space", "on / off", 8),
            ("n", "how many", 6),
            ("d", "unfollow", 3),
            ("o", "import OPML", 1),
            ("/", "filter", 4),
            ("s", "save", 9),
            ("?", "keys", 10),
        ]
    } else {
        vec![
            ("↑↓", "move", 1),
            ("⌫", "podcasts", 7),
            ("space", "choose", 8),
            ("x", "leave out", 5),
            ("n", "how many", 4),
            ("m", "mark played", 6),
            ("/", "filter", 3),
            ("s", "save", 9),
            ("?", "keys", 10),
        ]
    };
    let width = |keys: &[(&str, &str, i32)]| -> usize {
        1 + keys
            .iter()
            .map(|k| k.0.width() + k.1.width() + 6)
            .sum::<usize>()
    };
    while width(&keys) > area.width as usize + 3 {
        let Some(at) = (0..keys.len()).min_by_key(|&i| keys[i].2) else {
            break;
        };
        keys.remove(at);
    }
    let keys: Vec<(&str, &str)> = keys.iter().map(|k| (k.0, k.1)).collect();
    theme::footer(frame, area, &keys, "");
}

// ---------------------------------------------------------------- popups

fn popup(frame: &mut Frame, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    let block = theme::popup(title, AMBER);
    let inner = block.inner(r);
    frame.render_widget(Clear, r);
    frame.render_widget(block, r);
    inner
}

fn key_line(keys: &[(&str, &str)]) -> Line<'static> {
    Line::from(
        keys.iter()
            .flat_map(|(k, l)| theme::hint(k, l))
            .collect::<Vec<_>>(),
    )
}

/// The bottom row of a popup.
fn foot(frame: &mut Frame, inner: Rect, keys: &[(&str, &str)]) {
    if inner.height > 0 {
        let row = Rect {
            y: inner.y + inner.height - 1,
            height: 1,
            ..inner
        };
        frame.render_widget(Clear, row);
        frame.render_widget(
            Paragraph::new(key_line(keys)).style(Style::default().bg(theme::CAP)),
            row,
        );
    }
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let inner = popup(frame, area, 78, 25, "Keys");
    let rows = [
        ("↑ ↓  j k", "move (PgUp PgDn Home End jump)"),
        ("tab  ⏎  ⌫", "podcasts ⇄ their episodes"),
        ("space", "podcast: on this player or not (its rule is kept)"),
        ("", "episode: choose it, or not"),
        ("x", "leave an episode out, whatever the rule says"),
        ("n", "how many episodes: the podcast's rule"),
        ("m", "mark an episode played or unplayed"),
        ("/", "filter this pane"),
        ("+  a", "add a podcast: name, feed address or OPML file"),
        ("o", "import an OPML file"),
        ("u", "check every feed for new episodes"),
        ("r", "check this podcast's feed"),
        ("d  del", "unfollow"),
        ("s", "save this player's choices"),
        ("esc", "clear the filter, then back to the menu"),
    ];
    let mut lines: Vec<Line> = rows
        .iter()
        .map(|(k, l)| match *k {
            "" => Line::from(Span::raw(format!("{:13}{l}", ""))),
            k => {
                let cap = theme::keycap(k);
                let gap = " ".repeat(13usize.saturating_sub(cap.width()));
                Line::from(vec![cap, Span::raw(format!("{gap}{l}"))])
            }
        })
        .collect();
    lines.push(Line::raw(""));
    for t in [
        "Boxes: [x] chosen  [~] only what you pick  [-] left out  [!] no room",
        "On:    ● on the player  + goes on  ●− comes off",
        "Left out wins, then picked, then half played, then the rule.",
        "Following, unfollowing and played marks are saved at once.",
    ] {
        lines.push(Line::from(Span::styled(t, fg(GROUP))));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    foot(frame, inner, &[("esc", "close")]);
}

fn draw_leave(frame: &mut Frame, area: Rect) {
    let inner = popup(frame, area, 66, 6, "Leave with unsaved changes?");
    frame.render_widget(
        Paragraph::new(Span::styled(
            "Your podcast choices for this player are not saved yet.",
            fg(MUTED),
        )),
        inner,
    );
    foot(
        frame,
        inner,
        &[
            ("s", "save and leave"),
            ("y", "discard"),
            ("n", "keep editing"),
        ],
    );
}

fn draw_unfollow(frame: &mut Frame, area: Rect, title: &str, on_player: bool) {
    let inner = popup(frame, area, 66, 8, "Unfollow?");
    let lines = vec![
        Line::from(Span::styled(title.to_string(), bold(TEXT))),
        Line::raw(""),
        Line::from(Span::styled(
            "Its feed is no longer checked, for any player. Its rules and what you have played are kept, in case you follow it again.",
            fg(MUTED),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    if on_player {
        let keys = [
            ("y", "unfollow"),
            ("t", "and take its episodes off"),
            ("n", "keep it"),
        ];
        foot(frame, inner, &keys);
    } else {
        foot(frame, inner, &[("y", "unfollow"), ("n", "keep it")]);
    }
}

fn draw_rule(frame: &mut Frame, area: Rect, s: &PodcastScreen, b: &RuleBox) {
    let title = format!("{} on {}", s.title_of(&b.show), s.player.name);
    let title = pad(&title, title.width().min(66));
    let inner = popup(frame, area, 76, 18, &title);
    let w = inner.width as usize;
    let mut lines: Vec<Line> = CHOICES
        .iter()
        .map(|c| {
            (
                c.1,
                c.2,
                matches!(c.0, Rule::NewestUnplayed | Rule::NextUnplayed),
            )
        })
        .chain([("Not on this player", "keep following it", false)])
        .enumerate()
        .map(|(i, (name, why, counted))| {
            let here = i == b.choice;
            let base = if here {
                Style::default().bg(theme::CURSOR)
            } else {
                Style::default()
            };
            let count = match (counted, here) {
                (true, true) => format!("‹ {} ›", b.count),
                (true, false) => format!("  {}", b.count),
                _ => String::new(),
            };
            Line::from(vec![
                Span::styled(
                    if here { "(•) " } else { "( ) " },
                    base.fg(if here { AMBER } else { FAINT }),
                ),
                Span::styled(pad(name, 23), base.fg(if here { TEXT } else { MUTED })),
                Span::styled(pad(&count, 8), base.fg(AMBER)),
                Span::styled(pad(why, w.saturating_sub(35)), base.fg(FAINT)),
            ])
        })
        .collect();
    lines.push(Line::from(Span::styled("─".repeat(w), fg(theme::RULE))));
    lines.push(outcome_line(b));
    let room = (inner.height as usize).saturating_sub(lines.len() + 1);
    let extra = b.outcome.len().saturating_sub(room);
    let shown = if extra > 0 {
        room.saturating_sub(1)
    } else {
        room
    };
    for d in b.outcome.iter().take(shown) {
        let title = s
            .show_range(&d.show)
            .map(|i| &s.episodes[i])
            .find(|e| e.id == d.episode)
            .map_or("", |e| e.title.as_str());
        let (sign, color) = match d.action {
            Action::Add => ("+ ", GREEN),
            Action::Keep => ("● ", GREEN),
            Action::Remove => ("− ", RED),
            Action::Leave => ("! ", RED),
        };
        lines.push(Line::from(vec![
            Span::styled(sign, bold(color)),
            Span::styled(pad(title, w.saturating_sub(18)), fg(TEXT)),
            Span::styled(format!("  {}", d.why.text()), fg(MUTED)),
        ]));
    }
    if extra > 0 {
        let more = b.outcome.len() - shown;
        lines.push(Line::from(Span::styled(
            format!("  and {more} more"),
            fg(FAINT),
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    foot(
        frame,
        inner,
        &[
            ("↑↓", "rule"),
            ("←→", "how many"),
            ("⏎", "use this"),
            ("esc", "cancel"),
        ],
    );
}

fn outcome_line(b: &RuleBox) -> Line<'static> {
    let (n, bytes, secs) = b
        .outcome
        .iter()
        .filter(|d| matches!(d.action, Action::Add | Action::Keep))
        .fold((0, 0, 0), |(n, b, s), d| {
            (n + 1, b + d.bytes, s + u64::from(d.length_s))
        });
    Line::from(Span::styled(
        match n {
            0 => "With this, no episodes are chosen".to_string(),
            _ => format!(
                "With this: {} · {} · {}",
                plural(n, "episode"),
                hours(secs),
                human_size(bytes)
            ),
        },
        fg(MUTED),
    ))
}

fn draw_add(frame: &mut Frame, area: Rect, s: &PodcastScreen, b: &AddBox, covers: &mut CoverSpots) {
    let h = if b.hits.is_empty() { 8 } else { 32 };
    let inner = popup(frame, area, 96, h, "Add a podcast");
    let w = inner.width as usize;
    let field = w.saturating_sub(2);
    // the end of a long address is the part being typed
    let mut shown: String = b.input.clone();
    while !shown.is_empty() && shown.width() + 1 > field {
        shown.remove(0);
    }
    let caret = if b.in_list { " " } else { "▏" };
    let mut lines = vec![
        Line::from(Span::styled(
            pad(&format!(" {shown}{caret}"), w),
            fg(if b.in_list { MUTED } else { TEXT }).bg(theme::INK),
        )),
        Line::from(Span::styled(
            format!(
                "Name, feed address or OPML file. Names go to {}.",
                s.searches
            ),
            fg(FAINT),
        )),
    ];
    lines.push(Line::from(match &b.note {
        Ok(t) => Span::styled(t.clone(), fg(YELLOW)),
        Err(e) => Span::styled(e.clone(), fg(RED)),
    }));
    frame.render_widget(Paragraph::new(lines), inner);
    if b.hits.is_empty() {
        foot(frame, inner, &[("⏎", "search or add"), ("esc", "cancel")]);
        return;
    }
    let body = Rect {
        y: inner.y + 3,
        height: inner.height.saturating_sub(7),
        ..inner
    };
    // three lines each, with a gap between
    let rows = ((body.height as usize + 1) / 4).max(1);
    let off = (b.cursor + 1).saturating_sub(rows);
    for (i, hit) in b.hits.iter().enumerate().skip(off).take(rows) {
        let here = i == b.cursor;
        let base = if here && b.in_list {
            Style::default().bg(theme::CURSOR)
        } else {
            Style::default()
        };
        let item = Rect {
            y: body.y + (i - off) as u16 * 4,
            height: 3,
            ..body
        }
        .intersection(body);
        let mark = if here { "▸" } else { "" };
        frame.render_widget(Paragraph::new(mark).style(base.fg(AMBER)), item);
        let spot = Rect {
            x: item.x + 2,
            width: item.width.saturating_sub(2),
            ..item
        };
        let x = 2 + covers.draw(frame, spot, s, &hit.image, &hit.title, Size::Small, false) + 2;
        let text = Rect {
            x: item.x + x,
            width: item.width.saturating_sub(x),
            ..item
        }
        .intersection(item);
        let followed = s.store.find_url(&hit.feed_url).is_some();
        let side = if followed { "✓ followed " } else { "" };
        let mut facts = vec![hit.genre.clone()];
        if hit.episodes > 0 {
            facts.push(plural(hit.episodes as usize, "episode"));
        }
        if !hit.latest.is_empty() {
            facts.push(format!("newest {}", hit.latest));
        }
        if hit.from_index {
            facts.push("Podcast Index".into());
        }
        facts.retain(|f| !f.is_empty());
        let w = text.width as usize;
        let title = if here { bold(TEXT) } else { fg(TEXT) };
        let lines = vec![
            Line::from(vec![
                Span::styled(pad(&hit.title, w.saturating_sub(side.width())), title),
                Span::styled(side, fg(GREEN)),
            ]),
            Line::from(Span::styled(pad(&hit.author, w), fg(MUTED))),
            Line::from(Span::styled(pad(&facts.join(" · "), w), fg(FAINT))),
        ];
        frame.render_widget(Paragraph::new(lines).style(base), text);
    }
    let name = match CHOICES.get(b.choice) {
        Some((Rule::NewestUnplayed, ..)) => "3 newest unplayed",
        Some((Rule::NextUnplayed, ..)) => "next 3 unplayed, in order",
        Some(c) => c.1,
        None => "not on this player",
    };
    let rule = Rect {
        y: inner.y + inner.height.saturating_sub(3),
        height: 1,
        ..inner
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            theme::keycap("←→"),
            Span::styled(format!(" On {}:  ", s.player.name), fg(MUTED)),
            Span::styled(format!("‹ {name} ›"), bold(AMBER)),
        ])),
        rule,
    );
    if b.in_list {
        foot(
            frame,
            inner,
            &[
                ("⏎", "add"),
                ("+", "add, keep looking"),
                ("tab", "search again"),
                ("esc", "close"),
            ],
        );
    } else {
        foot(
            frame,
            inner,
            &[("⏎", "search"), ("tab", "results"), ("esc", "close")],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_its_columns() {
        for s in [
            "short",
            "a much longer title",
            "日本語のタイトル",
            "🎅🏻 holiday",
            "",
        ] {
            assert_eq!(pad(s, 9).width(), 9, "{s}");
            assert_eq!(rpad(s, 9).width(), 9, "{s}");
        }
        assert_eq!(pad("a much longer", 7), "a much…");
        assert_eq!(pad("x", 0), "");
    }

    #[test]
    fn says_times_as_people_do() {
        assert_eq!(hours(39_240), "10 h 54 min");
        assert_eq!(
            (hours(0), hours(20), hours(3600)),
            (String::new(), "1 min".into(), "1 h".into())
        );
        assert_eq!(
            (clock(1_450_000), clock(3_723_000)),
            ("24:10".into(), "1:02:03".into())
        );
        let nov3 = 1_793_685_600;
        assert_eq!(day(nov3, nov3), "3 Nov");
        assert_eq!(day(nov3, nov3 + 90 * 86_400), "Nov 2026");
        assert_eq!(civil(1_709_164_800), (2024, 2, 29));
        assert_eq!(ago(1000, 1000 + 480), "8 min ago");
        assert_eq!(ago(2000, 1000), "just now");
    }
}
