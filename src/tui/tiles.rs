//! Where the Devices screen puts its tiles, and how the keys move over them.
//!
//! Up to four players stand side by side. One more starts a second row, and
//! what does not fit in two rows goes to a next page.

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use crate::sprites;
use crate::ui::theme;

/// Most tiles side by side.
const ACROSS: usize = 4;
/// Most rows on a page.
const DOWN: usize = 2;
/// Lines of text under a picture.
pub(super) const TEXT_H: u16 = 5;
/// The narrowest tile: borders and the widest small sprite.
const MIN_W: u16 = sprites::MAX_WIDTH as u16 + 4;
/// Wide enough for the text of most players, where there is room.
const TEXT_W: u16 = 34;
/// Tallest and shortest picture, in pixels (two per terminal row), when the
/// terminal shows the PNGs. Text sprites come in the hand-drawn sizes.
const PICTURE_MAX: usize = 64;
const PICTURE_MIN: usize = 16;
/// Columns for the arrow at each side, when there is more than one page.
const ARROW_W: u16 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tiles {
    /// Sprite height in pixels.
    pub sprite: usize,
    pub width: u16,
    pub height: u16,
    pub grid: Grid,
    /// Columns left free at each side, for the arrows.
    pub margin: u16,
}

impl Tiles {
    /// The biggest tiles for `n` players in `area`, or `None` when it is too
    /// small for any.
    pub fn fit(area: Rect, n: usize, pictures: bool) -> Option<Self> {
        let across = |width: u16| ACROSS.min((width / MIN_W) as usize);
        let cols = across(area.width).min(n.max(1));
        if cols == 0 {
            return None;
        }
        let place = |width: u16| {
            let sized = |rows| Self::sized(width, area.height, Grid { cols, rows }, pictures);
            let two = if n > cols { sized(DOWN) } else { None };
            two.or_else(|| sized(1))
        };
        let tiles = place(area.width)?;
        let inside = area.width.saturating_sub(2 * ARROW_W);
        // the arrows go on the border where they would cost a column of tiles
        if n <= tiles.grid.page() || across(inside) < cols {
            return Some(tiles);
        }
        place(inside).map(|tiles| Self {
            margin: ARROW_W,
            ..tiles
        })
    }

    fn sized(width: u16, height: u16, grid: Grid, pictures: bool) -> Option<Self> {
        let (width, height) = (width / grid.cols as u16, height / grid.rows as u16);
        // in one row, a list is better than pictures any smaller
        let one_row = grid.rows == 1;
        let sizes: Vec<usize> = if pictures {
            let least = if one_row {
                sprites::HEIGHT
            } else {
                PICTURE_MIN
            };
            (least..=PICTURE_MAX).rev().step_by(2).collect()
        } else {
            let mut sizes = sprites::SIZES.to_vec();
            sizes.retain(|px| !one_row || *px >= sprites::HEIGHT);
            sizes
        };
        // an empty line under the picture, if there is a size that leaves it
        [1, 0].into_iter().find_map(|gap| {
            sizes.iter().find_map(|&sprite| {
                let w = sprites::max_width(sprite) as u16 + 4;
                let h = 2 + sprite as u16 / 2 + gap + TEXT_H;
                (w <= width && h <= height).then(|| Self {
                    sprite,
                    width: w.max(width.min(TEXT_W)),
                    height: h,
                    grid,
                    margin: 0,
                })
            })
        })
    }

    /// Where the tile in this `slot` of the page goes.
    pub fn place(&self, area: Rect, slot: usize) -> Rect {
        let (col, row) = (slot % self.grid.cols, slot / self.grid.cols);
        Rect {
            x: area.x + self.margin + col as u16 * self.width,
            y: area.y + row as u16 * self.height,
            width: self.width,
            height: self.height,
        }
    }
}

/// How the players stand on a page, row by row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Grid {
    pub cols: usize,
    pub rows: usize,
}

impl Default for Grid {
    fn default() -> Self {
        Self { cols: 1, rows: 1 }
    }
}

impl Grid {
    /// Players on a full page.
    pub fn page(&self) -> usize {
        (self.cols * self.rows).max(1)
    }

    /// Where `code` moves the highlight from player `at` of `n`; `None` when it
    /// is not a key that moves. The next page goes on where this one ends.
    pub fn moved(&self, at: usize, n: usize, code: KeyCode) -> Option<usize> {
        let last = n.saturating_sub(1);
        let at = at.min(last);
        let back = |step: usize| if at >= step { at - step } else { at };
        // from above a gap in the last row, to the last player
        let on = |step: usize| match at / step < last / step {
            true => (at + step).min(last),
            false => at,
        };
        // up and down in a single row go to the player beside it
        let row = if self.rows > 1 { self.cols.max(1) } else { 1 };
        Some(match code {
            KeyCode::Left | KeyCode::Char('h') => back(1),
            KeyCode::Right | KeyCode::Char('l') => on(1),
            KeyCode::Up | KeyCode::Char('k') => back(row),
            KeyCode::Down | KeyCode::Char('j') => on(row),
            KeyCode::PageUp => back(self.page()),
            KeyCode::PageDown => on(self.page()),
            _ => return None,
        })
    }
}

