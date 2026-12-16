//! 8-bit player sprites for the Devices screen.
//!
//! Each sprite is made from the player's original pixel art in
//! `assets/players/` (embedded in the binary): the white background is keyed
//! out from the edges, the player is cropped, and the picture is averaged down
//! to a grid `HEIGHT` pixels tall. Two pixel rows share one terminal cell
//! (`▀` with fg = top pixel, bg = bottom pixel), the same trick as album art,
//! so a pixel is about square. To change a player's look, replace its PNG.

use std::sync::OnceLock;

use crate::walkman::{KIND_ANDROID, KIND_IPOD, KIND_STOCK};

pub type Rgb = (u8, u8, u8);

/// Pixel rows in every sprite (even: `HEIGHT / 2` terminal rows).
pub const HEIGHT: usize = 32;
/// Widest sprite, for laying out cards. A wider picture is scaled to fit.
pub const MAX_WIDTH: usize = 22;

const IPOD_PNG: &[u8] = include_bytes!("../assets/players/ipod.png");
const A55_PNG: &[u8] = include_bytes!("../assets/players/nw-a55.png");
const WM1A_PNG: &[u8] = include_bytes!("../assets/players/nw-wm1a.png");
const ZX500_PNG: &[u8] = include_bytes!("../assets/players/nw-zx500.png");

/// A player picture: `width` × `HEIGHT` pixels, row-major, `None` = transparent.
pub struct Sprite {
    width: usize,
    pixels: Vec<Option<Rgb>>,
}

impl Sprite {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn pixel(&self, x: usize, y: usize) -> Option<Rgb> {
        if x >= self.width || y >= HEIGHT {
            return None;
        }
        self.pixels[y * self.width + x]
    }

    /// Decode a PNG of a player on a white background into a sprite.
    fn from_png(bytes: &[u8]) -> Sprite {
        let img = image::load_from_memory(bytes)
            .expect("embedded player artwork is a valid PNG")
            .to_rgba8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        let px = |x: usize, y: usize| {
            let p = img.get_pixel(x as u32, y as u32).0;
            (p[0], p[1], p[2], p[3])
        };

        // Background: near-white (or clear) pixels joined to the picture's
        // edge. Flooding from the edge keeps light parts inside the player,
        // such as the iPod's screen, which is enclosed by its dark bezel.
        let is_paper = |(r, g, b, a): (u8, u8, u8, u8)| a < 128 || r.min(g).min(b) >= 215;
        let mut background = vec![false; w * h];
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for x in 0..w {
            stack.push((x, 0));
            stack.push((x, h - 1));
        }
        for y in 0..h {
            stack.push((0, y));
            stack.push((w - 1, y));
        }
        while let Some((x, y)) = stack.pop() {
            let i = y * w + x;
            if background[i] || !is_paper(px(x, y)) {
                continue;
            }
            background[i] = true;
            if x > 0 {
                stack.push((x - 1, y));
            }
            if x + 1 < w {
                stack.push((x + 1, y));
            }
            if y > 0 {
                stack.push((x, y - 1));
            }
            if y + 1 < h {
                stack.push((x, y + 1));
            }
        }

        // Crop to the player, ignoring stray specks from lossy compression.
        let solid = |count: usize| count > 3;
        let col_count = |x: usize| (0..h).filter(|&y| !background[y * w + x]).count();
        let row_count = |y: usize| (0..w).filter(|&x| !background[y * w + x]).count();
        let x0 = (0..w).find(|&x| solid(col_count(x))).unwrap_or(0);
        let x1 = (0..w).rev().find(|&x| solid(col_count(x))).unwrap_or(w - 1) + 1;
        let y0 = (0..h).find(|&y| solid(row_count(y))).unwrap_or(0);
        let y1 = (0..h).rev().find(|&y| solid(row_count(y))).unwrap_or(h - 1) + 1;
        let (bw, bh) = (x1 - x0, y1 - y0);

        // Fit in MAX_WIDTH × HEIGHT, keeping the shape; stand it on the bottom.
        let mut tw = ((bw * HEIGHT) as f64 / bh as f64).round() as usize;
        let mut th = HEIGHT;
        if tw > MAX_WIDTH {
            tw = MAX_WIDTH;
            th = ((bh * MAX_WIDTH) as f64 / bw as f64).round() as usize;
        }
        let tw = tw.max(1);
        let top = HEIGHT - th;

        // Average each block of the picture; a block mostly background is
        // transparent.
        let mut pixels = vec![None; tw * HEIGHT];
        for ty in 0..th {
            let sy0 = y0 + ty * bh / th;
            let sy1 = (y0 + (ty + 1) * bh / th).max(sy0 + 1);
            for tx in 0..tw {
                let sx0 = x0 + tx * bw / tw;
                let sx1 = (x0 + (tx + 1) * bw / tw).max(sx0 + 1);
                let mut block: Vec<Rgb> = Vec::new();
                let mut total = 0usize;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        total += 1;
                        if !background[sy * w + sx] {
                            let (r, g, b, _) = px(sx, sy);
                            block.push((r, g, b));
                        }
                    }
                }
                if !block.is_empty() && block.len() * 5 >= total * 2 {
                    pixels[(top + ty) * tw + tx] = Some(block_colour(&block));
                }
            }
        }
        Sprite { width: tw, pixels }
    }
}

