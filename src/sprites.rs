//! 8-bit player sprites for the Devices screen.
//!
//! Each player has its original artwork in `assets/players/` (embedded in
//! the binary). Terminals that can show pictures get that PNG itself
//! (`png`, drawn by `termimg`). Everywhere else the card shows pixel art
//! drawn by hand after the PNGs, at the sizes cards use (`SIZES`, in pixels,
//! that is half as many terminal rows): shrinking the
//! big pictures that far turns the logos, jacks and buttons into mud. The
//! art is drawn on whole cells, so no cell needs a half-block glyph.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::player::PlayerKind;

/// The player drawn. Not the same as its kind: a Cinder NW-ZX300 looks like
/// the ZX500 (see `picture`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Picture {
    Ipod,
    A55,
    Wm1a,
    Zx500,
    Zune,
    ZuneHd,
}

pub type Rgb = (u8, u8, u8);

/// Medium hand-drawn art, in pixel rows (even: `HEIGHT / 2` terminal rows).
pub const HEIGHT: usize = 32;
/// Widest sprite at `HEIGHT`; taller sprites widen in proportion.
pub const MAX_WIDTH: usize = 22;
/// Large hand-drawn art, in pixel rows.
pub const ART_HEIGHT: usize = 40;
/// The smallest hand-drawn art, for two rows of players in the app's window.
pub const SMALL_HEIGHT: usize = 24;
/// Every height the art is drawn at, the largest first.
pub const SIZES: [usize; 3] = [ART_HEIGHT, HEIGHT, SMALL_HEIGHT];

/// Widest sprite `height` pixels tall.
pub fn max_width(height: usize) -> usize {
    (MAX_WIDTH * height + HEIGHT / 2) / HEIGHT
}

const IPOD_PNG: &[u8] = include_bytes!("../assets/players/ipod.png");
const A55_PNG: &[u8] = include_bytes!("../assets/players/nw-a55.png");
const WM1A_PNG: &[u8] = include_bytes!("../assets/players/nw-wm1a.png");
const ZX500_PNG: &[u8] = include_bytes!("../assets/players/nw-zx500.png");
const ZUNE_PNG: &[u8] = include_bytes!("../assets/players/zune-80.png");
const ZUNE_HD_PNG: &[u8] = include_bytes!("../assets/players/zune-hd.png");

/// A decoded picture cropped to the player; `None` = background.
struct Artwork {
    width: usize,
    height: usize,
    pixels: Vec<Option<Rgb>>,
}

impl Artwork {
    /// Decode a PNG of a player on a white background.
    fn from_png(bytes: &[u8]) -> Artwork {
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
        let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            for x in x0..x1 {
                pixels.push((!background[y * w + x]).then(|| {
                    let (r, g, b, _) = px(x, y);
                    (r, g, b)
                }));
            }
        }
        Artwork {
            width: x1 - x0,
            height: y1 - y0,
            pixels,
        }
    }
}

/// A player picture: `width` × `height` pixels, row-major, `None` = transparent.
pub struct Sprite {
    width: usize,
    height: usize,
    pixels: Vec<Option<Rgb>>,
}

impl Sprite {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixel(&self, x: usize, y: usize) -> Option<Rgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.pixels[y * self.width + x]
    }

    /// Art given one character per terminal cell: each row becomes two
    /// identical pixel rows.
    fn from_art(rows: &[&str], palette: &[(char, Rgb)]) -> Sprite {
        let width = rows[0].chars().count();
        let colour = |ch: char| palette.iter().find(|(k, _)| *k == ch).map(|(_, c)| *c);
        let pixels = rows
            .iter()
            .flat_map(|row| {
                let line: Vec<Option<Rgb>> = row
                    .chars()
                    .map(colour)
                    .chain(std::iter::repeat(None))
                    .take(width)
                    .collect();
                [line.clone(), line]
            })
            .flatten()
            .collect();
        Sprite {
            width,
            height: rows.len() * 2,
            pixels,
        }
    }
}

/// The hand-drawn art for a player: the largest that is at most `height` pixels
/// tall (one of `SIZES`, else the smallest), and its palette.
fn art(picture: Picture, height: usize) -> (&'static [&'static str], &'static [(char, Rgb)]) {
    let pick = |large, medium, small| match height {
        ART_HEIGHT.. => large,
        HEIGHT.. => medium,
        _ => small,
    };
    let (large, medium, small, palette): (&[_], &[_], &[_], _) = match picture {
        Picture::Ipod => (&IPOD_40, &IPOD_32, &IPOD_24, IPOD_PALETTE),
        Picture::Wm1a => (&NW_WM1A_40, &NW_WM1A_32, &NW_WM1A_24, NW_WM1A_PALETTE),
        Picture::Zx500 => (&NW_ZX500_40, &NW_ZX500_32, &NW_ZX500_24, NW_ZX500_PALETTE),
        Picture::Zune => (&ZUNE_40, &ZUNE_32, &ZUNE_24, ZUNE_PALETTE),
        Picture::ZuneHd => (&ZUNE_HD_40, &ZUNE_HD_32, &ZUNE_HD_24, ZUNE_HD_PALETTE),
        Picture::A55 => (&NW_A55_40, &NW_A55_32, &NW_A55_24, NW_A55_PALETTE),
    };
    (pick(large, medium, small), palette)
}

