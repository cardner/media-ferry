//! Night music: the panel for tasks with no album art or ferry of their own
//! (cleanup, ejecting, scrobbles, playlists, the iPod database and the rest).
//!
//! A lighthouse turns its beam over a night sea. Each step of the task lights
//! another star, and the stars join up, constellation style, into musical
//! notes: quarters, eighths, beamed pairs, halves, sixteenths and whole
//! notes, a fresh set per run. With a known total the notes fill with the
//! progress; with none, two stars light per log line and the sky starts over
//! once it is full. When the task is done every note turns amber and they
//! bob one after another.
//!
//! The scenery keeps its own clock, so a stalled task still feels alive: now
//! and then the app's ferry crosses, on the horizon behind the lighthouse,
//! mid-water or close in, either way, trailing smoke; and swells roll in from
//! the horizon to the shore, throwing spray off the lighthouse rock.
//!
//! Drawn on square pixels, two to a terminal cell (`▀`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use crate::sprites::Rgb;

const INK: Rgb = (13, 16, 20);
const LINE: Rgb = (58, 65, 75);
const SEP: Rgb = (91, 99, 109);
const MUTED: Rgb = (154, 163, 173);
const TEXT: Rgb = (215, 221, 228);
const WHITE: Rgb = (255, 255, 255);
const AMBER: Rgb = (255, 176, 32);
const SOFT: Rgb = (255, 207, 115);
const RED: Rgb = (255, 138, 138);
const WATER: [Rgb; 2] = [(20, 27, 36), (16, 21, 28)];
const TROUGH: Rgb = (8, 11, 14);
const DEEP: Rgb = (6, 8, 11);

/// What the scene shows, from the task's progress.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scene {
    /// Milliseconds since the task started: the scenery's clock.
    pub ms: u64,
    pub done: u64,
    /// Zero when the task has no total.
    pub total: u64,
    /// Log lines so far.
    pub steps: u64,
    /// Milliseconds since the last log line.
    pub step_age: u64,
    /// Picks this run's notes.
    pub seed: u64,
}

impl Scene {
    fn finished(&self) -> bool {
        self.total > 0 && self.done >= self.total
    }
}

/// The same hash the design canvas used, so the scenery runs the same way.
fn hash(a: i64, b: i64) -> f64 {
    let v = (a as i32).wrapping_mul(73_856_093) ^ (b as i32).wrapping_mul(19_349_663);
    (v as u32).wrapping_mul(2_654_435_761) as f64 / 4_294_967_296.0
}