fn mean(pixels: &[Rgb]) -> Rgb {
    let n = pixels.len().max(1) as u64;
    let sum = |f: fn(&Rgb) -> u8| pixels.iter().map(|p| u64::from(f(p))).sum::<u64>() / n;
    (sum(|p| p.0) as u8, sum(|p| p.1) as u8, sum(|p| p.2) as u8)
}

fn saturation(c: Rgb) -> u8 {
    c.0.max(c.1).max(c.2) - c.0.min(c.1).min(c.2)
}

/// The colour one sprite pixel stands for. A plain average turns small
/// details (the orange Walkman mark, gold jacks, the SONY letters, wheel
/// labels) into mud, so a detail that covers enough of the block wins:
/// strong colour first, then marks much lighter than their surroundings.
fn block_colour(block: &[Rgb]) -> Rgb {
    let avg = mean(block);
    let coloured: Vec<Rgb> = block.iter().copied().filter(|&c| saturation(c) > 90).collect();
    if coloured.len() * 4 >= block.len() {
        return mean(&coloured);
    }
    let light: Vec<Rgb> = block
        .iter()
        .copied()
        .filter(|&c| luma(c) > luma(avg) + 70.0)
        .collect();
    if light.len() * 4 >= block.len() {
        return mean(&light);
    }
    avg
}

fn sprites() -> &'static [Sprite; 4] {
    static SPRITES: OnceLock<[Sprite; 4]> = OnceLock::new();
    SPRITES.get_or_init(|| {
        [IPOD_PNG, A55_PNG, WM1A_PNG, ZX500_PNG].map(Sprite::from_png)
    })
}

/// Sprite for a device kind: iPod Classic, NW-WM1A (stock), NW-ZX500
/// (Android), and NW-A55 (Cinder) for anything else.
pub fn sprite_for(kind: &str) -> &'static Sprite {
    let all = sprites();
    match kind {
        KIND_IPOD => &all[0],
        KIND_STOCK => &all[2],
        KIND_ANDROID => &all[3],
        _ => &all[1],
    }
}

fn luma(c: Rgb) -> f64 {
    0.299 * f64::from(c.0) + 0.587 * f64::from(c.1) + 0.114 * f64::from(c.2)
}

/// Lift the blacks a little so a black player keeps its outline on a dark
/// terminal; everything else stays as drawn.
fn lift(c: Rgb) -> Rgb {
    let f = |v: u8| (28.0 + f64::from(v) * (227.0 / 255.0)).round() as u8;
    (f(c.0), f(c.1), f(c.2))
}

/// Grey and darken a colour for a player that is not plugged in. The tones
/// are squeezed into 40..168 rather than halved, so a black player's rims and
/// glass stay apart from the terminal's own background.
fn dim(c: Rgb) -> Rgb {
    let v = (40.0 + luma(c) * 0.5).round() as u8;
    (v, v, v)
}

/// One terminal cell of a sprite: top and bottom pixel, `None` = transparent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub top: Option<Rgb>,
    pub bottom: Option<Rgb>,
}

/// `(width, cells)`: `width` × `HEIGHT / 2` cells, row-major.
pub fn cells(kind: &str, connected: bool) -> (usize, Vec<Cell>) {
    let sprite = sprite_for(kind);
    let width = sprite.width();
    let pixel = |x: usize, y: usize| -> Option<Rgb> {
        let rgb = sprite.pixel(x, y)?;
        Some(if connected { lift(rgb) } else { dim(rgb) })
    };
    let mut out = Vec::with_capacity(width * HEIGHT / 2);
    for row in 0..HEIGHT / 2 {
        for x in 0..width {
            out.push(Cell {
                top: pixel(x, row * 2),
                bottom: pixel(x, row * 2 + 1),
            });
        }
    }
    (width, out)
}

