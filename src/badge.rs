//! The little ferry beside the title on the dashboard: the app icon's boat,
//! two rows tall, with puffs of smoke leaving its stack and streaming back
//! over the stern on a loop.
//!
//! Drawn on square pixels, two to a terminal cell. Empty pixels are left
//! clear (`▀`/`▄` over the terminal's own background), so it sits on the
//! header like text does.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::sprites::Rgb;

/// Size in cells.
pub const WIDTH: u16 = 10;
pub const ROWS: u16 = 2;
const W: usize = WIDTH as usize;
const H: usize = ROWS as usize * 2;

const LINE: Rgb = (58, 65, 75);
const SEP: Rgb = (91, 99, 109);
const MUTED: Rgb = (154, 163, 173);
const TEXT: Rgb = (215, 221, 228);
const INK: Rgb = (13, 16, 20);
const AMBER: Rgb = (255, 176, 32);
const SOFT: Rgb = (255, 207, 115);

/// The boat, bow to the right: `S` is the cabin's glass, `,` a porthole.
const BOAT: [&str; H] = ["......X...", "...SSSS...", "XXXXX,XXXX", ".XXXXXXXX."];
/// The stack's column.
const STACK_X: usize = 6;

/// Smoke: a puff every 340 ms, each lasting 1.6 s.
const PUFF_EVERY: u64 = 340;
const PUFF_LIFE: u64 = 1600;
/// White when new, fading through the greys.
const SMOKE: [Rgb; 4] = [TEXT, MUTED, SEP, LINE];

/// A frame: each pixel lit or clear.
pub type Frame = [[Option<Rgb>; W]; H];

pub fn frame(ms: u64) -> Frame {
    let mut f: Frame = [[None; W]; H];
    // Puffs leave the top of the stack and stream back along the top row.
    let newest = ms / PUFF_EVERY * PUFF_EVERY;
    for j in 0..PUFF_LIFE.div_ceil(PUFF_EVERY) {
        let Some(born) = newest.checked_sub(j * PUFF_EVERY) else {
            continue;
        };
        let age = (ms - born) as f64 / PUFF_LIFE as f64;
        if age >= 1.0 {
            continue;
        }
        let x = (STACK_X as f64 - 1.0 - age * STACK_X as f64 * 0.9).round();
        if x >= 0.0 {
            f[0][x as usize] = Some(SMOKE[((age * 4.0) as usize).min(3)]);
        }
    }
    for (y, row) in BOAT.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            let col = match c {
                'X' => AMBER,
                'S' => SOFT,
                ',' => INK,
                _ => continue,
            };
            f[y][x] = Some(col);
        }
    }
    f
}

/// The ferry as a widget, at the top left of its area.
pub struct Badge {
    pub ms: u64,
}

impl Widget for Badge {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < WIDTH || area.height < ROWS {
            return;
        }
        let f = frame(self.ms);
        let rgb = |c: Rgb| Color::Rgb(c.0, c.1, c.2);
        for row in 0..ROWS as usize {
            for x in 0..W {
                let cell = &mut buf[(area.x + x as u16, area.y + row as u16)];
                match (f[row * 2][x], f[row * 2 + 1][x]) {
                    (Some(t), Some(b)) => {
                        cell.set_char('▀')
                            .set_style(Style::default().fg(rgb(t)).bg(rgb(b)));
                    }
                    (Some(t), None) => {
                        cell.set_char('▀').set_style(Style::default().fg(rgb(t)));
                    }
                    (None, Some(b)) => {
                        cell.set_char('▄').set_style(Style::default().fg(rgb(b)));
                    }
                    (None, None) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smoke(f: &Frame) -> Vec<usize> {
        (0..STACK_X)
            .filter(|&x| matches!(f[0][x], Some(c) if SMOKE.contains(&c)))
            .collect()
    }

    #[test]
    fn the_ferry_holds_still() {
        let boat = |ms| {
            let f = frame(ms);
            (1..H).map(|y| f[y]).collect::<Vec<_>>()
        };
        for ms in (0..5000).step_by(90) {
            assert_eq!(boat(ms), boat(0));
        }
        assert_eq!(frame(0)[2][5], Some(INK), "the porthole");
    }

    #[test]
    fn smoke_streams_back_from_the_stack() {
        for ms in (2000..6000).step_by(70) {
            let puffs = smoke(&frame(ms));
            assert!(!puffs.is_empty(), "no smoke at {ms}");
            assert!(puffs.iter().all(|&x| x < STACK_X), "{puffs:?}");
        }
        // A new puff starts white beside the stack, and moves astern.
        let born = 4 * PUFF_EVERY;
        assert_eq!(frame(born)[0][STACK_X - 1], Some(TEXT));
        assert_ne!(smoke(&frame(born)), smoke(&frame(born + 250)));
    }

    #[test]
    fn empty_pixels_stay_clear() {
        let area = Rect::new(0, 0, 12, 2);
        let mut buf = Buffer::empty(area);
        Badge { ms: 1234 }.render(area, &mut buf);
        // Sky over the bow: untouched.
        assert_eq!(buf[(9, 0)].symbol(), " ");
        assert_eq!(buf[(9, 0)].bg, Color::Reset);
        // The hull fills the bottom row.
        assert!((1..9).all(|x| buf[(x, 1)].symbol() == "▀"));
    }
}