fn mix(a: Rgb, b: Rgb, u: f64) -> Rgb {
    let u = u.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| {
        (x as f64 + (y as f64 - x as f64) * u)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn lerp(a: f64, b: f64, u: f64) -> f64 {
    a + (b - a) * u
}

/// A square of `n`×`n` pixels.
pub struct Frame {
    pub n: usize,
    px: Vec<Rgb>,
}

impl Frame {
    fn new(n: usize) -> Self {
        Self {
            n,
            px: vec![INK; n * n],
        }
    }

    pub fn pixel(&self, x: usize, y: usize) -> Rgb {
        self.px[y * self.n + x]
    }

    /// Fill a rectangle; the corner is rounded to the pixel, like a canvas.
    fn s(&mut self, x: f64, y: f64, w: f64, h: f64, c: Rgb) {
        let n = self.n as i64;
        let (x0, y0) = (x.round() as i64, y.round() as i64);
        let (w, h) = (w.round().max(1.0) as i64, h.round().max(1.0) as i64);
        for yy in y0.max(0)..(y0 + h).min(n) {
            for xx in x0.max(0)..(x0 + w).min(n) {
                self.px[(yy * n + xx) as usize] = c;
            }
        }
    }

    fn dot(&mut self, x: f64, y: f64, c: Rgb) {
        self.s(x, y, 1.0, 1.0, c);
    }
}

struct Geo {
    k: f64,
    sea: f64,
    lx: f64,
    ly: f64,
}

fn geo(n: usize) -> Geo {
    let nf = n as f64;
    Geo {
        k: nf / 56.0,
        sea: (nf * 0.74).round(),
        lx: (nf * 0.2).round(),
        ly: (nf * 0.34).round(),
    }
}

fn stars(f: &mut Frame, ms: u64) {
    let n = f.n as f64;
    for i in 0..16i64 {
        let (x, y) = (hash(i, 1), hash(i, 2) * 0.62);
        let twinkle = (ms / 350 + i as u64 * 3) % 11 == 0;
        f.dot(
            x * n,
            y * n,
            mix(if twinkle { TEXT } else { SEP }, INK, 0.4),
        );
    }
}

fn beam(f: &mut Frame, ms: u64, g: &Geo) {
    let n = f.n as f64;
    let a = ms as f64 / 1100.0;
    let (ca, sa) = (a.cos(), a.sin() * 0.35);
    let front = if ca > 0.0 { 1.0 } else { 0.35 };
    let (cut, strength) = (0.985, 0.8 * 0.45);
    for y in 0..g.sea as usize {
        for x in 0..f.n {
            let (dx, dy) = (x as f64 + 0.5 - g.lx, y as f64 + 0.5 - g.ly);
            let r = dx.hypot(dy);
            if r < 2.0 {
                continue;
            }
            let dot = (dx * ca + dy * sa) / (r * ca.hypot(sa));
            if dot > cut {
                let u = front * ((dot - cut) / (1.0 - cut)) * strength * (1.0 - r / (n * 1.2));
                f.dot(x as f64, y as f64, mix(INK, SOFT, u));
            }
        }
    }
}

fn tower(f: &mut Frame, g: &Geo, lamp: Rgb) {
    let k = g.k;
    let tw = (4.0 * k).round().max(2.0);
    let mut y = g.ly + 2.0;
    while y < g.sea {
        let w = tw + ((y - g.ly) / (g.sea - g.ly) * 2.0 * k).round();
        let band = ((y - g.ly) / (3.0 * k).max(2.0)).floor() as i64 % 2;
        f.s(
            g.lx - (w / 2.0).floor(),
            y,
            w,
            1.0,
            if band == 1 { RED } else { TEXT },
        );
        y += 1.0;
    }
    f.s(
        g.lx - (tw / 2.0).ceil() - 1.0,
        g.ly - 1.0,
        tw + 2.0,
        1.0,
        LINE,
    );
    f.s(g.lx - (tw / 2.0).floor(), g.ly, tw, 2.0, lamp);
    f.s(
        g.lx - (tw / 2.0).ceil() - 1.0,
        g.ly + 2.0,
        tw + 2.0,
        1.0,
        LINE,
    );
    f.s(g.lx - 3.0 * k - 2.0, g.sea - 2.0, 7.0 * k + 4.0, 2.0, LINE);
}

// ---- The notes -------------------------------------------------------------

/// A note as a constellation: stars in note units (about 10 tall), lit in
/// order (head, stem, then flags), and the joins between them.
struct Note {
    pts: Vec<(f64, f64)>,
    joins: Vec<(usize, usize)>,
}

impl Note {
    fn width(&self) -> f64 {
        self.pts.iter().map(|p| p.0).fold(0.0, f64::max) + 1.0
    }
    fn height(&self) -> f64 {
        self.pts.iter().map(|p| p.1).fold(0.0, f64::max) + 1.0
    }
    fn top(&self) -> f64 {
        self.pts.iter().map(|p| p.1).fold(0.0, f64::min)
    }
}

const HEAD: [(f64, f64); 4] = [(0.0, 8.6), (1.6, 7.6), (3.0, 8.0), (1.4, 9.8)];
const HEAD_JOINS: [(usize, usize); 4] = [(0, 1), (1, 2), (2, 3), (3, 0)];

fn notes() -> Vec<Note> {
    let with_head = |rest: &[(f64, f64)], joins: &[(usize, usize)]| {
        let mut pts = HEAD.to_vec();
        pts.extend_from_slice(rest);
        let mut j = HEAD_JOINS.to_vec();
        j.extend_from_slice(joins);
        Note { pts, joins: j }
    };
    let mut beamed = with_head(&[(3.0, 4.0), (3.0, 0.0)], &[(2, 4), (4, 5)]);
    beamed
        .pts
        .extend(HEAD.iter().map(|&(x, y)| (x + 6.0, y - 1.0)));
    beamed.pts.extend([(9.0, 3.5), (9.0, -1.0)]);
    beamed
        .joins
        .extend(HEAD_JOINS.iter().map(|&(a, b)| (a + 6, b + 6)));
    beamed.joins.extend([(8, 10), (10, 11), (5, 11)]);
    vec![
        // Quarter: a filled head (a star in the middle), and a stem.
        with_head(
            &[(1.5, 8.7), (3.0, 4.0), (3.0, 0.0)],
            &[(4, 0), (4, 2), (2, 5), (5, 6)],
        ),
        // Eighth: a stem and one flag.
        with_head(
            &[(3.0, 4.0), (3.0, 0.0), (5.0, 2.6), (5.4, 5.0)],
            &[(2, 4), (4, 5), (5, 6), (6, 7)],
        ),
        // Two eighths joined by a beam.
        beamed,
        // Half: a hollow head, and a stem.
        with_head(&[(3.0, 4.0), (3.0, 0.0)], &[(2, 4), (4, 5)]),
        // Sixteenth: a stem and two flags.
        with_head(
            &[
                (3.0, 4.0),
                (3.0, 0.0),
                (5.0, 2.0),
                (5.2, 4.0),
                (3.0, 3.0),
                (5.2, 6.0),
            ],
            &[(2, 4), (4, 5), (5, 6), (6, 7), (4, 8), (8, 9)],
        ),
        // Whole: a wide oval, no stem.
        Note {
            pts: vec![
                (0.0, 1.5),
                (1.5, 0.0),
                (3.5, 0.0),
                (5.0, 1.5),
                (3.5, 3.0),
                (1.5, 3.0),
            ],
            joins: vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0)],
        },
    ]
}

