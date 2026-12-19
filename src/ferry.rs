//! The ferry that plays while a library is indexed: the app icon's boat, with
//! music notes for smoke, on a loop. A crane at the library port loads crates
//! onto a barge, the ferry tows it to the player port, a second crane unloads
//! it, and the ferry swings round behind the barge to tow it back and fill up
//! again.
//!
//! While likes are applied the same trip carries album covers instead
//! ([`Cargo::Covers`]): the covers of the albums whose tracks are being liked,
//! four to a load, with hearts for smoke, and the player's screen shows the
//! last cover delivered.
//!
//! The scene is drawn on square pixels, two to a terminal cell (`▀`, top
//! pixel as foreground, bottom as background), so 24 pixels are 12 rows. The
//! world is wider than the view; the view follows the boat. Too narrow a view
//! for the barge gets the icon on its own, bobbing.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use image::imageops::FilterType;
use image::RgbaImage;

use crate::sprites::Rgb;

/// Scene height in pixels (`ROWS` terminal rows).
pub const HEIGHT: usize = 24;
pub const ROWS: u16 = (HEIGHT / 2) as u16;
/// The narrowest view that shows the barge in tow (ferry, line and barge).
pub const VOYAGE_WIDTH: u16 = 48;
/// The narrowest view that shows the ferry at all.
pub const MIN_WIDTH: u16 = 32;
/// Views wider than this show no more sea.
pub const MAX_WIDTH: u16 = 72;

// The app's colours (`theme`), as pixels.
const INK: Rgb = (13, 16, 20);
const RULE: Rgb = (38, 44, 52);
const LINE: Rgb = (58, 65, 75);
const SEP: Rgb = (91, 99, 109);
const MUTED: Rgb = (154, 163, 173);
const TEXT: Rgb = (215, 221, 228);
const AMBER: Rgb = (255, 176, 32);
const AMBER_SOFT: Rgb = (255, 207, 115);
const GREEN: Rgb = (74, 222, 128);
const RED: Rgb = (255, 138, 138);
// The player kinds' colours on the Devices screen.
const IPOD: Rgb = (168, 200, 230);
const STOCK: Rgb = (120, 180, 255);
const ANDROID: Rgb = (60, 220, 190);

/// Crate colours, in loading order.
const CRATES: [Rgb; 6] = [IPOD, GREEN, STOCK, AMBER_SOFT, ANDROID, RED];
/// Note colours, puff by puff.
const NOTE_COLOURS: [Rgb; 6] = [AMBER_SOFT, GREEN, IPOD, RED, ANDROID, STOCK];

/// Notes for smoke: eighth, quarter, beamed eighths, sixteenth.
const NOTES: [&[&str]; 4] = [
    &[".X..", ".XX.", ".X.X", ".X..", "XX..", "XX.."],
    &[".X", ".X", ".X", "XX", "XX"],
    &[".XXXX", ".X..X", ".X..X", "XX.XX", "XX.XX"],
    &[".X..", ".XX.", ".XXX", ".X.X", "XX..", "XX.."],
];

/// World width in pixels: library port on the left, player port on the right.
const WORLD: i32 = 200;
/// The barge's left edge when docked under each crane.
const BARGE_LIBRARY: i32 = 30;
const BARGE_PLAYER: i32 = 158;
const CRATE_COUNT: usize = 6;
/// Covers to a load: two rows of two.
const COVER_COUNT: usize = 4;
/// A cover's side in pixels.
pub const COVER: usize = 5;
/// The smoke while likes are applied.
const HEART: [&str; 3] = ["X.X", "XXX", ".X."];

/// An album cover shrunk to `COVER`×`COVER` pixels, row-major.
pub type Cover = [Rgb; COVER * COVER];

/// What the barge carries.
#[derive(Clone, Copy, Debug)]
pub enum Cargo<'a> {
    /// Crates and notes, while indexing.
    Crates,
    /// Album covers and hearts, while likes are applied. With none to show,
    /// plain covers in the crates' colours.
    Covers(&'a [Cover]),
}

impl Cargo<'_> {
    fn count(self) -> usize {
        match self {
            Cargo::Crates => CRATE_COUNT,
            Cargo::Covers(_) => COVER_COUNT,
        }
    }

    /// The `n`th cover carried, counting from the first trip.
    fn cover(self, n: usize) -> Cover {
        match self {
            Cargo::Covers(covers) if !covers.is_empty() => covers[n % covers.len()],
            _ => {
                let c = CRATES[n % CRATES.len()];
                let mut plain = [c; COVER * COVER];
                plain[COVER * (COVER / 2) + COVER / 2] = INK;
                plain
            }
        }
    }
}