fn artwork(picture: Picture) -> &'static Artwork {
    static ART: OnceLock<[Artwork; 6]> = OnceLock::new();
    let all = ART.get_or_init(|| {
        [
            IPOD_PNG,
            A55_PNG,
            WM1A_PNG,
            ZX500_PNG,
            ZUNE_PNG,
            ZUNE_HD_PNG,
        ]
        .map(Artwork::from_png)
    });
    match picture {
        Picture::Ipod => &all[0],
        Picture::A55 => &all[1],
        Picture::Wm1a => &all[2],
        Picture::Zx500 => &all[3],
        Picture::Zune => &all[4],
        Picture::ZuneHd => &all[5],
    }
}

/// A player's sprite, in the largest art that `height` has room for.
pub fn sprite_for(picture: Picture, height: usize) -> Arc<Sprite> {
    let (rows, palette) = art(picture, height);
    type Cache = Mutex<HashMap<usize, Arc<Sprite>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .entry(rows.as_ptr() as usize)
        .or_insert_with(|| Arc::new(Sprite::from_art(rows, palette)))
        .clone()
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

/// Mute a colour for a player that is not plugged in: most of the colour
/// goes and the tones are squeezed into 36..189, so it reads as "off" but
/// is still the same player (the A55's slate, the WM1A's gold jacks), and a
/// black player's rims stay apart from the terminal's own background.
fn dim(c: Rgb) -> Rgb {
    let grey = luma(c);
    let f = |v: u8| {
        let muted = grey + (f64::from(v) - grey) * 0.4;
        (36.0 + muted * 0.6).round().clamp(0.0, 255.0) as u8
    };
    (f(c.0), f(c.1), f(c.2))
}

/// Width over height of a player's picture, for fitting the PNG to a card.
pub fn aspect(picture: Picture) -> f64 {
    let art = artwork(picture);
    art.width as f64 / art.height as f64
}

/// The player's PNG cropped to the player, background clear, coloured the
/// way the card draws it (lifted blacks, or muted when not plugged in):
/// for terminals that show pictures. Built once per player and state.
pub fn png(picture: Picture, connected: bool) -> Arc<Vec<u8>> {
    type Cache = Mutex<HashMap<(usize, bool), Arc<Vec<u8>>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let art = artwork(picture);
    let key = (art as *const Artwork as usize, connected);
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .entry(key)
        .or_insert_with(|| {
            let mut rgba = Vec::with_capacity(art.pixels.len() * 4);
            for p in &art.pixels {
                match p {
                    Some(c) => {
                        let c = if connected { lift(*c) } else { dim(*c) };
                        rgba.extend([c.0, c.1, c.2, 255]);
                    }
                    None => rgba.extend([0, 0, 0, 0]),
                }
            }
            let mut out = Vec::new();
            use image::ImageEncoder;
            image::codecs::png::PngEncoder::new(&mut out)
                .write_image(
                    &rgba,
                    art.width as u32,
                    art.height as u32,
                    image::ColorType::Rgba8,
                )
                .expect("encoding a PNG in memory");
            Arc::new(out)
        })
        .clone()
}

/// One terminal cell of a sprite: top and bottom pixel, `None` = transparent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub top: Option<Rgb>,
    pub bottom: Option<Rgb>,
}

/// `(width, cells)`: `width` × `height / 2` cells, row-major, for a sprite
/// `height` pixels tall (see `sprite_for`).
pub fn cells(picture: Picture, connected: bool, height: usize) -> (usize, Vec<Cell>) {
    let sprite = sprite_for(picture, height);
    let width = sprite.width();
    let pixel = |x: usize, y: usize| -> Option<Rgb> {
        let rgb = sprite.pixel(x, y)?;
        Some(if connected { lift(rgb) } else { dim(rgb) })
    };
    let mut out = Vec::with_capacity(width * sprite.height() / 2);
    for row in 0..sprite.height() / 2 {
        for x in 0..width {
            out.push(Cell {
                top: pixel(x, row * 2),
                bottom: pixel(x, row * 2 + 1),
            });
        }
    }
    (width, out)
}

// Pixel art drawn by hand after the PNGs in `assets/players/`, for
// terminals that can't show the PNGs themselves. Each character is one
// whole terminal cell (two pixel rows of the same colour), so every cell is
// drawn as a plain coloured space: half-block glyphs leave stripes in
// terminals with extra line spacing. `.` is transparent. Edit freely; the
// tests check the shape.

