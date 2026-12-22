//! Artist pictures on the Zune HD: the background behind an artist's screen.
//!
//! The HD takes no picture over MTP. It fetches each one itself, by the
//! artist's MusicBrainz id, over a network link the computer gives it
//! (`artist_net`). So the library's id (`artist.nfo`) goes on the artist
//! object, and its `backdrop.jpg` is handed over when the HD asks.
//!
//! It asks only on the first link after it was off or restarted: about every
//! new id at once, then for the next 5 artist objects in the alphabet ("The"
//! left out), going on from there at the next restart. Artists with no id or
//! with a picture use up a place too, so a restart can bring no picture.
//! An artist object with no songs is gone by the next session, id included.

use super::artist_net::{Net, Pictures};
use super::device::{self, parse_prop_list, AnyValue, Model, Session, ZuneError};
use crate::catalog::Catalog;
use squirt_mtp::container::op;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The artist's MusicBrainz id on an artist object: a GUID.
const ARTIST_ID: u16 = 0xDA97;
const ARTIST: u32 = 0xB218;
const NAME: u16 = 0xDC44;
/// The width the HD asks for.
const WIDTH: u32 = 480;

/// What the library knows about an artist's picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// MusicBrainz id, lowercase.
    pub id: String,
    pub picture: PathBuf,
}

/// The id in the folder's `artist.nfo` and its backdrop, when it has both.
pub fn source(dir: &Path) -> Option<Source> {
    let nfo = std::fs::read(dir.join("artist.nfo")).ok()?;
    let id = id_in(&String::from_utf8_lossy(&nfo))?;
    let mut pictures: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_backdrop(p))
        .collect();
    pictures.sort();
    Some(Source {
        id,
        picture: pictures.into_iter().next()?,
    })
}

