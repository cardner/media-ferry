//! Podcast covers: fetched in the background, made into small pixel art to
//! sit with the app's players, and (for podcasts followed) kept on disk.
//!
//! Terminals that show pictures get a PNG with [`SQUARES_PER_CELL`] squares
//! across a character, the same on both sizes. Others get two colours per
//! character, drawn as text.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use image::{imageops, DynamicImage, ImageOutputFormat, RgbImage};

use super::{http, short_hash};

/// How fine the pixel art is. The players are about 2; 4 breaks up lettering
/// and at 6 the squares can't be seen.
const SQUARES_PER_CELL: u32 = 5;
/// Side of the copy everything is made from; every size divides it evenly.
const MASTER: u32 = 210;
/// Each square is sent this many pixels wide: terminals smooth a picture they
/// enlarge, which would blur the squares away.
const SCALE: u32 = 8;
const MAX_FILE: u64 = 20 << 20;
const AT_ONCE: usize = 4;
/// A saved cover older than this is fetched again.
const KEEP: Duration = Duration::from_secs(30 * 86_400);
/// What a see-through cover lies on (`theme::CAP`).
const GROUND: [u8; 3] = [22, 27, 34];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// 14 x 7 characters: the podcast's panel.
    Big,
    /// 6 x 3: search results, and the panel of a small terminal.
    Small,
}

impl Size {
    pub fn cols(self) -> u16 {
        match self {
            Size::Big => 14,
            Size::Small => 6,
        }
    }

    pub fn rows(self) -> u16 {
        self.cols() / 2
    }
}

/// One cover, ready to show.
pub struct Cover {
    big: Drawn,
    small: Drawn,
}

/// One size of it.
pub struct Drawn {
    /// Names it in the terminal's picture memory.
    pub id: u32,
    pub png: Arc<Vec<u8>>,
    /// Two rows of colours per row of characters.
    pub blocks: RgbImage,
}

impl Cover {
    pub fn at(&self, size: Size) -> &Drawn {
        match size {
            Size::Big => &self.big,
            Size::Small => &self.small,
        }
    }

    fn new(url: &str, master: &RgbImage) -> Option<Self> {
        let draw = |size: Size| {
            let cols = u32::from(size.cols());
            let squares = means(master, cols * SQUARES_PER_CELL);
            let side = squares.width() * SCALE;
            let large =
                RgbImage::from_fn(side, side, |x, y| *squares.get_pixel(x / SCALE, y / SCALE));
            // the players use the low ids
            let hash = short_hash(&format!("{url} {cols}"));
            let hash = u32::from_str_radix(&hash[..7], 16).ok()?;
            Some(Drawn {
                id: 1 << 30 | hash,
                png: Arc::new(png(&large)?),
                blocks: means(master, cols),
            })
        };
        Some(Self {
            big: draw(Size::Big)?,
            small: draw(Size::Small)?,
        })
    }
}

fn png(image: &RgbImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageOutputFormat::Png).ok()?;
    Some(out.into_inner())
}

/// `master` as `n` x `n` squares, each the mean colour of what it covers.
fn means(master: &RgbImage, n: u32) -> RgbImage {
    let step = MASTER / n;
    RgbImage::from_fn(n, n, |x, y| {
        let mut sum = [0u32; 3];
        for v in y * step..(y + 1) * step {
            for u in x * step..(x + 1) * step {
                for (s, c) in sum.iter_mut().zip(master.get_pixel(u, v).0) {
                    *s += u32::from(c);
                }
            }
        }
        image::Rgb(sum.map(|s| (s / (step * step)) as u8))
    })
}