/// iPod Classic: `o` outline, `h`/`r` lit and shaded rims, `b`/`B` body,
/// `k` screen bezel, `s`/`S` screen, `W` click wheel, `c` centre button,
/// `m` wheel labels.
const IPOD_PALETTE: &[(char, Rgb)] = &[
    ('o', (44, 45, 47)),
    ('h', (132, 132, 134)),
    ('r', (70, 70, 72)),
    ('b', (98, 98, 100)),
    ('B', (108, 108, 110)),
    ('k', (30, 31, 33)),
    ('s', (219, 220, 210)),
    ('S', (190, 192, 182)),
    ('W', (34, 35, 36)),
    ('c', (70, 71, 73)),
    ('C', (96, 97, 99)),
    ('m', (228, 228, 228)),
];
const IPOD_40: [&str; ART_HEIGHT / 2] = [
    "bhhhhhhhhhhhhhhhhhhhhhhb",
    "ohkkkkkkkkkkkkkkkkkkkkro",
    "ohksssssssssssssssssskro",
    "ohksssssssssssssssssskro",
    "ohksssssssssssssssssskro",
    "ohksssssssssssssssssskro",
    "ohksssssssssssssssssskro",
    "ohksssssssssssssssssskro",
    "ohkSSSSSSSSSSSSSSSSSSkro",
    "ohkkkkkkkkkkkkkkkkkkkkro",
    "ohbbbbbbbbbbbbbbbbbbbbro",
    "ohbbbbbbWmmmmWWWbbbbbbro",
    "ohbbbbWWWWWWWWWWWWbbbbro",
    "ohbbbWWWWWccccWWWWWbbbro",
    "ohbbWmmWWccccccWmmWWbbro",
    "ohbbbWWWWWccccWWWWWbbbro",
    "ohbbbbWWWWWWWWWWWWbbbbro",
    "ohbbbbbbWWWmmWWWbbbbbbro",
    "ohBBBBBBBBBBBBBBBBBBBBro",
    "brrrrrrrrrrrrrrrrrrrrrrb",
];
const IPOD_32: [&str; HEIGHT / 2] = [
    "bhhhhhhhhhhhhhhhhhb",
    "ohkkkkkkkkkkkkkkkro",
    "ohkssssssssssssskro",
    "ohkssssssssssssskro",
    "ohkssssssssssssskro",
    "ohkssssssssssssskro",
    "ohkSSSSSSSSSSSSSkro",
    "ohkkkkkkkkkkkkkkkro",
    "ohbbbbbbbbbbbbbbbro",
    "ohbbbbWWmmmWWbbbbro",
    "ohbbWWWWWWWWWWWbbro",
    "ohbWmWWWcccWWmWWbro",
    "ohbbWWWWWWWWWWWbbro",
    "ohbbbbWWWmWWWbbbbro",
    "ohBBBBBBBBBBBBBBBro",
    "brrrrrrrrrrrrrrrrrb",
];
const IPOD_24: [&str; SMALL_HEIGHT / 2] = [
    "bhhhhhhhhhhhhb",
    "ohkkkkkkkkkkro",
    "ohksssssssskro",
    "ohksssssssskro",
    "ohkSSSSSSSSkro",
    "ohkkkkkkkkkkro",
    "ohbbbbbbbbbbro",
    "ohbbWWmmWWbbro",
    "ohbWmWccWmWbro",
    "ohbbWWmmWWbbro",
    "ohBBBBBBBBBBro",
    "brrrrrrrrrrrrb",
];

/// Zune 80 (second generation): `o` outline, `h`/`r` lit and shaded rims,
/// `b` glossy black body, `k` bezel, `g` glass, `m`/`d` the picked and
/// other menu words, `P`/`p`/`q` the Zune pad, `n` back and play buttons.
const ZUNE_PALETTE: &[(char, Rgb)] = &[
    ('o', (12, 12, 13)),
    ('h', (92, 94, 100)),
    ('r', (46, 47, 51)),
    ('b', (26, 26, 28)),
    ('k', (8, 8, 9)),
    ('g', (16, 17, 20)),
    ('m', (236, 236, 240)),
    ('d', (110, 112, 118)),
    ('P', (120, 122, 128)),
    ('p', (52, 54, 58)),
    ('q', (66, 68, 74)),
    ('n', (150, 152, 158)),
    ('e', (10, 10, 11)),
];
const ZUNE_40: [&str; ART_HEIGHT / 2] = [
    ".hhhhhhhhhhhhhhhhhhhhh.",
    "ohkkkkkkkkkkkkkkkkkkkro",
    "ohkgggggggggggggggggkro",
    "ohkgmmmmmmmmggggggggkro",
    "ohkgggggggggggggggggkro",
    "ohkgddddddggggggggggkro",
    "ohkgggggggggggggggggkro",
    "ohkgddddddddggggggggkro",
    "ohkgggggggggggggggggkro",
    "ohkgdddddgggggggggggkro",
    "ohkgggggggggggggggggkro",
    "ohkgdddddddgggggggggkro",
    "ohkgggggggggggggggggkro",
    "ohkkkkkkkkkkkkkkkkkkkro",
    "ohbbbbbbbbbbbbbbbbbbbro",
    "ohbbbbbbPPPPPPbbbbbbbro",
    "ohbbbbbPppppppqbbbbbbro",
    "ohbbbbbPppppppqbbbbbbro",
    "ohbnbbbbqqqqqqbbbbbnbro",
    ".rrrrrrrrrrrrrrrrrrrrr.",
];
const ZUNE_32: [&str; HEIGHT / 2] = [
    ".hhhhhhhhhhhhhhhh.",
    "ohkkkkkkkkkkkkkkro",
    "ohkggggggggggggkro",
    "ohkgmmmmmmgggggkro",
    "ohkggggggggggggkro",
    "ohkgddddgggggggkro",
    "ohkggggggggggggkro",
    "ohkgddddddgggggkro",
    "ohkggggggggggggkro",
    "ohkggggggggggggkro",
    "ohkkkkkkkkkkkkkkro",
    "ohbbbbbbbbbbbbbbro",
    "ohbbbbbPPPPbbbbbro",
    "ohbbbbPppppqbbbbro",
    "ohnbbbbqqqqbbbbnro",
    ".rrrrrrrrrrrrrrrr.",
];
const ZUNE_24: [&str; SMALL_HEIGHT / 2] = [
    ".hhhhhhhhhhhh.",
    "ohkkkkkkkkkkro",
    "ohkgmmmmgggkro",
    "ohkggggggggkro",
    "ohkgdddggggkro",
    "ohkggggggggkro",
    "ohkgddddgggkro",
    "ohkkkkkkkkkkro",
    "ohbbbbbbbbbbro",
    "ohbbbPPPPbbbro",
    "ohnbbPppqbbnro",
    ".rrrrrrrrrrrr.",
];

