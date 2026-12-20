//! Track rain: while a sync copies an album, its cover waits as a dim grey
//! ghost and rains in one band per track, bottom band first. The part of the
//! cover in colour is the part of the album already on the player.

use std::collections::HashMap;

use crate::art::{ArtCell, ArtRaster};
use crate::storage;
use crate::sync::CopyJob;

type Rgb = (u8, u8, u8);

/// How far, in tracks, a grain falls once its pixel's turn comes.
const FALL: f32 = 0.12;
/// How long, in tracks, a finished band glows.
const FLASH: f32 = 0.1;
/// The old cover falls away for this long after the album changes.
const DROP_MS: u64 = 700;
const TEXT: Rgb = (215, 221, 228);
const WHITE: Rgb = (255, 255, 255);

/// What one sync run will copy: tracks per album folder, bytes per file.
#[derive(Debug, Default)]
pub struct CopyPlan {
    tracks: HashMap<String, usize>,
    bytes: HashMap<String, u64>,
}

impl CopyPlan {
    pub fn from_jobs(jobs: &[CopyJob]) -> Self {
        Self::from_files(
            jobs.iter()
                .map(|job| (job.library_rel().to_string(), job.transfer_bytes)),
        )
    }

    pub fn from_files(files: impl IntoIterator<Item = (String, u64)>) -> Self {
        let mut plan = Self::default();
        for (rel, bytes) in files {
            *plan.tracks.entry(album_key(&rel)).or_default() += 1;
            plan.bytes.insert(storage::fold_rel(&rel), bytes);
        }
        plan
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// The album folder a library path is in, folded.
pub fn album_key(rel: &str) -> String {
    let folded = storage::fold_rel(rel);
    match folded.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

/// The library path in a copy's progress label ("+ rel" or "~ rel").
pub fn copy_rel(label: &str) -> Option<&str> {
    label
        .strip_prefix("+ ")
        .or_else(|| label.strip_prefix("~ "))
}

/// Where the copy loop is: which file, and how many of each album came before.
#[derive(Clone, Debug, Default)]
pub struct AlbumRun {
    album: String,
    file: String,
    before: usize,
    file_start: u64,
    started: HashMap<String, usize>,
}

/// An album's tracks on the player so far, as a fraction of tracks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Landing {
    pub tracks: usize,
    pub done: f32,
}

impl AlbumRun {
    /// Each progress tick of the copy loop: `rel` is the file being copied,
    /// `done` the run's bytes copied so far.
    pub fn tick(&mut self, rel: &str, done: u64) {
        let file = storage::fold_rel(rel);
        if file == self.file {
            return;
        }
        let album = album_key(rel);
        let count = self.started.entry(album.clone()).or_default();
        self.before = *count;
        *count += 1;
        self.album = album;
        self.file = file;
        self.file_start = done;
    }

    pub fn landing(&self, plan: &CopyPlan, done: u64) -> Option<Landing> {
        if self.file.is_empty() {
            return None;
        }
        let planned = *plan.tracks.get(&self.album)?;
        let tracks = planned.max(self.before + 1);
        let part = match plan.bytes.get(&self.file) {
            Some(&bytes) if bytes > 0 => done.saturating_sub(self.file_start) as f32 / bytes as f32,
            _ => 0.0,
        };
        Some(Landing {
            tracks,
            done: (self.before as f32 + part.clamp(0.0, 1.0)).min(tracks as f32),
        })
    }
}

/// A seed for an album's grain order, so each album rains differently but
/// redraws the same way.
pub fn seed(album: &str) -> u64 {
    album.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

fn unit(a: u64, b: u64) -> f32 {
    let mut h = a.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ b.wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    h ^= h >> 31;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 29;
    (h >> 40) as f32 / (1u64 << 24) as f32
}

fn mix(a: Rgb, b: Rgb, u: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * u).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn ghost(c: Rgb) -> Rgb {
    let l = (0.3 * c.0 as f32 + 0.59 * c.1 as f32 + 0.11 * c.2 as f32) * 0.3;
    let l = l.round() as u8;
    (l, l, l)
}

/// Square pixels of a half-block raster: `width` × `2 * height`.
struct Pixels {
    w: usize,
    h: usize,
    px: Vec<Rgb>,
}

impl Pixels {
    fn of(r: &ArtRaster) -> Self {
        let (w, h) = (r.width as usize, r.height as usize * 2);
        let mut px = vec![(0, 0, 0); w * h];
        for y in 0..r.height as usize {
            for x in 0..w {
                if let Some(cell) = r.cells.get(y * w + x) {
                    px[2 * y * w + x] = cell.fg;
                    px[(2 * y + 1) * w + x] = cell.bg;
                }
            }
        }
        Self { w, h, px }
    }

    fn get(&self, x: usize, y: usize) -> Rgb {
        self.px[y * self.w + x]
    }

    fn put(&mut self, x: usize, y: i64, c: Rgb) {
        if y >= 0 && (y as usize) < self.h && x < self.w {
            self.px[y as usize * self.w + x] = c;
        }
    }

    fn raster(&self, like: &ArtRaster) -> ArtRaster {
        let mut cells = Vec::with_capacity(like.cells.len());
        for y in 0..like.height as usize {
            for x in 0..self.w {
                let ch = like.cells.get(y * self.w + x).map(|c| c.ch).unwrap_or('▀');
                cells.push(ArtCell {
                    fg: self.get(x, 2 * y),
                    bg: self.get(x, 2 * y + 1),
                    ch,
                });
            }
        }
        ArtRaster {
            width: like.width,
            height: like.height,
            cells,
        }
    }
}

/// Pixel `(x, y)`'s band (from the bottom) and the moment, in tracks, its
/// grain starts to fall: lower rows of a band first, scattered a little.
fn land_at(x: usize, y: usize, h: usize, tracks: usize, seed: u64) -> (usize, f32) {
    let from_bottom = h - 1 - y;
    let band = ((from_bottom * tracks) / h).min(tracks - 1);
    let lo = h - ((band + 1) * h).div_ceil(tracks).min(h);
    let hi = h - (band * h).div_ceil(tracks);
    let span = hi.saturating_sub(lo).max(1) as f32;
    let row = (hi.saturating_sub(1).saturating_sub(y)) as f32 / span;
    let at = band as f32 + row.min(1.0) * 0.55 + unit(seed, (y * 4099 + x) as u64) * 0.3;
    (band, at)
}

/// One frame of the art panel: `art` with its tracks rained in as far as
/// `landing`, and `prev` (the last album's cover) falling away for the first
/// moments after the album changed. No landing: the cover as it is.
pub fn frame(
    art: &ArtRaster,
    prev: Option<&ArtRaster>,
    landing: Option<Landing>,
    since_change_ms: u64,
    seed: u64,
) -> ArtRaster {
    let cover = Pixels::of(art);
    let mut out = Pixels::of(art);
    let (w, h) = (out.w, out.h);
    if let Some(Landing { tracks, done }) = landing.filter(|l| l.tracks > 0) {
        let mut grains = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let c = cover.get(x, y);
                let (band, at) = land_at(x, y, h, tracks, seed);
                if done < at {
                    out.put(x, y as i64, ghost(c));
                    continue;
                }
                let u = (done - at) / FALL;
                if u < 1.0 {
                    out.put(x, y as i64, ghost(c));
                    let fy = (-1.0 + (y as f32 + 1.0) * u * u).round() as i64;
                    grains.push((x, fy, mix(c, TEXT, 0.2)));
                    continue;
                }
                let end = (band + 1) as f32;
                if band + 1 < tracks && done >= end && done < end + FLASH {
                    out.put(
                        x,
                        y as i64,
                        mix(c, WHITE, 0.35 * (1.0 - (done - end) / FLASH)),
                    );
                }
            }
        }
        for (x, y, c) in grains {
            out.put(x, y, c);
        }
    }
    if let Some(old) = prev.filter(|p| p.width == art.width && p.height == art.height) {
        if since_change_ms < DROP_MS {
            let old = Pixels::of(old);
            let t = since_change_ms as f32;
            let scale = h as f32 / 56.0;
            for x in 0..w {
                let delay = unit(seed ^ 0x5eed, x as u64) * 250.0;
                let v = ((t - delay).max(0.0)) / 1000.0;
                let d = (120.0 * v * v * scale).round() as i64;
                for y in 0..h {
                    out.put(x, y as i64 + d, old.get(x, y));
                }
            }
        }
    }
    out.raster(art)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u16, h: u16, c: Rgb) -> ArtRaster {
        ArtRaster {
            width: w,
            height: h,
            cells: vec![
                ArtCell {
                    fg: c,
                    bg: c,
                    ch: '▀'
                };
                w as usize * h as usize
            ],
        }
    }