/// A note placed in the sky, in pixels.
struct Placed {
    pts: Vec<(f64, f64)>,
    joins: Vec<(usize, usize)>,
}

/// One run's notes: two rows of them right of the lighthouse, in a jittered
/// grid, in the order they form.
fn score(lap: i64, n: usize, g: &Geo) -> Vec<Placed> {
    let nf = n as f64;
    let big = n >= 40;
    let sc = if big { nf / 56.0 } else { 0.7 };
    let cols = if big { 3 } else { 2 };
    let x0 = (nf * 0.3).round().max(g.lx + 5.0);
    let cw = ((nf - 1.0 - x0) / cols as f64).floor();
    let kinds = notes();
    let mut fit: Vec<usize> = (0..kinds.len())
        .filter(|&t| kinds[t].width() * sc <= cw - 1.0)
        .collect();
    if fit.is_empty() {
        return Vec::new();
    }
    fit.sort_by(|&a, &b| hash(a as i64, lap * 7 + 4).total_cmp(&hash(b as i64, lap * 7 + 4)));
    let mut out = Vec::new();
    for r in 0..2 {
        for c in 0..cols {
            let i = (r * cols + c) as i64;
            let note = &kinds[fit[i as usize % fit.len()]];
            let (w, h) = (note.width() * sc, note.height() * sc);
            let (jx, jy) = if big {
                (
                    (hash(i, lap * 5 + 2) * (cw - w - 1.0).max(1.0)).floor(),
                    (hash(i, lap * 5 + 3) * 5.0).floor() - 1.0,
                )
            } else {
                (0.0, 0.0)
            };
            let top = if big {
                (2.0 + r as f64 * (g.sea - 4.0) * 0.42).round() + jy
            } else if r == 1 {
                g.sea - 2.0 - h.ceil()
            } else {
                1.0
            };
            let ox = x0 + c as f64 * cw + jx;
            let oy = top.max(2.0) - note.top().min(0.0) * sc;
            out.push(Placed {
                pts: note
                    .pts
                    .iter()
                    .map(|&(x, y)| (ox + (x * sc).round(), (oy + y * sc).round()))
                    .collect(),
                joins: note.joins.clone(),
            });
        }
    }
    out.sort_by(|a, b| hash(a.pts[0].0 as i64, lap).total_cmp(&hash(b.pts[0].0 as i64, lap)));
    out
}