/// Reads a picture file: its middle square, [`MASTER`] pixels wide.
fn master(file: &[u8]) -> Option<RgbImage> {
    let mut reader = image::io::Reader::new(Cursor::new(file))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(8_000);
    limits.max_image_height = Some(8_000);
    limits.max_alloc = Some(300 << 20);
    reader.limits(limits);
    let whole = reader.decode().ok()?;
    let side = whole.width().min(whole.height());
    if side == 0 {
        return None;
    }
    let (x, y) = ((whole.width() - side) / 2, (whole.height() - side) / 2);
    let middle = whole.crop_imm(x, y, side, side);
    let small = if side >= MASTER {
        middle.thumbnail_exact(MASTER, MASTER)
    } else {
        middle.resize_exact(MASTER, MASTER, imageops::FilterType::Triangle)
    };
    Some(flatten(&small))
}

fn flatten(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let over = |c: u8, under: u8| {
            let (c, under, a) = (u32::from(c), u32::from(under), u32::from(a));
            ((c * a + under * (255 - a)) / 255) as u8
        };
        image::Rgb([over(r, GROUND[0]), over(g, GROUND[1]), over(b, GROUND[2])])
    })
}

/// The cover at `url`: the copy saved at `file` if there is a recent one,
/// else fetched, and saved there. An old copy is better than none.
fn load(url: &str, file: Option<&Path>) -> Option<Cover> {
    let saved = |any_age: bool| {
        let file = file?;
        let age = std::fs::metadata(file).ok()?.modified().ok()?;
        let recent = SystemTime::now()
            .duration_since(age)
            .map_or(true, |age| age < KEEP);
        let bytes = (recent || any_age).then(|| std::fs::read(file).ok())??;
        master(&bytes)
    };
    let image = saved(false)
        .or_else(|| {
            let image = master(&fetch(url)?)?;
            if let Some(file) = file {
                save(file, &image);
            }
            Some(image)
        })
        .or_else(|| saved(true))?;
    Cover::new(url, &image)
}

/// The cover at `url` for a player: a plain JPEG at most `side` wide.
pub(super) fn jpeg(url: &str, side: u32) -> Option<Vec<u8>> {
    let mut reader = image::io::Reader::new(Cursor::new(fetch(url)?))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(8_000);
    limits.max_image_height = Some(8_000);
    limits.max_alloc = Some(300 << 20);
    reader.limits(limits);
    let mut whole = reader.decode().ok()?;
    if whole.width().max(whole.height()) > side {
        whole = whole.resize(side, side, imageops::FilterType::Triangle);
    }
    let mut out = Cursor::new(Vec::new());
    flatten(&whole)
        .write_to(&mut out, ImageOutputFormat::Jpeg(88))
        .ok()?;
    Some(out.into_inner())
}

fn fetch(url: &str) -> Option<Vec<u8>> {
    let got = http::get(url, &[], Some(Duration::from_secs(60))).ok()?;
    let mut bytes = Vec::new();
    got.response
        .into_reader()
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_FILE).then_some(bytes)
}