    fn pixels(r: &ArtRaster) -> Pixels {
        Pixels::of(r)
    }

    const RED: Rgb = (220, 40, 40);

    #[test]
    fn the_plan_counts_tracks_per_album() {
        let plan = CopyPlan::from_files([
            ("A/One/01.flac".to_string(), 10),
            ("A/One/02.flac".to_string(), 10),
            ("B/Two/01.flac".to_string(), 5),
        ]);
        assert_eq!(plan.tracks.get(&album_key("A/One/x.flac")), Some(&2));
        assert_eq!(plan.tracks.get(&album_key("B/Two/x.flac")), Some(&1));
    }

    #[test]
    fn copy_labels_name_the_library_file() {
        assert_eq!(copy_rel("+ A/One/01.flac"), Some("A/One/01.flac"));
        assert_eq!(copy_rel("~ A/One/01.flac"), Some("A/One/01.flac"));
        assert_eq!(copy_rel("- A/One/01.flac"), None);
        assert_eq!(copy_rel("library: A"), None);
    }

    #[test]
    fn landing_counts_tracks_before_and_bytes_of_the_current_one() {
        let plan = CopyPlan::from_files([
            ("A/One/01.flac".to_string(), 100),
            ("A/One/02.flac".to_string(), 100),
            ("A/One/03.flac".to_string(), 100),
            ("A/One/04.flac".to_string(), 100),
        ]);
        let mut run = AlbumRun::default();
        assert_eq!(run.landing(&plan, 0), None);
        run.tick("A/One/01.flac", 0);
        assert_eq!(run.landing(&plan, 50).unwrap().done, 0.5);
        run.tick("A/One/01.flac", 50);
        run.tick("A/One/02.flac", 100);
        let l = run.landing(&plan, 125).unwrap();
        assert_eq!((l.tracks, l.done), (4, 1.25));
    }