/// This run's notes and how many of their stars are lit.
fn sky(s: &Scene, n: usize, g: &Geo) -> (Vec<Placed>, usize) {
    let base = (s.seed % 1000) as i64;
    let count = |p: &[Placed]| p.iter().map(|o| o.pts.len()).sum::<usize>();
    if s.total > 0 {
        let notes = score(base, n, g);
        let t = count(&notes);
        let lit = if s.finished() {
            t
        } else {
            ((s.done as f64 / s.total as f64).clamp(0.0, 1.0) * t as f64).floor() as usize
        };
        return (notes, lit);
    }
    // No total: two stars a line; a full sky holds for three lines, then a
    // new set of notes starts.
    let mut rem = s.steps.saturating_mul(2);
    let mut lap = 0;
    loop {
        let notes = score(base + lap, n, g);
        let t = count(&notes) as u64;
        if t == 0 {
            return (notes, 0);
        }
        if rem < t + 6 || lap > 10_000 {
            return (notes, rem.min(t) as usize);
        }
        rem -= t + 6;
        lap += 1;
    }
}

fn draw_notes(f: &mut Frame, s: &Scene, g: &Geo) {
    let (notes, lit) = sky(s, f.n, g);
    let glow = s.finished();
    let ms = s.ms;
    let mut c = 0;
    for (ni, o) in notes.iter().enumerate() {
        let base = c;
        let on = lit.saturating_sub(base).min(o.pts.len());
        c += o.pts.len();
        if on == 0 {
            continue;
        }
        let hop = if glow && (ms / 220) as usize % notes.len() == ni {
            -1.0
        } else {
            0.0
        };
        for &(a, b) in &o.joins {
            if a >= on || b >= on {
                continue;
            }
            let ((x0, y0), (x1, y1)) = (o.pts[a], o.pts[b]);
            let steps = (x1 - x0).hypot(y1 - y0).ceil().max(1.0) as usize;
            for i in 1..steps {
                if i % 2 == 0 || f.n < 40 || steps <= 3 {
                    let u = i as f64 / steps as f64;
                    let col = if glow { mix(AMBER, INK, 0.3) } else { LINE };
                    f.dot(lerp(x0, x1, u).round(), lerp(y0, y1, u).round() + hop, col);
                }
            }
        }
        for j in 0..on {
            let idx = base + j;
            let (x, y) = (o.pts[j].0, o.pts[j].1 + hop);
            let newest = idx + 1 == lit && !glow;
            let col = if glow {
                AMBER
            } else if newest && (s.step_age < 400 || (ms / 250) % 2 == 1) {
                WHITE
            } else if (ms / 300 + idx as u64 * 7) % 29 == 0 {
                MUTED
            } else {
                TEXT
            };
            f.dot(x, y, col);
            if f.n >= 40 && (newest || glow) {
                for (ox, oy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                    f.dot(x + ox, y + oy, mix(col, INK, 0.6));
                }
            }
        }
    }
}

// ---- The sea ---------------------------------------------------------------

/// Ferry crossings: some of every 10 s, each at one of three distances.
const FERRY_WINDOW: f64 = 10_000.0;
const CROSSING_MS: [f64; 3] = [8200.0, 6600.0, 5200.0];
/// Swells: some of every 4.3 s, each 2.6 s from the horizon to the shore.
const SWELL_WINDOW: f64 = 4300.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Crossing {
    /// 0 → 1 across the view.
    u: f64,
    /// 0 on the horizon (behind the lighthouse), 1 mid-water, 2 close in.
    band: usize,
    /// 1 heading right, -1 left.
    dir: f64,
    i: i64,
}

fn crossing(ms: f64) -> Option<Crossing> {
    let i = (ms / FERRY_WINDOW).floor() as i64;
    if hash(i, 9) > 0.7 {
        return None;
    }
    let band = ((hash(i, 31) * 3.0).floor() as usize).min(2);
    let dur = CROSSING_MS[band];
    let t0 = i as f64 * FERRY_WINDOW + hash(i, 12) * (FERRY_WINDOW - dur - 200.0);
    let u = (ms - t0) / dur;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let dir = if hash(i, 14) < 0.5 { 1.0 } else { -1.0 };
    Some(Crossing { u, band, dir, i })
}