/// Model and firmware shown under the sprite.
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        KIND_IPOD => "iPod · Rockbox",
        KIND_STOCK => "WM1A · stock",
        KIND_ANDROID => "ZX500 · Android",
        _ => "NW-A55 · Cinder",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walkman::KIND_CINDER;

    const KINDS: [&str; 4] = [KIND_IPOD, KIND_CINDER, KIND_STOCK, KIND_ANDROID];

    #[test]
    fn each_kind_has_its_own_model_cut_from_its_artwork() {
        let widths: Vec<usize> = KINDS.iter().map(|k| sprite_for(k).width()).collect();
        for (kind, w) in KINDS.iter().zip(&widths) {
            assert!((12..=MAX_WIDTH).contains(w), "{kind}: width {w}");
            let (cw, cells) = cells(kind, true);
            assert_eq!(cells.len(), cw * HEIGHT / 2);
        }
        // The WM1A's shoulders make it the widest, the ZX500 the narrowest.
        assert_eq!(widths.iter().max(), Some(&widths[2]));
        assert_eq!(widths.iter().min(), Some(&widths[3]));
        assert_eq!(kind_label(KIND_STOCK), "WM1A · stock");
    }

    #[test]
    fn background_is_keyed_out_but_the_player_is_whole() {
        for kind in KINDS {
            let s = sprite_for(kind);
            let w = s.width();
            // Cropped to the player: it reaches the bottom row and both sides.
            assert!((0..w).any(|x| s.pixel(x, HEIGHT - 1).is_some()), "{kind}");
            assert!((0..HEIGHT).any(|y| s.pixel(0, y).is_some()), "{kind}");
            assert!((0..HEIGHT).any(|y| s.pixel(w - 1, y).is_some()), "{kind}");
            // No white paper left around it, and no holes in its middle.
            for y in 0..HEIGHT {
                for x in 0..w {
                    if let Some(rgb) = s.pixel(x, y) {
                        assert!(rgb.0.min(rgb.1).min(rgb.2) < 235, "{kind} ({x},{y}) {rgb:?}");
                    }
                }
            }
            let mid = HEIGHT / 2;
            assert!((2..w - 2).all(|x| s.pixel(x, mid).is_some()), "{kind}: hole");
        }
    }

    #[test]
    fn ipod_screen_is_light_and_walkman_glass_is_dark() {
        let ipod = sprite_for(KIND_IPOD);
        let screen = ipod.pixel(ipod.width() / 2, 6).unwrap();
        assert!(luma(screen) > 180.0, "iPod screen {screen:?}");
        let wheel = ipod.pixel(ipod.width() / 2, 22).unwrap();
        assert!(luma(wheel) < 80.0, "iPod wheel {wheel:?}");
        for kind in [KIND_CINDER, KIND_STOCK, KIND_ANDROID] {
            let s = sprite_for(kind);
            let glass = s.pixel(s.width() / 2, HEIGHT / 2).unwrap();
            assert!(luma(glass) < 60.0, "{kind} glass {glass:?}");
        }
    }

    #[test]
    fn unplugged_players_are_grey() {
        for kind in KINDS {
            for cell in cells(kind, false).1 {
                for rgb in [cell.top, cell.bottom].into_iter().flatten() {
                    assert!(rgb.0 == rgb.1 && rgb.1 == rgb.2, "{rgb:?}");
                }
            }
        }
    }

    /// Every pixel stands clear of a dark terminal background (about 0..30),
    /// plugged in or not, so a black Walkman keeps its outline.
    #[test]
    fn players_show_on_a_dark_terminal() {
        for kind in KINDS {
            for connected in [true, false] {
                for cell in cells(kind, connected).1 {
                    for rgb in [cell.top, cell.bottom].into_iter().flatten() {
                        assert!(luma(rgb) >= 28.0, "{kind} connected={connected}: {rgb:?}");
                    }
                }
            }
        }
    }

    /// Greying keeps the tones apart, so glass, screen and rims stay distinct.
    #[test]
    fn greying_keeps_detail() {
        let a = (10, 10, 10);
        let b = (40, 40, 40);
        assert_ne!(dim(a), dim(b));
        assert_eq!(dim((0, 0, 0)), (40, 40, 40));
    }
}
