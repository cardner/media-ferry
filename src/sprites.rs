//! 8-bit player sprites for the Devices screen.
//!
//! Each sprite is a pixel grid; two pixel rows share one terminal cell
//! (`▀` with fg = top pixel, bg = bottom pixel), the same trick as album art.
//! One sprite per model, drawn after reference pixel art:
//!
//! * iPod Classic (black) — light screen over a black click wheel;
//! * NW-A55 (Cinder) — slate body, silver logo strip, side buttons;
//! * NW-WM1A (stock) — black block with gold jacks on wide shoulders;
//! * NW-ZX500 (Android) — tall black body, gold jacks, a row of buttons.
//!
//! Each row of a sprite is one pixel row; `.` is transparent.

use crate::walkman::{KIND_ANDROID, KIND_IPOD, KIND_STOCK};

pub type Rgb = (u8, u8, u8);

/// Pixel rows in every sprite (even: `HEIGHT / 2` terminal rows).
pub const HEIGHT: usize = 32;
/// Widest sprite, for laying out cards.
pub const MAX_WIDTH: usize = 22;

pub struct Sprite {
    pub rows: &'static [&'static str; HEIGHT],
    pub palette: &'static [(char, Rgb)],
}

impl Sprite {
    pub fn width(&self) -> usize {
        self.rows[0].chars().count()
    }

    fn colour(&self, key: char) -> Option<Rgb> {
        self.palette.iter().find(|(k, _)| *k == key).map(|(_, c)| *c)
    }
}

const IPOD: [&str; HEIGHT] = [
    ".ooooooooooooooooo.",
    "ohhhhhhhhhhhhhhhhro",
    "ohbkkkkkkkkkkkkkbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkssssssssssskbro",
    "ohbkSSSSSSSSSSSkbro",
    "ohbkkkkkkkkkkkkkbro",
    "ohbbbbbbbbbbbbbbbro",
    "ohbbbbbbbbbbbbbbbro",
    "ohbbbbbWWWWWbbbbbro",
    "ohbbbbWWWmWWWbbbbro",
    "ohbbbWWWWWWWWWbbbro",
    "ohbbbWWWCCCWWWbbbro",
    "ohbbWWWCcccCWWWbbro",
    "ohbbWmWCcccCWmWbbro",
    "ohbbWWWCcccCWWWbbro",
    "ohbbbWWWCCCWWWbbbro",
    "ohbbbWWWWWWWWWbbbro",
    "ohbbbbWWWmWWWbbbbro",
    "ohbbbbbWWWWWbbbbbro",
    "ohbbbbbbbbbbbbbbbro",
    "ohbbbbbbbbbbbbbbbro",
    "ohbbbbbbbbbbbbbbbro",
    "odddddddddddddddddo",
    ".ooooooooooooooooo.",
];

const NW_A55: [&str; HEIGHT] = [
    ".RRRRRRRRRRRRRRRD.",
    "RBBBBBnnnnnBBBBBD.",
    "RBBBBBBBBBBBBBBBD.",
    "RBgggggggggggggBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBD.",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBDk",
    "RBgsssssssssssgBD.",
    "RBgggggggggggggBD.",
    "RBgggggggggwgwgBD.",
    "RBggggggggggwwgBD.",
    "RBgggggggggggggBD.",
    "RBBBBBBBBBBBBBBBD.",
    "RBBBBBBBBBBBBBBBD.",
    ".DDDDDDDDDDDDDDDD.",
];

const NW_WM1A: [&str; HEIGHT] = [
    "..GGGGTTTTTTTTTTGGGG..",
    ".GGHHGGTTTTTTTTGGHHGG.",
    ".EGGGGEEEEEEEEEEGGGGE.",
    "EEEFFFFFFFFFFFFFFFFEEE",
    "EEEFggggggggggggggFEEE",
    "EEEFgggnnnnnnnngggFEEE",
    "EEEFggggggggggggggFEEE",
    "EEEFgssssssssssssgFEEE",
    ".EEFgssssssssssssgFEE.",
    "..EFgssssssssssssgFE..",
    ".kEFgssssssssssssgFE..",
    ".kEFgssssssssssssgFE..",
    ".kEFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFgssssssssssssgFE..",
    "..EFggggggggggggggFE..",
    "..EFggggggggggwgwwFE..",
    "..EFggggggggggwwgwFE..",
    "..EFggggggggggggggFE..",
    "..EFFFFFFFFFFFFFFFFE..",
    "...EEEEEEEEEEEEEEEE...",
];

const NW_ZX500: [&str; HEIGHT] = [
    ".GGGEEEEEEEGGG..",
    "EFFFFFFFFFFFFFE.",
    "EFgggggggggggFE.",
    "EFggnnnnnnnggFE.",
    "EFgggggggggggFEk",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFEk",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgsssssssssgFE.",
    "EFgggggggggggFEk",
    "EFgggggggggggFE.",
    "EFgggggggggggFE.",
    "EFgggggggggggFE.",
    "EFggggggglglgFE.",
    "EFggggggggllgFE.",
    "EFgggggggggggFE.",
    "EFgggggggggggFE.",
    "EFFFFFFFFFFFFFE.",
    ".EEEEEEEEEEEEE..",
];