#[derive(Clone, Copy, Debug)]
struct Swell {
    u: f64,
    i: i64,
}

fn swell(ms: f64) -> Option<Swell> {
    let i = (ms / SWELL_WINDOW).floor() as i64;
    if hash(i, 21) > 0.6 {
        return None;
    }
    let t0 = i as f64 * SWELL_WINDOW + hash(i, 22) * 1500.0;
    let u = (ms - t0) / 2600.0;
    (0.0..=1.0).contains(&u).then_some(Swell { u, i })
}

fn swell_row(sea: f64, n: f64, u: f64) -> f64 {
    sea + 1.0 + (n - sea) * u.powf(1.6)
}

fn water(f: &mut Frame, ms: f64, g: &Geo, wave: Option<Swell>) {
    let n = f.n;
    let nf = n as f64;
    let sy = g.sea;
    // The horizon: one solid line with a slow glint drifting along it.
    for x in 0..n {
        let xf = x as f64;
        let gl = (xf * 0.45 - ms / 900.0).sin() + (xf * 0.17 + ms / 1700.0).sin();
        f.dot(xf, sy, if gl > 1.55 { SEP } else { LINE });
    }
    let rows = n as i64 - sy as i64 - 1;
    for r in 1..=rows.max(0) {
        let rf = r as f64;
        let dz = rf / rows as f64;
        let base = mix(WATER[0], WATER[1], dz);
        let lam = 5.0 + dz * 16.0;
        let sp = (0.002 + dz * 0.004) * if r % 2 == 1 { 1.0 } else { -0.7 };
        let rx = g.lx + ((ms / 260.0 + rf * 1.3).sin() * (1.0 + dz * 1.5)).round();
        let reflect = (r + (ms / 180.0).floor() as i64) % 3 != 0;
        for x in 0..n {
            let xf = x as f64;
            let v = (((xf + ms * sp) / lam) * std::f64::consts::TAU + rf * 2.3).sin()
                + 0.35 * (xf * 0.9 + rf + ms / 700.0).sin();
            let mut col = base;
            if v > 1.05 {
                col = mix(base, SEP, 0.18 + dz * 0.22);
            } else if v < -1.1 {
                col = mix(base, TROUGH, 0.5);
            }
            // The lamp's reflection, shimmering under the tower.
            if xf == rx && reflect {
                col = mix(col, AMBER, 0.55 - dz * 0.35);
            }
            f.dot(xf, sy + rf, col);
        }
    }
    let Some(w) = wave else {
        return;
    };
    // A swell: it widens and steepens as it rolls in, its crest breaking in clumps.
    let u = w.u;
    let cy = swell_row(sy, nf, u);
    let cx = nf * (0.25 + hash(w.i, 23) * 0.5);
    let span = nf * (0.25 + 0.75 * u);
    let amp = 0.6 + u * 1.8 * (nf / 56.0).max(1.0);
    for x in 0..n {
        let xf = x as f64;
        let off = (xf + 0.5 - cx).abs() / span;
        if off > 1.0 {
            continue;
        }
        let yy = (cy + (xf * 0.22 + w.i as f64 + ms / 380.0).sin() * amp + off * off * 2.0).round();
        if yy <= sy || yy >= nf {
            continue;
        }
        let fade = 1.0 - off * off;
        let foam = (xf * 0.7 + w.i as f64 * 3.0).sin()
            + hash(x as i64, w.i * 31 + (ms / 140.0).floor() as i64) * 0.7
            > 1.25 - u * 0.9;
        let crest = if foam && fade > 0.3 {
            mix(SEP, TEXT, u * fade)
        } else {
            mix(WATER[0], LINE, 0.35 + 0.5 * fade)
        };
        f.dot(xf, yy, crest);
        if yy - 1.0 > sy {
            f.dot(xf, yy - 1.0, mix(WATER[0], LINE, 0.25 * fade));
        }
        if yy + 1.0 < nf {
            f.dot(xf, yy + 1.0, mix(WATER[1], DEEP, 0.6 * fade));
        }
    }
}