/// Zune HD: `o` outline, `h`/`r` lit and shaded rims, `t` metal band,
/// `b` black glass front, `k` bezel, `g` screen, `m`/`d` the picked and
/// other menu words, `u` home button.
const ZUNE_HD_PALETTE: &[(char, Rgb)] = &[
    ('o', (10, 10, 11)),
    ('h', (150, 150, 156)),
    ('r', (74, 74, 80)),
    ('t', (46, 46, 50)),
    ('b', (18, 18, 20)),
    ('k', (6, 6, 7)),
    ('g', (12, 12, 14)),
    ('m', (240, 240, 244)),
    ('d', (104, 106, 112)),
    ('u', (120, 122, 128)),
    ('P', (110, 110, 116)),
];
const ZUNE_HD_40: [&str; ART_HEIGHT / 2] = [
    ".hhhhhhhhhhhhhhhhhhh.",
    "ohtbbbbbtttttbbbbbtro",
    "ohtkkkkkkkkkkkkkkktro",
    "ohtgmmmmmmmmggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgddddddggggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgddddddddggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgdddddgggggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgdddddddgggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgddddddggggggggtro",
    "ohtgggggggggggggggtro",
    "ohtgggggggggggggggtro",
    "ohtkkkkkkkkkkkkkkktro",
    "ohtbbbbbbbbbbbbbbbtro",
    "ohtbbbbbbuuubbbbbbtro",
    ".rrrrrrrrrrrrrrrrrrr.",
];
const ZUNE_HD_32: [&str; HEIGHT / 2] = [
    ".hhhhhhhhhhhhhhh.",
    "ohtbbbtttttbbbtro",
    "ohtkkkkkkkkkkktro",
    "ohtgmmmmmmggggtro",
    "ohtgggggggggggtro",
    "ohtgddddggggggtro",
    "ohtgggggggggggtro",
    "ohtgddddddggggtro",
    "ohtgggggggggggtro",
    "ohtgdddgggggggtro",
    "ohtgggggggggggtro",
    "ohtgdddddgggggtro",
    "ohtgggggggggggtro",
    "ohtkkkkkkkkkkktro",
    "ohtbbbbuuubbbbtro",
    ".rrrrrrrrrrrrrrr.",
];
const ZUNE_HD_24: [&str; SMALL_HEIGHT / 2] = [
    ".hhhhhhhhhhh.",
    "ohtbbtttbbtro",
    "ohtgmmmmggtro",
    "ohtgggggggtro",
    "ohtgdddgggtro",
    "ohtgggggggtro",
    "ohtgddddggtro",
    "ohtgggggggtro",
    "ohtgdddgggtro",
    "ohtgggggggtro",
    "ohtbbbubbbtro",
    ".rrrrrrrrrrr.",
];