/// Shrink a decoded album cover to a `Cover`: the centre square, resampled.
pub fn cover_from(img: &RgbaImage) -> Cover {
    let (w, h) = (img.width(), img.height());
    let side = w.min(h).max(1);
    let square = image::imageops::crop_imm(img, (w - side) / 2, (h - side) / 2, side, side);
    let small = image::imageops::resize(
        &square.to_image(),
        COVER as u32,
        COVER as u32,
        FilterType::Triangle,
    );
    let mut cover = [INK; COVER * COVER];
    for (i, p) in small.pixels().enumerate() {
        cover[i] = (p.0[0], p.0[1], p.0[2]);
    }
    cover
}
/// Where crates come out of the library and go into the player.
const LIBRARY_DOOR: (f64, f64) = (9.0, 13.0);
const PLAYER_DOOR: (f64, f64) = (189.0, 13.0);
/// Stars, in world pixels.
const STARS: [(i32, i32); 17] = [
    (5, 2),
    (17, 5),
    (29, 1),
    (41, 4),
    (55, 2),
    (70, 6),
    (84, 1),
    (97, 3),
    (112, 5),
    (126, 2),
    (139, 6),
    (151, 1),
    (166, 4),
    (181, 2),
    (195, 5),
    (62, 9),
    (133, 9),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The library's crane fills the barge.
    Load,
    /// Towing the full barge to the player.
    Tow,
    /// The player's crane empties it.
    Unload,
    /// Swinging round behind the barge at the player.
    TurnAtPlayer,
    /// Towing the empty barge back.
    Return,
    /// Swinging round behind the barge at the library.
    TurnAtLibrary,
}

const PHASES: [(Phase, u64); 6] = [
    (Phase::Load, 4800),
    (Phase::Tow, 6000),
    (Phase::Unload, 4800),
    (Phase::TurnAtPlayer, 1800),
    (Phase::Return, 6000),
    (Phase::TurnAtLibrary, 1800),
];

/// One trip, there and back, in milliseconds.
pub const LOOP_MS: u64 = 4800 + 6000 + 4800 + 1800 + 6000 + 1800;

/// A crate on the crane's hook.
#[derive(Clone, Copy, Debug)]
struct Lift {
    index: usize,
    /// 0..1 through lift, swing and lower.
    at: f64,
    /// Library to barge (true) or barge to player.
    loading: bool,
}

/// Where everything is at one moment.
#[derive(Clone, Copy, Debug)]
struct State {
    phase: Phase,
    /// The barge's left edge.
    barge: i32,
    /// The ferry's origin: its cabin's left edge facing right.
    ferry: i32,
    /// 1 facing right, -1 facing left.
    dir: i32,
    /// 0 alongside the barge, up to 1 passing behind it.
    behind: f64,
    /// Crates sitting on the barge.
    aboard: usize,
    lift: Option<Lift>,
    /// How far through `phase` (0..1).
    progress: f64,
}

/// Which beat of the trip `ms` falls in, and how far through it (0..1).
pub fn phase_at(ms: u64) -> (Phase, f64) {
    let mut u = ms % LOOP_MS;
    for (phase, len) in PHASES {
        if u < len {
            return (phase, u as f64 / len as f64);
        }
        u -= len;
    }
    (Phase::Load, 0.0)
}

fn ease(s: f64) -> f64 {
    if s < 0.5 {
        2.0 * s * s
    } else {
        1.0 - (-2.0 * s + 2.0).powi(2) / 2.0
    }
}

fn lerp(a: f64, b: f64, u: f64) -> f64 {
    a + (b - a) * u
}

/// Ferry origin facing right, towing a barge at `barge`.
fn ahead_of(barge: i32) -> i32 {
    barge + 18
}

/// Ferry origin facing left, towing a barge at `barge`.
fn behind_of(barge: i32) -> i32 {
    barge - 24
}

#[cfg(test)]
fn state_at(ms: u64) -> State {
    state_with(ms, CRATE_COUNT)
}