/// The app's ferry, `s` pixels to its 24-unit length, facing `dir`.
fn ferry(f: &mut Frame, x: f64, y: f64, s: f64, dir: f64) {
    let mut p = |rx: f64, ry: f64, w: f64, h: f64, c: Rgb| {
        let px = if dir > 0.0 {
            x + rx * s
        } else {
            x + (17.0 - rx - w + 1.0) * s
        };
        f.s(
            px,
            y + ry * s,
            (w * s).round().max(1.0),
            (h * s).round().max(1.0),
            c,
        );
    };
    p(10.0, 0.0, 4.0, 4.0, AMBER);
    p(10.0, 1.0, 4.0, 1.0, SOFT);
    p(0.0, 4.0, 18.0, 4.0, AMBER);
    if s >= 0.4 {
        for fx in [2.0, 6.0, 10.0, 14.0] {
            p(fx, 5.0, 2.0, 2.0, INK);
        }
    }
    p(-3.0, 8.0, 24.0, 1.0, SOFT);
    p(-3.0, 9.0, 24.0, 1.0, AMBER);
    p(-1.0, 10.0, 20.0, 2.0, AMBER);
}

struct Boat {
    cr: Crossing,
    /// Pixels per ferry unit.
    s: f64,
    /// The waterline.
    by: f64,
}

impl Boat {
    fn length(&self) -> f64 {
        24.0 * self.s
    }
    fn height(&self) -> f64 {
        12.0 * self.s
    }
    /// The left edge at `u` across the view.
    fn x_at(&self, n: f64, u: f64) -> f64 {
        let (from, to) = (-self.length() - 1.0, n + 3.0 * self.s);
        if self.cr.dir > 0.0 {
            lerp(from, to, u)
        } else {
            lerp(to, from, u)
        }
    }
    fn stack(&self) -> f64 {
        if self.cr.dir > 0.0 {
            12.0
        } else {
            5.0
        }
    }
}

/// Smoke: a puff leaves the stack every 220 ms and stays where it was born,
/// so the trail streams out behind the ferry as it rises and fades.
fn smoke(f: &mut Frame, ms: f64, b: &Boat, k: f64) {
    const EVERY: f64 = 220.0;
    const LIFE: f64 = 1200.0;
    let n = f.n as f64;
    let big = b.s >= 0.3;
    let dur = CROSSING_MS[b.cr.band];
    let t0 = ms - b.cr.u * dur;
    let top = b.by - b.height() - 1.0;
    // A wisp right on the stack, so the trail starts there.
    let nx = b.x_at(n, b.cr.u) + b.stack() * b.s - if b.cr.dir > 0.0 { 1.0 } else { 0.0 };
    f.dot(nx, top, TEXT);
    for j in 0..(LIFE / EVERY).ceil() as i64 {
        let tb = (ms / EVERY).floor() * EVERY - j as f64 * EVERY;
        let age = (ms - tb) / LIFE;
        let ub = (tb - t0) / dur;
        if age > 1.0 || ub < 0.0 {
            continue;
        }
        let sx = b.x_at(n, ub) + b.stack() * b.s - b.cr.dir * age * 4.0 * b.s;
        let rise = age * if big { 9.0 } else { 5.0 } * k.max(0.75);
        let sz = ((if big && age > 0.4 { 2.0 } else { 1.0 }) * k.max(0.75))
            .round()
            .max(1.0);
        let wob = ((tb / 170.0).sin() * age * 1.2).round();
        let col = if age < 0.35 {
            MUTED
        } else if age < 0.7 {
            SEP
        } else {
            LINE
        };
        f.s(sx - sz / 2.0 + wob, top - rise - sz / 2.0, sz, sz, col);
    }
}