/// Not being able to save one only means fetching it again next time.
fn save(file: &Path, image: &RgbImage) {
    let (Some(bytes), Some(dir)) = (png(image), file.parent()) else {
        return;
    };
    let tmp = file.with_extension("tmp");
    if std::fs::create_dir_all(dir).is_ok() && std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

enum State {
    Loading(Receiver<Option<Cover>>),
    Ready(Arc<Cover>),
    Missing,
}

/// The covers seen on this screen. Drawing asks for them with [`Covers::get`];
/// [`Covers::poll`] does the work.
pub struct Covers {
    /// Where followed podcasts' covers are kept; None = never fetch any.
    dir: Option<PathBuf>,
    seen: HashMap<String, State>,
    /// Asked for by the last frame, and whether to keep it on disk.
    asked: RefCell<Vec<(String, bool)>>,
    /// Followed podcasts not looked at yet, fetched when nothing else is.
    later: VecDeque<String>,
}

impl Covers {
    pub fn new(dir: Option<PathBuf>, followed: impl Iterator<Item = String>) -> Self {
        Self {
            dir,
            seen: HashMap::new(),
            asked: RefCell::default(),
            later: followed.collect(),
        }
    }

    pub fn default_dir() -> PathBuf {
        super::download::default_dir().join("covers")
    }

    /// The cover at `url`, once it is here. `keep` saves it on disk.
    pub fn get(&self, url: &str, keep: bool) -> Option<Arc<Cover>> {
        match self.seen.get(url) {
            Some(State::Ready(cover)) => return Some(Arc::clone(cover)),
            Some(_) => {}
            None if url.is_empty() || self.dir.is_none() => {}
            None => self.asked.borrow_mut().push((url.into(), keep)),
        }
        None
    }

    fn file(&self, url: &str) -> Option<PathBuf> {
        // the name is a hash: a private feed's address can hold a secret
        Some(self.dir.as_ref()?.join(short_hash(url) + ".png"))
    }

    /// Takes in what arrived and starts on what is wanted.
    pub fn poll(&mut self) {
        let mut busy = 0;
        for state in self.seen.values_mut() {
            if let State::Loading(rx) = state {
                match rx.try_recv() {
                    Ok(Some(cover)) => *state = State::Ready(Arc::new(cover)),
                    // no picture there, or one that broke the reader
                    Ok(None) | Err(TryRecvError::Disconnected) => *state = State::Missing,
                    Err(TryRecvError::Empty) => busy += 1,
                }
            }
        }
        let mut asked = self.asked.take().into_iter();
        while busy < AT_ONCE && self.dir.is_some() {
            let next = asked
                .next()
                .or_else(|| self.later.pop_front().map(|url| (url, true)));
            let Some((url, keep)) = next else { break };
            if url.is_empty() || self.seen.contains_key(&url) {
                continue;
            }
            let file = self.file(&url).filter(|_| keep);
            let (tx, rx) = channel();
            self.seen.insert(url.clone(), State::Loading(rx));
            std::thread::spawn(move || {
                let _ = tx.send(load(&url, file.as_deref()));
            });
            busy += 1;
        }
    }

    /// Tries again the ones that could not be fetched.
    pub fn retry(&mut self) {
        self.seen.retain(|_, s| !matches!(s, State::Missing));
    }

    /// Deletes the copy on disk of a cover no podcast uses any more.
    pub fn drop_saved(&self, url: &str) {
        if let Some(file) = self.file(url).filter(|_| !url.is_empty()) {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Stands in for a cover that isn't here: "Copper & Reed" is CR.
pub fn initials(title: &str) -> String {
    let mut words = title.split_whitespace().filter(|w| *w != "The");
    let capital = |w: &&str| w.starts_with(char::is_uppercase);
    let first = |w: &str| w.chars().next();
    let out: String = words
        .clone()
        .filter(capital)
        .take(2)
        .filter_map(first)
        .collect();
    if out.is_empty() {
        words
            .find_map(|w| w.chars().find(|c| c.is_alphanumeric()))
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default()
    } else {
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::testserver::{response, serve};
    use super::*;
    use std::time::Instant;

    /// A PNG, red on the left and blue on the right.
    pub fn picture(w: u32, h: u32) -> Vec<u8> {
        png(&RgbImage::from_fn(w, h, |x, _| {
            image::Rgb(if x < w / 2 { [200, 0, 0] } else { [0, 0, 200] })
        }))
        .unwrap()
    }

    /// Asks until it is here, or known not to be.
    pub fn wait(covers: &mut Covers, url: &str) -> Option<Arc<Cover>> {
        let start = Instant::now();
        loop {
            let got = covers.get(url, true);
            covers.poll();
            if got.is_some() || matches!(covers.seen.get(url), Some(State::Missing)) {
                return got;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    #[test]
    fn every_size_divides_the_master_copy() {
        for size in [Size::Big, Size::Small] {
            let cols = u32::from(size.cols());
            assert_eq!(MASTER % (cols * SQUARES_PER_CELL), 0);
            assert_eq!(MASTER % cols, 0);
        }
    }

    #[test]
    fn a_cover_becomes_even_squares() {
        // wide: only its middle is used, and that is red | blue
        let m = master(&picture(900, 300)).unwrap();
        let cover = Cover::new("u", &m).unwrap();
        let big = cover.at(Size::Big);
        let shown = image::load_from_memory(&big.png).unwrap().to_rgb8();
        assert_eq!(shown.width(), 14 * SQUARES_PER_CELL * SCALE);
        for (x, y, p) in shown.enumerate_pixels() {
            assert_eq!(p, shown.get_pixel(x / SCALE * SCALE, y / SCALE * SCALE));
        }
        assert_eq!(big.blocks.dimensions(), (14, 14));
        assert_eq!(big.blocks.get_pixel(0, 0).0, [200, 0, 0]);
        assert_eq!(big.blocks.get_pixel(13, 13).0, [0, 0, 200]);
        assert_ne!(big.id, cover.at(Size::Small).id);
        // a tiny one is enlarged, not refused; anything else is
        assert!(master(&picture(8, 8)).is_some());
        assert!(master(b"<html>").is_none());
    }

    #[test]
    fn followed_covers_are_kept_and_shown_offline() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("covers");
        let new = || Covers::new(Some(folder.clone()), std::iter::empty());
        let (base, seen) = serve(|path, _| match path {
            "/a.png" => response("200 OK", &[], &picture(300, 300)),
            _ => response("404 Not Found", &[], b""),
        });
        let url = format!("{base}/a.png");
        assert!(wait(&mut new(), &url).is_some());
        assert!(wait(&mut new(), &url).is_some());
        assert_eq!(seen.lock().unwrap().len(), 1, "the second is from disk");

        // an old copy is used when a new one can't be had
        let gone = format!("{base}/gone.png");
        let mut covers = new();
        std::fs::rename(covers.file(&url).unwrap(), covers.file(&gone).unwrap()).unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(covers.file(&gone).unwrap())
            .unwrap();
        file.set_modified(SystemTime::now() - KEEP * 2).unwrap();
        assert!(wait(&mut covers, &gone).is_some());
        assert_eq!(seen.lock().unwrap().len(), 2, "it did ask");

        covers.drop_saved(&gone);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        let mut covers = new();
        assert!(wait(&mut covers, &gone).is_none());
        covers.get(&gone, true);
        covers.poll();
        assert_eq!(seen.lock().unwrap().len(), 3, "asked once, not every frame");
    }

    #[test]
    fn search_covers_are_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _) = serve(|_, _| response("200 OK", &[], &picture(100, 100)));
        let mut covers = Covers::new(Some(dir.path().into()), std::iter::empty());
        assert!(covers.get(&base, false).is_none());
        covers.poll();
        assert!(wait(&mut covers, &base).is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn initials_come_from_the_capitals() {
        assert_eq!(initials("Copper & Reed"), "CR");
        assert_eq!(initials("In the Small Hours"), "IS");
        assert_eq!(initials("The Tide"), "T");
        assert_eq!(initials("99% invisible"), "9");
        assert_eq!(initials("…"), "");
    }

    #[test]
    #[ignore = "uses the network and the saved Podcast Index key"]
    fn loads_real_covers() {
        let keys = crate::credentials::Credentials::load().podcastindex();
        let hits = super::super::search::Directory::new(keys)
            .search("linux")
            .unwrap()
            .hits;
        let (index, apple): (Vec<_>, Vec<_>) = hits.into_iter().partition(|h| h.from_index);
        std::thread::scope(|scope| {
            for hit in apple.iter().take(3).chain(index.iter().take(12)) {
                scope.spawn(move || {
                    let start = Instant::now();
                    let got = match load(&hit.image, None) {
                        Some(_) => "ok".to_string(),
                        None => format!("no cover ({:?})", fetch(&hit.image).map(|b| b.len())),
                    };
                    println!("{got} | {} | {:?}", hit.title, start.elapsed());
                });
            }
        });
    }
}