/// Where everything is at `ms` with `count` crates (or covers) to a load.
fn state_with(ms: u64, count: usize) -> State {
    let (phase, u) = phase_at(ms);
    let mut s = State {
        phase,
        barge: BARGE_LIBRARY,
        ferry: ahead_of(BARGE_LIBRARY),
        dir: 1,
        behind: 0.0,
        aboard: count,
        lift: None,
        progress: u,
    };
    let crate_at = |u: f64| {
        let k = ((u * count as f64) as usize).min(count - 1);
        (k, u * count as f64 - k as f64)
    };
    let travel = |from: i32, to: i32| lerp(from as f64, to as f64, ease(u)).round() as i32;
    match phase {
        Phase::Load => {
            let (k, at) = crate_at(u);
            s.aboard = k;
            s.lift = Some(Lift {
                index: k,
                at,
                loading: true,
            });
        }
        Phase::Tow => {
            s.barge = travel(BARGE_LIBRARY, BARGE_PLAYER);
            s.ferry = ahead_of(s.barge);
        }
        Phase::Unload => {
            let (k, at) = crate_at(u);
            s.barge = BARGE_PLAYER;
            s.ferry = ahead_of(BARGE_PLAYER);
            s.aboard = count - 1 - k;
            s.lift = Some(Lift {
                index: count - 1 - k,
                at,
                loading: false,
            });
        }
        Phase::TurnAtPlayer => {
            s.barge = BARGE_PLAYER;
            s.aboard = 0;
            s.dir = if u < 0.5 { 1 } else { -1 };
            s.ferry = travel(ahead_of(BARGE_PLAYER), behind_of(BARGE_PLAYER));
            s.behind = (u * std::f64::consts::PI).sin();
        }
        Phase::Return => {
            s.aboard = 0;
            s.dir = -1;
            s.barge = travel(BARGE_PLAYER, BARGE_LIBRARY);
            s.ferry = behind_of(s.barge);
        }
        Phase::TurnAtLibrary => {
            s.aboard = 0;
            s.dir = if u < 0.5 { -1 } else { 1 };
            s.ferry = travel(behind_of(BARGE_LIBRARY), ahead_of(BARGE_LIBRARY));
            s.behind = (u * std::f64::consts::PI).sin();
        }
    }
    s
}

/// A frame of pixels, `width` by `HEIGHT`, with a camera into the world.
pub struct Frame {
    pub width: usize,
    pub pixels: Vec<Rgb>,
    cam: i32,
}

impl Frame {
    fn new(width: usize) -> Frame {
        Frame {
            width,
            pixels: vec![INK; width * HEIGHT],
            cam: 0,
        }
    }

    pub fn pixel(&self, x: usize, y: usize) -> Rgb {
        self.pixels[y * self.width + x]
    }

    /// Fill a rectangle in view pixels, clipped to the frame.
    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        let (x0, y0) = (x.max(0), y.max(0));
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(HEIGHT as i32);
        for yy in y0..y1 {
            for xx in x0..x1 {
                self.pixels[yy as usize * self.width + xx as usize] = c;
            }
        }
    }

    /// Fill a rectangle in world pixels.
    fn world(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        self.fill(x - self.cam, y, w, h, c);
    }

    fn dot(&mut self, x: i32, y: i32, c: Rgb) {
        self.world(x, y, 1, 1, c);
    }
}

/// The icon's ferry, origin at the cabin's left edge and the funnel's top.
/// Facing left mirrors it about its middle, so it covers the same pixels.
fn draw_ferry(f: &mut Frame, ox: i32, oy: i32, dir: i32) {
    let mut part = |rx: i32, ry: i32, w: i32, h: i32, c: Rgb| {
        let x = if dir > 0 {
            ox + rx
        } else {
            ox + 17 - (rx + w - 1)
        };
        f.world(x, oy + ry, w, h, c);
    };
    part(10, 0, 4, 4, AMBER);
    part(10, 1, 4, 1, AMBER_SOFT);
    part(0, 4, 18, 4, AMBER);
    for x in [2, 6, 10, 14] {
        part(x, 5, 2, 2, INK);
    }
    part(-3, 8, 24, 1, AMBER_SOFT);
    part(-3, 9, 24, 1, AMBER);
    part(-2, 10, 22, 1, AMBER);
    part(-1, 11, 20, 1, AMBER);
    part(1, 12, 16, 1, AMBER);
}