/// An arrow at each side that has another page, halfway down the frame `outer`.
pub(super) fn draw_arrows(frame: &mut Frame, outer: Rect, margin: u16, page: usize, pages: usize) {
    let width = margin.max(1);
    // on the frame itself where the tiles leave no room beside them
    let inset = u16::from(margin > 0);
    let height = 3.min(outer.height);
    let cap = Style::default()
        .fg(theme::INK)
        .bg(theme::AMBER)
        .add_modifier(Modifier::BOLD);
    for (shown, arrow, x) in [
        (page > 0, "◄", outer.x + inset),
        (
            page + 1 < pages,
            "►",
            (outer.x + outer.width).saturating_sub(width + inset),
        ),
    ] {
        if !shown {
            continue;
        }
        let area = Rect {
            x,
            y: outer.y + (outer.height - height) / 2,
            width,
            height,
        };
        frame.render_widget(
            Paragraph::new(vec!["".into(), arrow.into()])
                .centered()
                .block(Block::default().style(cap)),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(width: u16, height: u16) -> Rect {
        Rect::new(0, 0, width, height)
    }

    fn grid(cols: usize, rows: usize) -> Grid {
        Grid { cols, rows }
    }

    /// Inside the frame, in the window the app opens.
    const WINDOW: (u16, u16) = (138, 41);

    #[test]
    fn a_fifth_player_starts_a_second_row_and_a_ninth_a_second_page() {
        let window = area(WINDOW.0, WINDOW.1);
        for pictures in [true, false] {
            for n in 1..=20 {
                let tiles = Tiles::fit(window, n, pictures).unwrap();
                let want = if n > 4 { grid(4, 2) } else { grid(n, 1) };
                assert_eq!(tiles.grid, want, "{n} players");
                assert_eq!(tiles.margin > 0, n > 8, "{n}: arrows only past eight");
            }
        }
    }

    #[test]
    fn tiles_never_overlap_or_leave_the_screen() {
        for (width, height) in [
            (138, 41),
            (88, 26),
            (78, 24),
            (110, 36),
            (240, 80),
            (30, 60),
        ] {
            for pictures in [true, false] {
                for n in 1..=12 {
                    let area = Rect::new(1, 2, width, height);
                    let Some(tiles) = Tiles::fit(area, n, pictures) else {
                        panic!("{width}x{height}: no room for {n}");
                    };
                    let right = area.right() - tiles.margin;
                    let placed: Vec<Rect> = (0..tiles.grid.page())
                        .map(|slot| tiles.place(area, slot))
                        .collect();
                    for (i, a) in placed.iter().enumerate() {
                        assert_eq!(a.intersection(area), *a, "{width}x{height} {n}: {a:?}");
                        assert!(a.right() <= right, "{width}x{height} {n}: under the arrow");
                        assert!(placed[..i].iter().all(|b| !a.intersects(*b)));
                    }
                    let sprite = tiles.sprite as u16 / 2;
                    assert!(tiles.height >= 2 + sprite + TEXT_H);
                    assert!(tiles.width >= 2 + sprites::max_width(tiles.sprite) as u16);
                }
            }
        }
    }

    #[test]
    fn tiles_grow_into_spare_room() {
        // too small for any sprite
        assert_eq!(Tiles::fit(area(20, 40), 3, true), None);
        assert_eq!(Tiles::fit(area(100, 20), 3, true), None);
        // one player alone gets the biggest picture that fits
        let alone = |pictures| Tiles::fit(area(155, 50), 1, pictures).unwrap().sprite;
        assert_eq!(alone(true), PICTURE_MAX);
        assert_eq!(alone(false), sprites::ART_HEIGHT);
        // text sprites come in the drawn sizes only
        for height in 24..90 {
            for n in [1, 4, 8] {
                let tiles = Tiles::fit(area(138, height), n, false).unwrap();
                assert!(sprites::SIZES.contains(&tiles.sprite), "{height}");
            }
        }
        // too short for two rows: one, and the rest on the next page
        let short = Tiles::fit(area(138, 26), 6, false).unwrap();
        assert_eq!((short.grid, short.sprite), (grid(4, 1), sprites::HEIGHT));
        assert!(short.margin > 0);
    }

    #[test]
    fn keys_move_by_tile_row_and_page() {
        use KeyCode::*;
        let two = grid(4, 2);
        let go = |at, code| two.moved(at, 11, code).unwrap();
        assert_eq!((go(0, Left), go(0, Right), go(10, Right)), (0, 1, 10));
        // up and down keep the column, and stop at the ends
        assert_eq!((go(1, Up), go(1, Down), go(5, Up)), (1, 5, 1));
        // over the edge of a page
        assert_eq!((go(7, Right), go(8, Left)), (8, 7));
        assert_eq!((go(5, Down), go(9, Up)), (9, 5));
        // above a gap in the last row, down goes to the last player
        assert_eq!((go(7, Down), go(9, Down)), (10, 9));
        assert_eq!((go(2, PageDown), go(6, PageDown)), (10, 10));
        assert_eq!((go(10, PageUp), go(2, PageUp)), (2, 2));
        // a single row: up and down go to the player beside
        assert_eq!(grid(3, 1).moved(1, 3, Down), Some(2));
        assert_eq!(grid(3, 1).moved(1, 3, Up), Some(0));
        // no players, and a highlight past the last
        assert_eq!(two.moved(0, 0, Right), Some(0));
        assert_eq!(two.moved(9, 3, Left), Some(1));
        assert_eq!(two.moved(0, 3, Enter), None);
    }
}