fn is_backdrop(p: &Path) -> bool {
    let name = p
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let Some((stem, "jpg" | "jpeg" | "png")) = name.rsplit_once('.') else {
        return false;
    };
    ["backdrop", "fanart"]
        .iter()
        .filter_map(|k| stem.strip_prefix(k))
        .any(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

fn id_in(nfo: &str) -> Option<String> {
    let lower = nfo.to_ascii_lowercase();
    let (_, rest) = lower.split_once("<musicbrainzartistid>")?;
    let id = rest.split('<').next()?.trim();
    guid(id).map(|_| id.to_string())
}

/// A UUID as the Zune stores it: the first three groups little-endian.
fn guid(text: &str) -> Option<[u8; 16]> {
    let groups: Vec<usize> = text.split('-').map(str::len).collect();
    if groups != [8, 4, 4, 4, 12] {
        return None;
    }
    let n = u128::from_str_radix(&text.replace('-', ""), 16).ok()?;
    let mut g = n.to_be_bytes();
    g[..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    Some(g)
}

/// The picture as a JPEG as wide as the HD's screen.
pub fn picture_jpeg(path: &Path) -> Option<Vec<u8>> {
    let img = image::load_from_memory(&std::fs::read(path).ok()?).ok()?;
    let img = if img.width() > WIDTH {
        let high = (img.height() as u64 * WIDTH as u64 / img.width() as u64).max(1) as u32;
        img.thumbnail_exact(WIDTH, high)
    } else {
        img
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&img.to_rgb8())
        .ok()?;
    Some(out)
}

/// An artist object on the Zune.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnZune {
    pub handle: u32,
    pub name: String,
    has_id: Option<[u8; 16]>,
}

impl OnZune {
    /// Whether it has this id already.
    pub fn is(&self, id: &str) -> bool {
        self.has_id.is_some() && self.has_id == guid(id)
    }
}

impl Session {
    /// The artist objects with their ids.
    pub fn artists(&mut self) -> Result<Vec<OnZune>, ZuneError> {
        let names = self.prop_list_of(u32::MAX, ARTIST as u16, NAME as u32, 0)?;
        let names = parse_prop_list(&names)
            .ok_or_else(|| ZuneError::Protocol("artist names were cut short".into()))?;
        let mut out: Vec<OnZune> = names
            .into_iter()
            .filter_map(|(handle, p)| match p.get(&NAME) {
                Some(AnyValue::Str(name)) => Some(OnZune {
                    handle,
                    name: name.clone(),
                    has_id: None,
                }),
                _ => None,
            })
            .collect();
        let d = self.prop_list_of(u32::MAX, ARTIST as u16, ARTIST_ID as u32, 0)?;
        // count, then handle u32, property u16, type u16 and 16 bytes each
        for row in d.get(4..).unwrap_or_default().chunks_exact(24) {
            let handle = u32::from_le_bytes(row[..4].try_into().unwrap());
            let id: [u8; 16] = row[8..].try_into().unwrap();
            if let Some(a) = out.iter_mut().find(|a| a.handle == handle) {
                a.has_id = Some(id).filter(|i| i != &[0; 16]);
            }
        }
        out.sort_by_key(|a| a.handle);
        Ok(out)
    }

    pub fn set_artist_id(&mut self, handle: u32, id: &str) -> Result<(), ZuneError> {
        let id =
            guid(id).ok_or_else(|| ZuneError::Protocol(format!("{id} is not an artist id")))?;
        self.transact(
            op::SET_OBJECT_PROP_VALUE,
            &[handle, ARTIST_ID as u32],
            Some(&id),
            &mut |_| {},
        )?;
        Ok(())
    }

    /// Whether the HD has lookups waiting. It does on the first link after it
    /// was switched on or restarted, and seldom otherwise.
    fn wants_to_look_up(&mut self) -> Result<bool, ZuneError> {
        let (_, d) = self.transact(0x922F, &[], None, &mut |_| {})?;
        Ok(d.get(8) == Some(&1))
    }

    /// Opens the network link and hands over the pictures the HD asks for,
    /// until it says it is done or `limit` passes. `pictures` are artist ids
    /// with their JPEGs. Returns the ids whose picture it took.
    pub(super) fn serve_pictures(
        &mut self,
        pictures: Pictures,
        limit: Duration,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Vec<String>, ZuneError> {
        let mut quiet = |_: usize| {};
        self.transact(0x922F, &[], None, &mut quiet)?;
        let mut open = vec![0u8; 260];
        open[..4].copy_from_slice(&[0x02, 0x52, 0xC0, 0x00]);
        self.transact(0x922B, &[3, 1, 0], Some(&open), &mut quiet)?;
        self.transact(0x9230, &[1], None, &mut quiet)?;
        let mut net = Net::new(pictures);
        let start = Instant::now();
        let mut checked = start;
        let mut quiet_since = start;
        let mut done = false;
        let mut seen = (0, 0);
        while start.elapsed() < limit && (net.up || start.elapsed() < Duration::from_secs(12)) {
            let now = (net.asked.len(), net.sent.len());
            if now != seen {
                seen = now;
                quiet_since = Instant::now();
                progress(net.sent.len());
            }
            if net.up && checked.elapsed() > Duration::from_secs(2) {
                checked = Instant::now();
                let (_, d) = self.transact(0x922F, &[], None, &mut quiet)?;
                let word = |i: usize| d.get(i * 4).copied();
                // 100%, state 4, 3: nothing more to look up
                done = (word(1), word(2), word(3)) == (Some(100), Some(4), Some(3));
            }
            if done && quiet_since.elapsed() > Duration::from_secs(4) {
                break;
            }
            let (_, got) = self.transact(0x922D, &[3, 3], None, &mut quiet)?;
            let answer = match &got[..] {
                b"CLIENT" => b"CLIENTSERVER".to_vec(),
                _ => net.receive(&got),
            };
            if !answer.is_empty() {
                self.transact(0x922C, &[3, 3], Some(&answer), &mut quiet)?;
            } else if got.is_empty() {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
        if let Some(bye) = net.bye() {
            let _ = self.transact(0x922C, &[3, 3], Some(&bye), &mut quiet);
        }
        Ok(net.sent)
    }
}

/// What `sync` did, for the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Artists that got an id now.
    pub ids: usize,
    /// Artists whose picture the HD took now.
    pub sent: Vec<String>,
    /// Artists with a picture the HD has not asked for yet.
    pub waiting: usize,
}

impl Report {
    pub fn summary(&self) -> Option<String> {
        if self.ids == 0 && self.sent.is_empty() && self.waiting == 0 {
            return None;
        }
        let mut s = format!("Zune: {} artist picture(s) sent", self.sent.len());
        if self.waiting > 0 {
            s += &format!(
                ", {} to come: the HD asks for a few each time it has been off and on",
                self.waiting
            );
        }
        Some(s)
    }
}

/// The library folder of an artist on the Zune.
fn folder(library: &Path, name: &str) -> PathBuf {
    let as_named = library.join(name);
    if !name.contains(['/', '\\']) && as_named.is_dir() {
        as_named
    } else {
        library.join(super::objects::safe_name(name))
    }
}

/// Gives the artists on a Zune HD their ids and hands over the pictures it asks
/// for. `library` is the music folder (Artist/Album/…). Does nothing on a
/// classic Zune, which has no artist pictures.
pub fn sync(
    root: &str,
    key_setting: &str,
    library: &Path,
    cat: &mut Catalog,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<Report, String> {
    let mut report = Report::default();
    let (Some(serial), Some(Model::Hd)) = (device::serial_of(root), device::model(root)) else {
        return Ok(report);
    };
    let keys = super::keys::load(key_setting).map_err(|e| e.to_string())?;
    let mut session = Session::open(serial, Some(&keys)).map_err(|e| e.to_string())?;
    let on_zune = session.artists().map_err(|e| e.to_string())?;
    let mut taken = cat.zune_pictures(serial);
    let mut offered: Vec<(Source, String)> = Vec::new();
    for a in on_zune {
        let Some(src) = source(&folder(library, &a.name)) else {
            continue;
        };
        if !a.is(&src.id) {
            session
                .set_artist_id(a.handle, &src.id)
                .map_err(|e| e.to_string())?;
            // a new artist object: the HD has to fetch its picture again
            if taken.remove(&src.id) {
                cat.set_zune_pictures(serial, &taken)
                    .map_err(|e| e.to_string())?;
            }
            report.ids += 1;
        }
        offered.push((src, a.name));
    }
    let left = |taken: &HashSet<String>| {
        offered
            .iter()
            .filter(|(s, _)| !taken.contains(&s.id))
            .count()
    };
    report.waiting = left(&taken);
    if report.waiting == 0 || !session.wants_to_look_up().map_err(|e| e.to_string())? {
        return Ok(report);
    }
    let pictures: Pictures = offered
        .iter()
        .map(|(s, _)| {
            let path = s.picture.clone();
            let make: Box<dyn Fn() -> Option<Vec<u8>>> = Box::new(move || picture_jpeg(&path));
            (s.id.clone(), make)
        })
        .collect();
    progress("Zune: sending artist pictures", 0, 0);
    let sent = session
        .serve_pictures(pictures, Duration::from_secs(60), &mut |n| {
            progress(&format!("Zune: {n} artist picture(s) sent"), 0, 0)
        })
        .map_err(|e| e.to_string())?;
    taken.extend(sent.iter().cloned());
    report.waiting = left(&taken);
    report.sent = offered
        .iter()
        .filter(|(s, _)| sent.contains(&s.id))
        .map(|(_, n)| n.clone())
        .collect();
    cat.set_zune_pictures(serial, &taken)
        .map_err(|e| e.to_string())?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_stored_as_a_guid() {
        let g = guid("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        assert_eq!(g[..8], [0x33, 0x22, 0x11, 0, 0x55, 0x44, 0x77, 0x66]);
        assert_eq!(g[8..], [0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert!(guid("00112233445566778899aabbccddeeff").is_none());
        assert!(guid("0011223g-4455-6677-8899-aabbccddeeff").is_none());
    }

    #[test]
    fn a_folder_needs_an_id_and_a_backdrop() {
        let dir = tempfile::tempdir().unwrap();
        let id = "0743b15a-3c32-48c8-ad58-cb325350befa";
        assert_eq!(source(dir.path()), None);
        let nfo = format!(
            "<artist><musicBrainzArtistID> {} </musicBrainzArtistID></artist>",
            id.to_uppercase()
        );
        std::fs::write(dir.path().join("artist.nfo"), nfo).unwrap();
        std::fs::write(dir.path().join("folder.jpg"), b"x").unwrap();
        std::fs::write(dir.path().join("backdrop-old.jpg"), b"x").unwrap();
        assert_eq!(source(dir.path()), None, "folder.jpg is the portrait");
        std::fs::write(dir.path().join("backdrop2.jpg"), b"x").unwrap();
        std::fs::write(dir.path().join("Backdrop1.JPG"), b"x").unwrap();
        let s = source(dir.path()).unwrap();
        assert_eq!(
            (s.id.as_str(), s.picture),
            (id, dir.path().join("Backdrop1.JPG"))
        );
    }

    #[test]
    fn the_log_says_what_is_still_to_come() {
        assert_eq!(Report::default().summary(), None);
        let r = Report {
            sent: vec!["AFI".into()],
            ..Default::default()
        };
        assert_eq!(r.summary().unwrap(), "Zune: 1 artist picture(s) sent");
        let r = Report {
            waiting: 3,
            ..Default::default()
        };
        assert!(r
            .summary()
            .unwrap()
            .contains("0 artist picture(s) sent, 3 to come"));
    }

    #[test]
    fn pictures_the_zune_took_are_remembered_for_each_zune() {
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        assert!(cat.zune_pictures("a").is_empty());
        let ids: HashSet<String> = ["x".to_string(), "y".to_string()].into();
        cat.set_zune_pictures("a", &ids).unwrap();
        assert_eq!(cat.zune_pictures("a"), ids);
        assert!(cat.zune_pictures("b").is_empty());
        cat.set_zune_pictures("a", &HashSet::new()).unwrap();
        assert!(cat.zune_pictures("a").is_empty());
    }

    #[test]
    fn a_picture_is_made_as_wide_as_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("backdrop.png");
        image::RgbImage::new(1920, 1080).save(&p).unwrap();
        let small = image::load_from_memory(&picture_jpeg(&p).unwrap()).unwrap();
        assert_eq!((small.width(), small.height()), (480, 270));
    }
}