/// Notes rising out of the funnel (draw them before the ferry, so they come
/// out from inside it), a new one every `EVERY` ms, drifting astern far
/// enough apart not to overlap, and fading through the grays. Hearts in
/// place of notes while likes are applied.
fn draw_smoke(f: &mut Frame, ox: i32, oy: i32, dir: i32, ms: u64, hearts: bool) {
    const EVERY: i64 = 900;
    const LIFE: i64 = EVERY * 3;
    const DRIFT: f64 = 15.0;
    let t = ms as i64;
    let funnel = if dir > 0 { ox + 10 } else { ox + 4 };
    let first = ((t - LIFE).div_euclid(EVERY) + 1).max(0);
    for k in first..=t.div_euclid(EVERY) {
        let age = (t - k * EVERY) as f64 / LIFE as f64;
        if !(0.0..=1.0).contains(&age) {
            continue;
        }
        let note: &[&str] = if hearts {
            &HEART
        } else {
            NOTES[k as usize % NOTES.len()]
        };
        let h = note.len() as f64;
        let x = (funnel as f64 - dir as f64 * age * DRIFT + (age * 6.0 + k as f64).sin() * 0.6)
            .round() as i32;
        let rise = oy as f64 - h + 3.0;
        let y = (rise - age.sqrt() * rise).round() as i32;
        let c = if age < 0.55 && hearts {
            RED
        } else if age < 0.55 {
            NOTE_COLOURS[k as usize % NOTE_COLOURS.len()]
        } else if age < 0.8 {
            MUTED
        } else {
            SEP
        };
        for (j, row) in note.iter().enumerate() {
            for (i, ch) in row.chars().enumerate() {
                if ch == 'X' {
                    f.dot(x + i as i32, y + j as i32, c);
                }
            }
        }
    }
}

/// Crate `k` (or the `k`th cover) with its top-left at (`x`, `y`).
fn draw_crate(f: &mut Frame, x: i32, y: i32, k: usize, cargo: Cargo) {
    match cargo {
        Cargo::Crates => {
            f.world(x, y, 3, 3, CRATES[k % CRATES.len()]);
            f.dot(x + 1, y + 1, INK);
        }
        Cargo::Covers(_) => draw_cover(f, x, y, &cargo.cover(k), COVER),
    }
}

/// The top `rows` rows of a cover, top-left at (`x`, `y`).
fn draw_cover(f: &mut Frame, x: i32, y: i32, cover: &Cover, rows: usize) {
    for j in 0..rows.min(COVER) {
        for i in 0..COVER {
            f.dot(x + i as i32, y + j as i32, cover[j * COVER + i]);
        }
    }
}

/// Top-left of crate `k`'s place on a barge at (`bx`, `by`): three a row,
/// two rows; covers two a row, two rows, a pixel apart.
fn slot(bx: i32, by: i32, k: usize, cargo: Cargo) -> (i32, i32) {
    match cargo {
        Cargo::Crates => (bx + 1 + (k % 3) as i32 * 4, by - 3 - (k / 3) as i32 * 3),
        Cargo::Covers(_) => (
            bx + 1 + (k % 2) as i32 * (COVER as i32 + 1),
            by - COVER as i32 - (k / 2) as i32 * (COVER as i32 + 1),
        ),
    }
}

/// How wide the thing on the hook is.
fn crate_width(cargo: Cargo) -> i32 {
    match cargo {
        Cargo::Crates => 3,
        Cargo::Covers(_) => COVER as i32,
    }
}

fn draw_sky(f: &mut Frame, ms: u64) {
    for (k, &(x, y)) in STARS.iter().enumerate() {
        let lit = (ms / 300 + k as u64 * 5) % 9 == 0;
        f.dot(x, y, if lit { TEXT } else { SEP });
    }
}

/// Checkered crests as in the icon, rolling, over dark water.
fn draw_sea(f: &mut Frame, ms: u64) {
    let shift = (ms / 250 % 4) as i32;
    for x in 0..f.width as i32 {
        let p = (x + f.cam + shift).rem_euclid(4);
        if p == 1 || p == 2 {
            f.fill(x, 21, 1, 1, AMBER_SOFT);
        } else {
            f.fill(x, 22, 1, 1, AMBER_SOFT);
        }
        if ((x + f.cam) as i64 * 7 + (ms / 400) as i64).rem_euclid(11) == 0 {
            f.fill(x, 23, 1, 1, RULE);
        }
    }
}