    #[test]
    fn an_album_split_across_the_run_keeps_its_count() {
        let plan = CopyPlan::from_files([
            ("A/One/01.flac".to_string(), 10),
            ("A/One/02.flac".to_string(), 10),
            ("B/Two/01.flac".to_string(), 10),
        ]);
        let mut run = AlbumRun::default();
        run.tick("A/One/01.flac", 0);
        run.tick("B/Two/01.flac", 10);
        run.tick("A/One/02.flac", 20);
        assert_eq!(run.landing(&plan, 20).unwrap().done, 1.0);
    }

    #[test]
    fn files_outside_the_plan_show_the_plain_cover() {
        let mut run = AlbumRun::default();
        run.tick("A/One/01.flac", 0);
        assert_eq!(run.landing(&CopyPlan::default(), 0), None);
        let art = solid(8, 4, RED);
        assert_eq!(
            pixels(&frame(&art, None, None, 9999, 1)).px,
            pixels(&art).px
        );
    }

    #[test]
    fn nothing_landed_is_a_grey_ghost_and_all_landed_is_the_cover() {
        let art = solid(16, 8, RED);
        let start = Landing {
            tracks: 4,
            done: 0.0,
        };
        let px = pixels(&frame(&art, None, Some(start), 9999, 7)).px;
        assert!(px.iter().all(|&c| c == ghost(RED)), "{:?}", px[0]);
        let end = Landing {
            tracks: 4,
            done: 4.0,
        };
        assert_eq!(
            pixels(&frame(&art, None, Some(end), 9999, 7)).px,
            pixels(&art).px
        );
    }

    #[test]
    fn bands_fill_from_the_bottom_one_per_track() {
        let art = solid(16, 8, RED);
        let one = Landing {
            tracks: 4,
            done: 0.99,
        };
        let p = pixels(&frame(&art, None, Some(one), 9999, 3));
        for x in 0..16 {
            for y in 12..16 {
                assert_eq!(p.get(x, y), RED, "bottom band at {x},{y}");
            }
            for y in 0..12 {
                assert_eq!(p.get(x, y), ghost(RED), "upper bands at {x},{y}");
            }
        }
    }

    #[test]
    fn the_old_cover_falls_away_after_an_album_change() {
        let art = solid(16, 8, RED);
        let old = solid(16, 8, (0, 0, 200));
        let at0 = pixels(&frame(&art, Some(&old), None, 0, 3));
        assert!(at0.px.iter().all(|&c| c == (0, 0, 200)));
        let later = pixels(&frame(&art, Some(&old), None, DROP_MS, 3));
        assert!(later.px.iter().all(|&c| c == RED));
        let mid = pixels(&frame(&art, Some(&old), None, 400, 3));
        assert!(mid.px.contains(&RED) && mid.px.contains(&(0, 0, 200)));
    }
}