/// The scene as an `n`×`n` frame.
pub fn frame(n: usize, s: &Scene) -> Frame {
    let mut f = Frame::new(n);
    if n == 0 {
        return f;
    }
    let g = geo(n);
    let (nf, ms) = (n as f64, s.ms as f64);
    stars(&mut f, s.ms);
    beam(&mut f, s.ms, &g);
    draw_notes(&mut f, s, &g);
    let wave = swell(ms);
    water(&mut f, ms, &g, wave);
    // A crossing: on the horizon it passes behind the lighthouse.
    let boat = crossing(ms).map(|cr| {
        let s = [0.22, 0.36, 0.56][cr.band] * g.k.max(0.75);
        let by = [g.sea, g.sea + (nf - g.sea) * 0.45, nf - 1.0][cr.band];
        Boat { cr, s, by }
    });
    let mut near = None;
    if let Some(b) = boat {
        let mut y = b.by - b.height();
        if b.cr.band > 0 {
            y += (ms / 420.0 + b.cr.i as f64).sin().round() * 0.6;
            if let Some(w) = wave {
                if (swell_row(g.sea, nf, w.u) - b.by).abs() < 3.0 {
                    y -= 1.0;
                }
            }
        }
        smoke(&mut f, ms, &b, g.k);
        let x = b.x_at(nf, b.cr.u);
        if b.cr.band == 0 {
            ferry(&mut f, x, y, b.s, b.cr.dir);
        } else {
            near = Some((b, x, y));
        }
    }
    let lamp = if s.step_age < 160 { WHITE } else { AMBER };
    tower(&mut f, &g, lamp);
    // Spray off the rock as a swell sets out.
    if let Some(w) = wave.filter(|w| w.u < 0.3) {
        let h = (w.u / 0.3 * std::f64::consts::PI).sin() * 3.0 * g.k.max(1.0);
        let (rl, rr) = (g.lx - 3.0 * g.k - 3.0, g.lx + 4.0 * g.k + 2.0);
        for (x, d) in [(rl, 0.0), (rl - 1.0, 1.0), (rr, 0.0), (rr + 1.0, 1.0)] {
            f.dot(x, g.sea - 2.0 - h + d, if d > 0.0 { MUTED } else { TEXT });
        }
    }
    if let Some((b, x, y)) = near {
        // The wake.
        for i in 1..6 {
            let fi = i as f64;
            let wx = if b.cr.dir > 0.0 {
                x - 3.0 * b.s - fi * 2.0
            } else {
                x + b.length() - 2.0 * b.s + fi * 2.0
            };
            if (i + (ms / 200.0).floor() as i64) % 2 == 1 {
                f.dot(wx, b.by - (i % 2) as f64, if i < 3 { MUTED } else { SEP });
            }
        }
        ferry(&mut f, x, y, b.s, b.cr.dir);
    }
    f
}

/// The scene as a widget, square and centred in its area.
pub struct NightMusic {
    pub scene: Scene,
}