/// Quays, the library (shelves of record spines), the player (an iPod), and
/// their cranes. `delivered` lights the player's screen, up to 7 pixels; with
/// covers, the screen shows the last one delivered (`delivered` counts them).
fn draw_ports(f: &mut Frame, delivered: usize, cargo: Cargo) {
    f.world(0, 16, 48, 5, RULE);
    f.world(0, 16, 48, 1, LINE);
    f.world(152, 16, 48, 5, RULE);
    f.world(152, 16, 48, 1, LINE);
    // Library.
    f.world(1, 7, 13, 1, AMBER_SOFT);
    f.world(2, 6, 11, 1, AMBER);
    f.world(3, 5, 9, 1, AMBER);
    f.world(2, 8, 11, 8, LINE);
    for row in 0..2 {
        for col in 0..9 {
            f.world(
                3 + col,
                9 + row * 3,
                1,
                2,
                CRATES[(col + row * 2) as usize % CRATES.len()],
            );
        }
    }
    f.world(6, 14, 3, 2, INK);
    // Its crane.
    f.world(24, 2, 1, 14, LINE);
    f.world(14, 2, 33, 1, MUTED);
    f.world(20, 3, 4, 2, LINE);
    // Player.
    f.world(187, 5, 11, 11, IPOD);
    f.world(189, 6, 7, 4, INK);
    match cargo {
        Cargo::Crates => f.world(189, 9, (delivered % 8).min(7) as i32, 1, AMBER),
        Cargo::Covers(_) if delivered > 0 => {
            draw_cover(f, 190, 6, &cargo.cover(delivered - 1), 4);
        }
        Cargo::Covers(_) => {}
    }
    f.world(191, 11, 3, 3, MUTED);
    f.dot(192, 12, IPOD);
    f.world(190, 14, 5, 2, INK);
    // Its crane.
    f.world(176, 2, 1, 14, LINE);
    f.world(154, 2, 40, 1, MUTED);
    f.world(177, 3, 4, 2, LINE);
}

/// The barge with `aboard` of this trip's load; `first` numbers the trip's
/// first cover.
fn draw_barge(f: &mut Frame, bx: i32, by: i32, aboard: usize, first: usize, cargo: Cargo) {
    f.world(bx, by, 12, 1, MUTED);
    f.world(bx, by + 1, 12, 2, LINE);
    f.world(bx + 1, by + 3, 10, 1, LINE);
    for k in 0..aboard {
        let (x, y) = slot(bx, by, k, cargo);
        draw_crate(f, x, y, first + k, cargo);
    }
}

/// The tow line, sagging, from the barge to the ferry's stern.
fn draw_line(f: &mut Frame, s: &State, by: i32, oy: i32) {
    let (a, b) = if s.dir > 0 {
        ((s.barge + 12, by + 1), (s.ferry - 3, oy + 9))
    } else {
        ((s.barge - 1, by + 1), (s.ferry + 20, oy + 9))
    };
    const STEPS: i32 = 12;
    for i in 0..=STEPS {
        let u = i as f64 / STEPS as f64;
        let x = lerp(a.0 as f64, b.0 as f64, u).round() as i32;
        let y = (lerp(a.1 as f64, b.1 as f64, u) + (u * std::f64::consts::PI).sin()).round() as i32;
        f.dot(x, y, SEP);
    }
}

/// The crate on the hook and the hook's cable: up from where it was, across
/// under the jib, down to where it goes.
fn draw_lift(f: &mut Frame, lift: Lift, bx: i32, by: i32, first: usize, cargo: Cargo) {
    let (sx, sy) = slot(bx, by, lift.index, cargo);
    let place = (sx as f64, sy as f64);
    let (from, to) = if lift.loading {
        (LIBRARY_DOOR, place)
    } else {
        (place, PLAYER_DOOR)
    };
    let at = lift.at;
    let (x, y) = if at < 0.3 {
        (from.0, lerp(from.1, 4.0, at / 0.3))
    } else if at < 0.7 {
        (lerp(from.0, to.0, (at - 0.3) / 0.4), 4.0)
    } else {
        (to.0, lerp(4.0, to.1, (at - 0.7) / 0.3))
    };
    let (x, y) = (x.round() as i32, y.round() as i32);
    let mid = crate_width(cargo) / 2;
    for yy in 3..y {
        f.dot(x + mid, yy, MUTED);
    }
    f.world(x + mid - 1, 3, 3, 1, TEXT);
    draw_crate(f, x, y, first + lift.index, cargo);
}

/// Crates (or covers) delivered so far, trips counted.
fn delivered(ms: u64, s: &State, count: usize) -> usize {
    let trips = (ms / LOOP_MS) as usize * count;
    let this_trip = match s.phase {
        Phase::Load | Phase::Tow => 0,
        Phase::Unload => count - 1 - s.aboard,
        _ => count,
    };
    trips + this_trip
}

fn bob(ms: u64, lag: f64) -> i32 {
    (ms as f64 / 420.0 - lag).sin().round() as i32
}