/// NW-A55: `o` outline, `R`/`D`/`L` rims, `B` slate body, `n` SONY,
/// `g` glass, `s` screen, `w` orange Walkman mark, `k`/`K` side buttons.
const NW_A55_PALETTE: &[(char, Rgb)] = &[
    ('o', (40, 48, 58)),
    ('R', (150, 162, 174)),
    ('D', (84, 94, 108)),
    ('L', (132, 144, 156)),
    ('B', (104, 115, 128)),
    ('n', (214, 219, 224)),
    ('g', (16, 17, 20)),
    ('s', (38, 39, 43)),
    ('w', (240, 160, 40)),
    ('k', (80, 92, 108)),
    ('K', (70, 96, 180)),
];
const NW_A55_40: [&str; ART_HEIGHT / 2] = [
    "BRRRRRRRRRRRRRRRRRRRRB.",
    "oRBBBBBnnnnnnnBBBBBBDok",
    "oRBBBBBBBBBBBBBBBBBBDo.",
    "oRBggggggggggggggggBDok",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDo.",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDo.",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDok",
    "oRgssssssssssssssssgDo.",
    "oRgssssssssssssssssgDo.",
    "oRgssssssssssssssssgDoK",
    "oRgssssssssssssssssgDo.",
    "oRggggggggggggggggggDo.",
    "oRgggggggggggggwwwwgDo.",
    "oRBggggggggggggggggBDo.",
    "BLLLLLLLLLLLLLLLLLLLLB.",
];
const NW_A55_32: [&str; HEIGHT / 2] = [
    "BRRRRRRRRRRRRRRRB.",
    "oRBBBnnnnnnnBBBDok",
    "oRBgggggggggggBDo.",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDo.",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDok",
    "oRgsssssssssssgDo.",
    "oRgsssssssssssgDoK",
    "oRgggggggggggggDo.",
    "oRggggggggwwwwgDo.",
    "oRBgggggggggggBDo.",
    "BLLLLLLLLLLLLLLLB.",
];
const NW_A55_24: [&str; SMALL_HEIGHT / 2] = [
    "BRRRRRRRRRRRB.",
    "oRBBnnnnnBBDok",
    "oRgggggggggDo.",
    "oRgsssssssgDok",
    "oRgsssssssgDok",
    "oRgsssssssgDo.",
    "oRgsssssssgDok",
    "oRgsssssssgDo.",
    "oRgsssssssgDoK",
    "oRgggggggggDo.",
    "oRgggggwwwgDo.",
    "BLLLLLLLLLLLB.",
];

/// NW-WM1A: `O` outline, `E` body, `T` top face, `F` light frame line,
/// `G`/`H` gold jacks and their holes, `g` glass, `n` SONY, `s` screen,
/// `w` Walkman mark, `k` side button.
const NW_WM1A_PALETTE: &[(char, Rgb)] = &[
    ('O', (16, 16, 16)),
    ('E', (66, 66, 68)),
    ('T', (104, 104, 104)),
    ('F', (136, 136, 136)),
    ('g', (17, 17, 18)),
    ('n', (226, 226, 226)),
    ('s', (40, 40, 42)),
    ('w', (236, 160, 40)),
    ('G', (214, 168, 72)),
    ('H', (12, 12, 12)),
    ('k', (86, 86, 88)),
];
const NW_WM1A_40: [&str; ART_HEIGHT / 2] = [
    "..GGHHGG...........GGHHGG..",
    "OTTTTTTTTTTTTTTTTTTTTTTTTTO",
    "OEEEFFFFFFFFFFFFFFFFFFFEEEO",
    "OEEEFgggggggggggggggggFEEEO",
    "OEEEFggggnnnnnnnnnggggFEEEO",
    "OEEEFgggggggggggggggggFEEEO",
    ".OEEFgsssssssssssssssgFEEO.",
    ".OEEFgsssssssssssssssgFEEO.",
    "..OEFgsssssssssssssssgFEO..",
    ".kOEFgsssssssssssssssgFEO..",
    ".kOEFgsssssssssssssssgFEO..",
    ".kOEFgsssssssssssssssgFEO..",
    "..OEFgsssssssssssssssgFEO..",
    "..OEFgsssssssssssssssgFEO..",
    "..OEFgsssssssssssssssgFEO..",
    "..OEFgsssssssssssssssgFEO..",
    "..OEFgggggggggggggggggFEO..",
    "..OEFggggggggggggwwwwgFEO..",
    "..OEFFFFFFFFFFFFFFFFFFFEO..",
    "..OOOOOOOOOOOOOOOOOOOOOOO..",
];
const NW_WM1A_32: [&str; HEIGHT / 2] = [
    ".GGHGG..........GGHGG.",
    "OTTTTTTTTTTTTTTTTTTTTO",
    "OEEFFFFFFFFFFFFFFFFEEO",
    "OEEFggnnnnnnnnggggFEEO",
    "OEEFggggggggggggggFEEO",
    ".OEFgssssssssssssgFEO.",
    ".OEFgssssssssssssgFEO.",
    "..OFgssssssssssssgFO..",
    ".kOFgssssssssssssgFO..",
    ".kOFgssssssssssssgFO..",
    ".kOFgssssssssssssgFO..",
    "..OFgssssssssssssgFO..",
    "..OFggggggggggggggFO..",
    "..OFgggggggggwwwwgFO..",
    "..OFFFFFFFFFFFFFFFFO..",
    "..OOOOOOOOOOOOOOOOOO..",
];
const NW_WM1A_24: [&str; SMALL_HEIGHT / 2] = [
    ".GHG.........GHG.",
    "OTTTTTTTTTTTTTTTO",
    "OEFggnnnnnngggFEO",
    "OEFgsssssssssgFEO",
    "OEFgsssssssssgFEO",
    ".OFgsssssssssgFO.",
    "kOFgsssssssssgFO.",
    "kOFgsssssssssgFO.",
    ".OFgsssssssssgFO.",
    ".OFgggggggggggFO.",
    ".OFggggggwwwwgFO.",
    ".OOOOOOOOOOOOOOO.",
];