impl Widget for NightMusic {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let ink = Color::Rgb(INK.0, INK.1, INK.2);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)]
                    .set_char(' ')
                    .set_style(Style::default().bg(ink));
            }
        }
        let n = (area.width as usize).min(area.height as usize * 2) & !1;
        if n < 8 {
            return;
        }
        let f = frame(n, &self.scene);
        let ox = area.x + (area.width - n as u16) / 2;
        let oy = area.y + (area.height - (n / 2) as u16) / 2;
        let rgb = |c: Rgb| Color::Rgb(c.0, c.1, c.2);
        for row in 0..n / 2 {
            for x in 0..n {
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

    /// Pixels drawn as lit or glowing note stars, above the sea and right of
    /// the lighthouse, where only the notes go.
    fn note_stars(f: &Frame) -> usize {
        let g = geo(f.n);
        let x0 = ((f.n as f64 * 0.3).round()).max(g.lx + 5.0) as usize;
        let mut c = 0;
        for y in 0..(g.sea as usize - 8) {
            for x in x0..f.n {
                if matches!(f.pixel(x, y), TEXT | WHITE | AMBER | MUTED) {
                    c += 1;
                }
            }
        }
        c
    }

    fn scene(done: u64, total: u64, steps: u64) -> Scene {
        Scene {
            ms: 9000,
            done,
            total,
            steps,
            step_age: 5000,
            seed: 7,
        }
    }

    #[test]
    fn the_sky_starts_empty() {
        assert_eq!(note_stars(&frame(56, &scene(0, 0, 0))), 0);
        assert_eq!(note_stars(&frame(56, &scene(0, 40, 0))), 0);
    }

    #[test]
    fn stars_light_with_progress() {
        let half = note_stars(&frame(56, &scene(20, 40, 0)));
        let most = note_stars(&frame(56, &scene(36, 40, 0)));
        assert!(half > 10, "{half}");
        assert!(most > half, "{half} {most}");
    }

    #[test]
    fn with_no_total_two_stars_light_a_line_and_the_sky_starts_over() {
        let g = geo(56);
        let (notes, lit) = sky(&scene(0, 0, 5), 56, &g);
        assert_eq!(lit, 10);
        let t: usize = notes.iter().map(|o| o.pts.len()).sum();
        // Past a full sky and the three-line hold, a new run begins.
        let (_, lit) = sky(&scene(0, 0, t as u64 / 2 + 4), 56, &g);
        assert!(lit <= 2, "{lit}");
    }

    #[test]
    fn done_turns_the_notes_amber() {
        let f = frame(56, &scene(40, 40, 0));
        let amber = f.px.iter().filter(|&&c| c == AMBER).count();
        assert!(amber > 40, "{amber}");
    }

    #[test]
    fn every_run_has_six_different_notes() {
        let g = geo(56);
        for lap in 0..20 {
            let notes = score(lap, 56, &g);
            assert_eq!(notes.len(), 6);
            let mut sizes: Vec<usize> = notes.iter().map(|o| o.pts.len()).collect();
            sizes.sort();
            sizes.dedup();
            assert!(sizes.len() >= 5, "lap {lap}: {sizes:?}");
        }
    }

    #[test]
    fn the_ferry_crosses_on_the_canvas_schedule() {
        // The design's first crossing: mid-water, heading right, from 1.5 s.
        let c = crossing(2000.0).unwrap();
        assert_eq!((c.band, c.dir), (1, 1.0));
        assert!(crossing(1000.0).is_none());
        // All three distances turn up within the first couple of minutes.
        let mut bands = [false; 3];
        for ms in (0..120_000).step_by(500) {
            if let Some(c) = crossing(ms as f64) {
                bands[c.band] = true;
            }
        }
        assert_eq!(bands, [true; 3]);
    }

    #[test]
    fn the_ferry_trails_smoke() {
        // 4 s in: mid-crossing, so puffs sit above and behind the boat.
        let f = frame(
            56,
            &Scene {
                ms: 4000,
                ..scene(0, 0, 0)
            },
        );
        let c = crossing(4000.0).unwrap();
        let g = geo(56);
        let b = Boat {
            cr: c,
            s: 0.36 * g.k.max(0.75),
            by: g.sea + (56.0 - g.sea) * 0.45,
        };
        let top = (b.by - b.height() - 1.0) as usize;
        let x = b.x_at(56.0, c.u);
        let puffs = (top.saturating_sub(8)..=top)
            .flat_map(|y| (0..56).map(move |x| (x, y)))
            .filter(|&(px, py)| {
                (px as f64) < x + 8.0 && matches!(f.pixel(px, py), MUTED | SEP | TEXT)
            })
            .count();
        assert!(puffs >= 3, "{puffs}");
    }

    #[test]
    fn draws_at_any_size_and_any_time() {
        for n in (8..=80).step_by(2) {
            for ms in (0..60_000).step_by(733) {
                let s = Scene {
                    ms,
                    done: ms / 1000,
                    total: 60,
                    steps: ms / 400,
                    step_age: ms % 900,
                    seed: 3,
                };
                frame(n, &s);
                frame(n, &Scene { total: 0, ..s });
            }
        }
    }

    #[test]
    fn the_widget_fills_its_area_with_half_blocks() {
        let area = Rect::new(0, 0, 30, 15);
        let mut buf = Buffer::empty(area);
        NightMusic {
            scene: scene(10, 40, 3),
        }
        .render(area, &mut buf);
        let blocks = buf.content().iter().filter(|c| c.symbol() == "▀").count();
        assert_eq!(blocks, 30 * 15);
    }
}