/// Left edge of a `width` view centred on `left..=right`, kept in the world.
fn centre_on(left: i32, right: i32, width: i32) -> f64 {
    ((left + right) / 2 - width / 2).clamp(0, (WORLD - width).max(0)) as f64
}

/// The camera follows the boat at sea and widens to take in the port, crane
/// and building, while docked and as it leaves or arrives.
fn camera(s: &State, left: i32, right: i32, width: i32) -> i32 {
    let at_sea = centre_on(left, right, width);
    let at_library = centre_on(left.min(0), right, width);
    let at_player = centre_on(left, right.max(WORLD - 1), width);
    let (phase, u) = (s.phase, s.progress);
    // How much of the port to take in: all of it docked, none mid-crossing.
    let docked = match phase {
        Phase::Tow | Phase::Return => 1.0 - (u.min(1.0 - u) / 0.3).min(1.0),
        _ => 1.0,
    };
    let port = if s.barge < (BARGE_LIBRARY + BARGE_PLAYER) / 2 {
        at_library
    } else {
        at_player
    };
    let cam = lerp(at_sea, port, ease(docked)).round() as i32;
    // Never at the cost of the boat: a narrow view keeps the barge and ferry.
    if right - left < width {
        cam.clamp(right - width + 1, left)
    } else {
        cam
    }
}

/// The voyage at `ms`, `width` pixels wide (at least `VOYAGE_WIDTH`).
fn voyage(ms: u64, width: usize, cargo: Cargo) -> Frame {
    let mut f = Frame::new(width);
    let count = cargo.count();
    let s = state_with(ms, count);
    let first = (ms / LOOP_MS) as usize * count;
    let hearts = matches!(cargo, Cargo::Covers(_));
    let by = 17 + bob(ms, 0.9);
    let oy = 8 + bob(ms, 0.0) - (s.behind * 3.0).round() as i32;

    // The barge and the ferry's hull, whichever side it is on.
    let (left, right) = (s.barge.min(s.ferry - 3), (s.barge + 11).max(s.ferry + 20));
    f.cam = camera(&s, left, right, width as i32);

    draw_sky(&mut f, ms);
    draw_ports(&mut f, delivered(ms, &s, count), cargo);
    let passing = s.behind > 0.1;
    if passing {
        draw_smoke(&mut f, s.ferry, oy, s.dir, ms, hearts);
        draw_ferry(&mut f, s.ferry, oy, s.dir);
    }
    draw_barge(&mut f, s.barge, by, s.aboard, first, cargo);
    if !passing {
        draw_smoke(&mut f, s.ferry, oy, s.dir, ms, hearts);
        draw_ferry(&mut f, s.ferry, oy, s.dir);
        draw_line(&mut f, &s, by, oy);
    }
    if let Some(lift) = s.lift {
        draw_lift(&mut f, lift, s.barge, by, first, cargo);
    }
    draw_sea(&mut f, ms);
    f
}

/// The icon on its own, bobbing, for views too narrow for the barge.
fn icon(ms: u64, width: usize, hearts: bool) -> Frame {
    let mut f = Frame::new(width);
    f.cam = 0;
    draw_sky(&mut f, ms);
    let ox = (width as i32 - 24) / 2 + 3;
    let oy = 8 + bob(ms, 0.0);
    draw_smoke(&mut f, ox, oy, 1, ms, hearts);
    draw_ferry(&mut f, ox, oy, 1);
    draw_sea(&mut f, ms);
    f
}

/// The scene at `ms` for a view `width` pixels wide.
pub fn frame(ms: u64, width: u16, cargo: Cargo) -> Frame {
    let width = width.clamp(MIN_WIDTH, MAX_WIDTH);
    if width >= VOYAGE_WIDTH {
        voyage(ms, width as usize, cargo)
    } else {
        icon(ms, width as usize, matches!(cargo, Cargo::Covers(_)))
    }
}

/// Draws the scene `ms` into a trip, centred across its area and on its
/// bottom edge, with more night sky above. Draws nothing in an area narrower
/// than `MIN_WIDTH` or shorter than `ROWS`.
pub struct Ferry<'a> {
    pub ms: u64,
    pub cargo: Cargo<'a>,
}