/// `o` outline, `h`/`r` lit and shaded rims, `b` body, `d` bottom edge,
/// `k` screen bezel, `s`/`S` screen, `W` wheel, `m` wheel labels,
/// `C`/`c` centre button rim and face.
const IPOD_PALETTE: &[(char, Rgb)] = &[
    ('o', (34, 35, 37)),
    ('h', (118, 119, 120)),
    ('r', (58, 59, 61)),
    ('b', (82, 83, 85)),
    ('d', (60, 61, 63)),
    ('k', (40, 41, 43)),
    ('s', (217, 219, 207)),
    ('S', (186, 188, 178)),
    ('W', (30, 31, 33)),
    ('m', (200, 200, 200)),
    ('C', (52, 53, 55)),
    ('c', (76, 77, 79)),
];

/// `R`/`D` lit and shaded rims, `B` body, `n` logo strip, `g` glass,
/// `s` screen, `w` orange mark, `k` side buttons.
const A55_PALETTE: &[(char, Rgb)] = &[
    ('R', (125, 136, 146)),
    ('B', (74, 83, 93)),
    ('D', (50, 56, 64)),
    ('n', (192, 198, 202)),
    ('g', (16, 16, 18)),
    ('s', (38, 39, 42)),
    ('w', (240, 160, 40)),
    ('k', (92, 102, 112)),
];

/// `G` gold jacks, `H` jack holes, `T` top face, `E` edge, `F` frame,
/// `g` glass, `n` logo strip, `s` screen, `w` orange mark, `k` side button.
const WM1A_PALETTE: &[(char, Rgb)] = &[
    ('G', (200, 154, 58)),
    ('H', (14, 14, 14)),
    ('T', (100, 100, 100)),
    ('E', (78, 78, 80)),
    ('F', (30, 30, 30)),
    ('g', (16, 16, 17)),
    ('n', (225, 225, 225)),
    ('s', (40, 40, 42)),
    ('w', (236, 150, 30)),
    ('k', (88, 88, 90)),
];

/// `G` gold jacks, `E` edge, `F` frame, `g` glass, `n` logo strip,
/// `s` screen, `l` grey mark, `k` side buttons.
const ZX500_PALETTE: &[(char, Rgb)] = &[
    ('G', (204, 152, 50)),
    ('E', (72, 72, 74)),
    ('F', (26, 26, 27)),
    ('g', (14, 14, 15)),
    ('n', (205, 205, 205)),
    ('s', (32, 32, 34)),
    ('l', (120, 120, 122)),
    ('k', (84, 84, 86)),
];

pub static IPOD_SPRITE: Sprite = Sprite { rows: &IPOD, palette: IPOD_PALETTE };
pub static A55_SPRITE: Sprite = Sprite { rows: &NW_A55, palette: A55_PALETTE };
pub static WM1A_SPRITE: Sprite = Sprite { rows: &NW_WM1A, palette: WM1A_PALETTE };
pub static ZX500_SPRITE: Sprite = Sprite { rows: &NW_ZX500, palette: ZX500_PALETTE };

/// Sprite for a device kind: iPod, stock (WM1A), Android (ZX500), and
/// Cinder (NW-A55) for anything else.
pub fn sprite_for(kind: &str) -> &'static Sprite {
    match kind {
        KIND_IPOD => &IPOD_SPRITE,
        KIND_STOCK => &WM1A_SPRITE,
        KIND_ANDROID => &ZX500_SPRITE,
        _ => &A55_SPRITE,
    }
}

/// Grey and darken a colour for a player that is not plugged in.
fn dim(c: Rgb) -> Rgb {
    let luma = 0.299 * f64::from(c.0) + 0.587 * f64::from(c.1) + 0.114 * f64::from(c.2);
    let v = (luma * 0.5) as u8;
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
        let ch = sprite.rows[y].chars().nth(x)?;
        let rgb = sprite.colour(ch)?;
        Some(if connected { rgb } else { dim(rgb) })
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

    const ALL: [&Sprite; 4] = [&IPOD_SPRITE, &A55_SPRITE, &WM1A_SPRITE, &ZX500_SPRITE];

    #[test]
    fn sprites_are_full_rectangles() {
        for sprite in ALL {
            let w = sprite.width();
            assert!(w <= MAX_WIDTH);
            for (y, row) in sprite.rows.iter().enumerate() {
                assert_eq!(row.chars().count(), w, "row {y}: {row:?}");
            }
        }
        assert_eq!(HEIGHT % 2, 0);
    }

    #[test]
    fn every_pixel_has_a_colour() {
        for sprite in ALL {
            for row in sprite.rows.iter() {
                for ch in row.chars().filter(|c| *c != '.') {
                    assert!(sprite.colour(ch).is_some(), "no colour for {ch:?} in {row:?}");
                }
            }
        }
    }

    #[test]
    fn each_kind_has_its_own_model() {
        let ipod = cells(KIND_IPOD, true);
        let cinder = cells(KIND_CINDER, true);
        let stock = cells(KIND_STOCK, true);
        let android = cells(KIND_ANDROID, true);
        assert_eq!(ipod.1.len(), ipod.0 * HEIGHT / 2);
        let widths = [ipod.0, cinder.0, stock.0, android.0];
        assert_eq!(widths, [19, 18, 22, 16]);
        assert_eq!(kind_label(KIND_STOCK), "WM1A · stock");
    }

    #[test]
    fn unplugged_players_are_grey() {
        for kind in [KIND_IPOD, KIND_CINDER, KIND_STOCK, KIND_ANDROID] {
            for cell in cells(kind, false).1 {
                for rgb in [cell.top, cell.bottom].into_iter().flatten() {
                    assert!(rgb.0 == rgb.1 && rgb.1 == rgb.2, "{rgb:?}");
                }
            }
        }
    }
}