/// NW-ZX500: `O` outline, `E` body, `F` light frame line, `G` gold jacks,
/// `g` glass, `n` SONY, `s` screen, `l` grey Walkman mark, `k` side buttons.
const NW_ZX500_PALETTE: &[(char, Rgb)] = &[
    ('O', (16, 16, 17)),
    ('E', (56, 56, 58)),
    ('F', (104, 104, 106)),
    ('g', (15, 15, 16)),
    ('n', (214, 214, 214)),
    ('s', (36, 36, 38)),
    ('l', (128, 128, 130)),
    ('G', (214, 160, 60)),
    ('k', (74, 74, 76)),
];
const NW_ZX500_40: [&str; ART_HEIGHT / 2] = [
    "..GGGG......GGGG...",
    "EFFFFFFFFFFFFFFFFE.",
    "OFggggggggggggggFOk",
    "OFgggnnnnnnnggggFO.",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFO.",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFO.",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFO.",
    "OFgssssssssssssgFOk",
    "OFgssssssssssssgFO.",
    "OFggggggggggggggFOk",
    "OFgggggggggglgllFO.",
    "OFggggggggggggggFO.",
    "OFFFFFFFFFFFFFFFFO.",
    "EOOOOOOOOOOOOOOOOE.",
];
const NW_ZX500_32: [&str; HEIGHT / 2] = [
    "..GGG....GGG...",
    "EFFFFFFFFFFFFE.",
    "OFggnnnnngggFOk",
    "OFgssssssssgFOk",
    "OFgssssssssgFOk",
    "OFgssssssssgFOk",
    "OFgssssssssgFO.",
    "OFgssssssssgFOk",
    "OFgssssssssgFOk",
    "OFgssssssssgFO.",
    "OFgssssssssgFOk",
    "OFggggggggggFO.",
    "OFgggggglgllFOk",
    "OFggggggggggFO.",
    "OFFFFFFFFFFFFO.",
    "EOOOOOOOOOOOOE.",
];
const NW_ZX500_24: [&str; SMALL_HEIGHT / 2] = [
    ".GG....GG...",
    "EFFFFFFFFFE.",
    "OFgnnnnggFOk",
    "OFgsssssgFOk",
    "OFgsssssgFOk",
    "OFgsssssgFO.",
    "OFgsssssgFOk",
    "OFgsssssgFOk",
    "OFgsssssgFO.",
    "OFggglgllFO.",
    "OFFFFFFFFFO.",
    "EOOOOOOOOOE.",
];

/// Which picture a player gets: the
/// family its reported model belongs to (any NW-ZX looks like the ZX500,
/// any NW-WM1 like the WM1A, any NW-A like the A55), else its kind's own.
pub fn picture(kind: PlayerKind, model: &str) -> Picture {
    let family = model.trim().to_ascii_uppercase();
    let family = family.strip_prefix("NW-").unwrap_or(&family);
    match kind {
        PlayerKind::Ipod => Picture::Ipod,
        PlayerKind::Zune if family.contains("HD") => Picture::ZuneHd,
        PlayerKind::Zune => Picture::Zune,
        _ if family.starts_with("ZX") => Picture::Zx500,
        _ if family.starts_with("WM1") => Picture::Wm1a,
        _ if family.starts_with('A') => Picture::A55,
        PlayerKind::Stock => Picture::Wm1a,
        PlayerKind::Android => Picture::Zx500,
        PlayerKind::Cinder => Picture::A55,
    }
}

/// Model and firmware shown under the sprite: the model the player reported
/// (`NW-ZX300 · Cinder`), or just "Walkman" / "iPod" when it reported none.
pub fn kind_label(kind: PlayerKind, model: &str) -> String {
    device_label(kind, model, "")
}