impl Widget for Ferry<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < MIN_WIDTH || area.height < ROWS {
            return;
        }
        let f = frame(self.ms, area.width, self.cargo);
        let ink = Color::Rgb(INK.0, INK.1, INK.2);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)]
                    .set_char(' ')
                    .set_style(Style::default().bg(ink));
            }
        }
        let ox = area.x + (area.width - f.width as u16) / 2;
        let oy = area.bottom() - ROWS;
        // A few more stars, fixed in the view, twinkling like the others.
        for y in area.y..oy {
            for x in ox..ox + f.width as u16 {
                let h = (x as u64).wrapping_mul(73_856_093) ^ (y as u64).wrapping_mul(19_349_663);
                if h % 23 == 0 {
                    let lit = (self.ms / 300 + h % 9) % 9 == 0;
                    buf[(x, y)].set_char('·').set_fg(if lit {
                        Color::Rgb(TEXT.0, TEXT.1, TEXT.2)
                    } else {
                        Color::Rgb(SEP.0, SEP.1, SEP.2)
                    });
                }
            }
        }
        let rgb = |c: Rgb| Color::Rgb(c.0, c.1, c.2);
        for row in 0..ROWS as usize {
            for x in 0..f.width {
                let (top, bottom) = (f.pixel(x, row * 2), f.pixel(x, row * 2 + 1));
                buf[(ox + x as u16, oy + row as u16)]
                    .set_char('▀')
                    .set_style(Style::default().fg(rgb(top)).bg(rgb(bottom)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;

    fn start(phase: Phase) -> u64 {
        PHASES
            .iter()
            .take_while(|(p, _)| *p != phase)
            .map(|(_, len)| len)
            .sum()
    }

    #[test]
    fn colours_are_the_themes() {
        let rgb = |c: Rgb| Color::Rgb(c.0, c.1, c.2);
        assert_eq!(rgb(INK), theme::INK);
        assert_eq!(rgb(RULE), theme::RULE);
        assert_eq!(rgb(LINE), theme::LINE);
        assert_eq!(rgb(SEP), theme::SEP);
        assert_eq!(rgb(MUTED), theme::MUTED);
        assert_eq!(rgb(TEXT), theme::TEXT);
        assert_eq!(rgb(AMBER), theme::AMBER);
        assert_eq!(rgb(AMBER_SOFT), theme::AMBER_SOFT);
        assert_eq!(rgb(GREEN), theme::GREEN);
        assert_eq!(rgb(RED), theme::RED);
    }

    #[test]
    fn loop_runs_through_every_beat_in_order() {
        assert_eq!(LOOP_MS, PHASES.iter().map(|(_, len)| len).sum::<u64>());
        let order: Vec<Phase> = PHASES.iter().map(|(p, _)| *p).collect();
        for (i, phase) in order.iter().enumerate() {
            assert_eq!(phase_at(start(*phase) + 1).0, *phase, "beat {i}");
        }
        assert_eq!(phase_at(LOOP_MS).0, Phase::Load);
    }

    #[test]
    fn barge_fills_at_the_library_and_empties_at_the_player() {
        let load = start(Phase::Load);
        assert_eq!(state_at(load).aboard, 0);
        assert_eq!(state_at(start(Phase::Tow)).aboard, CRATE_COUNT);
        assert_eq!(state_at(start(Phase::Tow)).barge, BARGE_LIBRARY);
        assert_eq!(state_at(start(Phase::Unload)).barge, BARGE_PLAYER);
        assert_eq!(state_at(start(Phase::Return)).aboard, 0);
        assert_eq!(state_at(LOOP_MS - 1).aboard, 0);
    }

    #[test]
    fn ferry_always_leads_the_barge() {
        for ms in (0..LOOP_MS).step_by(100) {
            let s = state_at(ms);
            if s.behind > 0.0 {
                continue;
            }
            if s.dir > 0 {
                assert!(s.ferry > s.barge, "{ms}: {s:?}");
            } else {
                assert!(s.ferry < s.barge, "{ms}: {s:?}");
            }
        }
    }

    #[test]
    fn swinging_round_ends_where_towing_starts() {
        let turned = state_at(start(Phase::Return) - 1);
        let towing = state_at(start(Phase::Return));
        assert_eq!(turned.dir, towing.dir);
        assert!(
            (turned.ferry - towing.ferry).abs() <= 1,
            "{turned:?} {towing:?}"
        );
        let turned = state_at(LOOP_MS - 1);
        let loading = state_at(LOOP_MS);
        assert_eq!(turned.dir, loading.dir);
        assert!(
            (turned.ferry - loading.ferry).abs() <= 1,
            "{turned:?} {loading:?}"
        );
    }

    #[test]
    fn ferry_is_in_view_all_the_way() {
        for width in [VOYAGE_WIDTH, 60, MAX_WIDTH] {
            for ms in (0..LOOP_MS).step_by(250) {
                let f = frame(ms, width, Cargo::Crates);
                let amber = f.pixels.iter().filter(|&&c| c == AMBER).count();
                // The hull and cabin, give or take the lift crate.
                assert!(amber > 100, "width {width}, {ms} ms: {amber} amber pixels");
            }
        }
    }

    #[test]
    fn narrow_views_get_the_icon() {
        let f = frame(0, 40, Cargo::Crates);
        assert_eq!(f.width, 40);
        // No barge: its deck is the only muted run 12 wide.
        let muted = f.pixels.iter().filter(|&&c| c == MUTED).count();
        assert!(muted < 12, "{muted}");
        assert!(f.pixels.iter().filter(|&&c| c == AMBER).count() > 100);
    }

    fn solid(c: Rgb) -> Cover {
        [c; COVER * COVER]
    }

    #[test]
    fn covers_are_the_centre_square_shrunk() {
        let mut img = RgbaImage::from_pixel(30, 20, image::Rgba([0, 0, 255, 255]));
        for y in 0..20 {
            for x in 5..25 {
                img.put_pixel(x, y, image::Rgba([200, 10, 10, 255]));
            }
        }
        let cover = cover_from(&img);
        assert!(cover.iter().all(|&c| c == (200, 10, 10)), "{cover:?}");
    }

    #[test]
    fn the_barge_carries_covers_while_likes_apply() {
        let (red, blue) = ((250, 0, 0), (0, 0, 250));
        let covers = [solid(red), solid(blue)];
        let cargo = Cargo::Covers(&covers);
        // Mid-crossing: all four covers aboard, two of each.
        let f = frame(start(Phase::Tow) + 3000, MAX_WIDTH, cargo);
        let count = |c: Rgb| f.pixels.iter().filter(|&&p| p == c).count();
        assert_eq!(count(red), 2 * COVER * COVER);
        assert_eq!(count(blue), 2 * COVER * COVER);
        // Indexing still carries crates.
        let f = frame(start(Phase::Tow) + 3000, MAX_WIDTH, Cargo::Crates);
        assert_eq!(f.pixels.iter().filter(|&&p| p == red).count(), 0);
    }

    #[test]
    fn covers_cycle_across_trips_and_the_player_shows_the_last() {
        let covers: Vec<Cover> = (0..6).map(|k| solid((10 * k as u8 + 1, 7, 9))).collect();
        let cargo = Cargo::Covers(&covers);
        assert_eq!(cargo.cover(4), covers[4]);
        assert_eq!(cargo.cover(7), covers[1]);
        // Back at the library after the first trip: four delivered, the
        // fourth on the player's screen.
        let s = state_with(start(Phase::Return) + 10, COVER_COUNT);
        assert_eq!(delivered(start(Phase::Return) + 10, &s, COVER_COUNT), 4);
        let mut f = Frame::new(WORLD as usize);
        draw_ports(&mut f, 4, cargo);
        assert_eq!(f.pixel(190, 6), covers[3][0]);
    }

    #[test]
    fn no_covers_still_fills_the_barge() {
        let f = frame(start(Phase::Tow) + 3000, MAX_WIDTH, Cargo::Covers(&[]));
        let plain = f.pixels.iter().filter(|&&p| p == CRATES[0]).count();
        assert!(plain >= COVER * COVER - 1, "{plain}");
    }

    #[test]
    fn likes_smoke_is_hearts() {
        // Notes and hearts differ in shape, so the frames differ above the ferry.
        let ms = 2000;
        let notes = frame(ms, 40, Cargo::Crates);
        let hearts = frame(ms, 40, Cargo::Covers(&[]));
        assert!(hearts.pixels.contains(&RED));
        assert_ne!(notes.pixels, hearts.pixels);
    }

    #[test]
    fn widget_fills_its_area_with_half_blocks() {
        let area = Rect::new(0, 0, 50, 14);
        let mut buf = Buffer::empty(area);
        Ferry {
            ms: 1234,
            cargo: Cargo::Crates,
        }
        .render(area, &mut buf);
        // The scene sits on the bottom edge; the sky above has no blocks.
        assert_eq!(buf[(25, 13)].symbol(), "▀");
        assert_eq!(buf[(25, 2)].symbol(), "▀");
        assert_ne!(buf[(25, 1)].symbol(), "▀");
        let small = Rect::new(0, 0, 20, 14);
        let mut buf = Buffer::empty(small);
        Ferry {
            ms: 0,
            cargo: Cargo::Crates,
        }
        .render(small, &mut buf);
        assert_eq!(buf[(5, 5)].symbol(), " ");
    }
}