/// `kind_label` with an iPod's firmware sub-type (`RockWheel`, `RepriseOS`,
/// `stock`, …) in place of the generic "Rockbox"; empty when unknown.
pub fn device_label(kind: PlayerKind, model: &str, ipod_firmware: &str) -> String {
    let firmware = match kind {
        PlayerKind::Zune => {
            return match model.trim() {
                "" | "Zune" => "Zune · classic".into(),
                model => model.to_string(),
            }
        }
        PlayerKind::Ipod if !ipod_firmware.is_empty() => ipod_firmware,
        PlayerKind::Ipod => "Rockbox",
        PlayerKind::Stock => "stock",
        PlayerKind::Android => "Android",
        PlayerKind::Cinder => "Cinder",
    };
    let model = match model.trim() {
        "" if kind == PlayerKind::Ipod => "iPod",
        "" => "Walkman",
        model => model,
    };
    format!("{model} · {firmware}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The iPod and the Walkmans.
    const PLAYERS: [Picture; 4] = [Picture::Ipod, Picture::A55, Picture::Wm1a, Picture::Zx500];

    fn saturation(c: Rgb) -> u8 {
        c.0.max(c.1).max(c.2) - c.0.min(c.1).min(c.2)
    }

    #[test]
    fn hand_drawn_art_comes_in_every_size() {
        for picture in PLAYERS {
            for height in SIZES {
                let (rows, palette) = art(picture, height);
                assert_eq!(rows.len() * 2, height, "{picture:?}");
                let w = rows[0].chars().count();
                assert!(w <= max_width(height), "{picture:?} {height}: {w} wide");
                for (y, row) in rows.iter().enumerate() {
                    assert_eq!(
                        row.chars().count(),
                        w,
                        "{picture:?} {height} row {y}: {row:?}"
                    );
                    for ch in row.chars().filter(|c| *c != '.') {
                        assert!(
                            palette.iter().any(|(k, _)| *k == ch),
                            "{picture:?}: no colour for {ch:?}"
                        );
                    }
                }
                // Stands on the bottom row and has no holes in its middle.
                let s = sprite_for(picture, height);
                assert!(
                    (0..w).any(|x| s.pixel(x, height - 1).is_some()),
                    "{picture:?}"
                );
                assert!(
                    (2..w - 3).all(|x| s.pixel(x, height / 2).is_some()),
                    "{picture:?}: hole"
                );
            }
            // In-between heights get the next smaller art; taller ones the large.
            assert_eq!(sprite_for(picture, 30).height(), SMALL_HEIGHT);
            assert_eq!(sprite_for(picture, 38).height(), HEIGHT);
            assert_eq!(sprite_for(picture, 64).height(), ART_HEIGHT);
            let (cw, cells) = cells(picture, true, ART_HEIGHT);
            assert_eq!(cells.len(), cw * ART_HEIGHT / 2);
        }
        // The WM1A's shoulders make it the widest, the ZX500 the narrowest.
        for height in SIZES {
            let widths: Vec<usize> = PLAYERS
                .iter()
                .map(|k| sprite_for(*k, height).width())
                .collect();
            assert_eq!(widths.iter().max(), Some(&widths[2]));
            assert_eq!(widths.iter().min(), Some(&widths[3]));
        }
        assert_eq!(kind_label(PlayerKind::Stock, ""), "Walkman · stock");
        assert_eq!(
            kind_label(PlayerKind::Cinder, "NW-ZX300"),
            "NW-ZX300 · Cinder"
        );
        assert_eq!(
            kind_label(PlayerKind::Android, "NW-ZX507"),
            "NW-ZX507 · Android"
        );
        assert_eq!(kind_label(PlayerKind::Ipod, ""), "iPod · Rockbox");
        assert_eq!(
            device_label(PlayerKind::Ipod, "", "RockWheel"),
            "iPod · RockWheel"
        );
        assert_eq!(
            device_label(PlayerKind::Cinder, "", "RockWheel"),
            "Walkman · Cinder"
        );
    }

    #[test]
    fn zune_art_comes_in_every_size_and_two_models() {
        for picture in [Picture::Zune, Picture::ZuneHd] {
            for height in SIZES {
                let (rows, palette) = art(picture, height);
                assert_eq!(rows.len() * 2, height, "{picture:?}");
                let w = rows[0].chars().count();
                assert!(w <= max_width(height), "{picture:?} {height}: {w} wide");
                for row in rows {
                    assert_eq!(row.chars().count(), w, "{picture:?} {height}: {row:?}");
                    assert!(
                        row.chars()
                            .all(|c| c == '.' || palette.iter().any(|(k, _)| *k == c)),
                        "{picture:?}: {row:?}"
                    );
                }
            }
            assert!(
                aspect(picture) > 0.4 && aspect(picture) < 0.8,
                "{picture:?}: {}",
                aspect(picture)
            );
        }
        assert_eq!(picture(PlayerKind::Zune, "Zune HD"), Picture::ZuneHd);
        assert_eq!(picture(PlayerKind::Zune, "Zune"), Picture::Zune);
        assert_eq!(picture(PlayerKind::Zune, ""), Picture::Zune);
        assert_eq!(device_label(PlayerKind::Zune, "Zune HD", ""), "Zune HD");
        assert_eq!(device_label(PlayerKind::Zune, "Zune", ""), "Zune · classic");
        assert!(!png(Picture::Zune, true).is_empty());
        // The pictures are the Zunes' own shapes: the Zune 80 is the wider.
        assert!((aspect(Picture::Zune) - 62.0 / 108.0).abs() < 0.01);
        assert!((aspect(Picture::ZuneHd) - 53.0 / 102.0).abs() < 0.01);
        for height in SIZES {
            assert!(
                sprite_for(Picture::Zune, height).width()
                    > sprite_for(Picture::ZuneHd, height).width()
            );
            for picture in [Picture::Zune, Picture::ZuneHd] {
                for connected in [true, false] {
                    assert!(cells(picture, connected, height)
                        .1
                        .iter()
                        .all(|c| c.top == c.bottom));
                }
            }
        }
    }

    #[test]
    fn picture_follows_the_model_family() {
        assert_eq!(
            picture(PlayerKind::Cinder, "NW-ZX300"),
            Picture::Zx500,
            "ZX300 looks like the ZX500"
        );
        assert_eq!(picture(PlayerKind::Stock, "NW-ZX300"), Picture::Zx500);
        assert_eq!(picture(PlayerKind::Cinder, "NW-WM1Z"), Picture::Wm1a);
        assert_eq!(picture(PlayerKind::Android, "NW-A105"), Picture::A55);
        assert_eq!(picture(PlayerKind::Cinder, "NW-A55"), Picture::A55);
        // No model: the kind's own picture.
        assert_eq!(picture(PlayerKind::Cinder, ""), Picture::A55);
        assert_eq!(picture(PlayerKind::Stock, ""), Picture::Wm1a);
        assert_eq!(picture(PlayerKind::Android, ""), Picture::Zx500);
        assert_eq!(picture(PlayerKind::Ipod, "NW-ZX300"), Picture::Ipod);
    }

    /// Every cell is one colour, top and bottom, so the screen never needs a
    /// half-block glyph (they leave stripes with extra line spacing).
    #[test]
    fn art_fills_whole_cells() {
        for picture in PLAYERS {
            for height in SIZES {
                for connected in [true, false] {
                    for cell in cells(picture, connected, height).1 {
                        assert_eq!(cell.top, cell.bottom, "{picture:?} {height}");
                    }
                }
            }
        }
    }

    #[test]
    fn players_keep_their_details() {
        let colour_of = |picture: Picture, ch: char| {
            art(picture, HEIGHT)
                .1
                .iter()
                .find(|(k, _)| *k == ch)
                .map(|(_, c)| *c)
                .unwrap()
        };
        for height in SIZES {
            let has =
                |picture: Picture, ch: char| art(picture, height).0.iter().any(|r| r.contains(ch));
            // iPod: light screen, black wheel with its labels.
            assert!(["s", "W", "m"]
                .iter()
                .all(|c| has(Picture::Ipod, c.chars().next().unwrap())));
            // Walkmans: glass, screen and side buttons; the orange mark on
            // the A55 and WM1A, gold jacks on the WM1A and ZX500.
            for picture in [Picture::A55, Picture::Wm1a, Picture::Zx500] {
                assert!(
                    has(picture, 'g') && has(picture, 's') && has(picture, 'k'),
                    "{picture:?} {height}"
                );
            }
            assert!(has(Picture::A55, 'w') && has(Picture::Wm1a, 'w') && has(Picture::Zx500, 'l'));
            assert!(has(Picture::Wm1a, 'G') && has(Picture::Zx500, 'G'));
        }
        assert!(luma(colour_of(Picture::Ipod, 's')) > 180.0);
        assert!(luma(colour_of(Picture::A55, 'g')) < 40.0);
        assert!(
            saturation(colour_of(Picture::A55, 'w')) > 150,
            "orange mark"
        );
    }

    #[test]
    fn png_is_cropped_with_a_clear_background() {
        for picture in PLAYERS {
            for connected in [true, false] {
                let bytes = png(picture, connected);
                let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
                let ratio = img.width() as f64 / img.height() as f64;
                assert!((ratio - aspect(picture)).abs() < 0.01, "{picture:?}");
                assert_eq!(img.get_pixel(0, 0).0[3], 0, "{picture:?}: corner is clear");
                let mid = img.get_pixel(img.width() / 2, img.height() / 2).0;
                assert_eq!(mid[3], 255, "{picture:?}: middle is solid");
            }
        }
        // Cropped tight: the WM1A is the widest player, the ZX500 the slimmest.
        assert!(aspect(Picture::Wm1a) > aspect(Picture::Ipod));
        assert!(aspect(Picture::Zx500) < aspect(Picture::A55));
        assert!(
            Arc::ptr_eq(&png(Picture::Ipod, true), &png(Picture::Ipod, true)),
            "cached"
        );
    }

    #[test]
    fn unplugged_players_are_muted_but_keep_a_hint_of_colour() {
        for picture in PLAYERS {
            let lit = cells(picture, true, ART_HEIGHT).1;
            let off = cells(picture, false, ART_HEIGHT).1;
            for (a, b) in lit.iter().zip(&off) {
                for (a, b) in [(a.top, b.top), (a.bottom, b.bottom)] {
                    let (Some(a), Some(b)) = (a, b) else { continue };
                    assert!(
                        saturation(b) <= saturation(a) / 2 + 1,
                        "{picture:?}: {a:?} → {b:?}"
                    );
                    assert!(luma(b) <= luma(a).max(60.0), "{picture:?}: {a:?} → {b:?}");
                }
            }
        }
        // The WM1A's gold jacks stay warm.
        let jack = dim((214, 168, 72));
        assert!(jack.0 > jack.2 + 20, "{jack:?}");
    }

    /// Every pixel stands clear of a dark terminal background (about 0..30),
    /// plugged in or not, so a black Walkman keeps its outline.
    #[test]
    fn players_show_on_a_dark_terminal() {
        for picture in PLAYERS {
            for height in SIZES {
                for connected in [true, false] {
                    for cell in cells(picture, connected, height).1 {
                        for rgb in [cell.top, cell.bottom].into_iter().flatten() {
                            assert!(
                                luma(rgb) >= 28.0,
                                "{picture:?} connected={connected}: {rgb:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Greying keeps the tones apart, so glass, screen and rims stay distinct.
    #[test]
    fn greying_keeps_detail() {
        assert_ne!(dim((10, 10, 10)), dim((40, 40, 40)));
        assert_eq!(dim((0, 0, 0)), (36, 36, 36));
    }
}
