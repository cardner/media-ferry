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

use super::artist_find::Finder;
use super::artist_net::{Net, Pictures};
use super::device::{self, parse_prop_list, AnyValue, Model, Session, ZuneError};
use crate::catalog::{Catalog, FileRow};
use crate::library::Library;
use crate::storage::target::Target;
use crate::util::ProgressFn;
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
/// After each restart the HD looks up its next few artists in the alphabet,
/// also the ones with no id or with a picture already.
const PER_RESTART: usize = 5;
/// Links in a row that break before giving up.
const MOST_BREAKS: usize = 3;

/// What the library knows about an artist's picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// MusicBrainz id, lowercase.
    pub id: String,
    pub picture: PathBuf,
}

/// The id in the folder's `artist.nfo` and its backdrop, when it has both.
pub fn source(dir: &Path) -> Option<Source> {
    let id = library_id(dir)?;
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

/// The id in the folder's `artist.nfo`.
fn library_id(dir: &Path) -> Option<String> {
    let nfo = std::fs::read(dir.join("artist.nfo")).ok()?;
    id_in(&String::from_utf8_lossy(&nfo))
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
    /// with their JPEGs. The ids whose picture it took go in `sent`, also when
    /// the link breaks.
    pub(super) fn serve_pictures(
        &mut self,
        pictures: Pictures,
        limit: Duration,
        sent: &mut Vec<String>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), ZuneError> {
        let mut net = Net::new(pictures);
        let r = self.run_link(&mut net, limit, progress);
        *sent = net.sent;
        r
    }

    fn run_link(
        &mut self,
        net: &mut Net,
        limit: Duration,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), ZuneError> {
        let mut quiet = |_: usize| {};
        self.transact(0x922F, &[], None, &mut quiet)?;
        let mut open = vec![0u8; 260];
        open[..4].copy_from_slice(&[0x02, 0x52, 0xC0, 0x00]);
        self.transact(0x922B, &[3, 1, 0], Some(&open), &mut quiet)?;
        self.transact(0x9230, &[1], None, &mut quiet)?;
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
        Ok(())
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
    /// How often the HD was restarted for them.
    pub restarts: usize,
    /// What ended it early.
    pub problem: Option<String>,
    /// Pictures downloaded now, and artists the sites have none of.
    pub downloaded: usize,
    pub not_found: usize,
    pub download_problem: Option<String>,
    /// fanart.tv was not asked, for lack of a key.
    pub no_key: bool,
    /// Artists with no picture and no id to look one up by.
    pub no_id: usize,
}

impl Report {
    /// What the downloads brought, when any were tried.
    pub fn download_summary(&self) -> Option<String> {
        if self.downloaded + self.not_found == 0 && self.download_problem.is_none() {
            return None;
        }
        let mut s = format!("Zune: {} artist picture(s) downloaded", self.downloaded);
        if self.not_found > 0 {
            s += &format!(", none found for {} artist(s)", self.not_found);
            if self.no_key {
                s += " (a free fanart.tv key in Settings may find more)";
            }
        }
        if self.no_id > 0 {
            s += &format!(", {} have no MusicBrainz id", self.no_id);
        }
        if let Some(e) = &self.download_problem {
            s += &format!("; {e}");
        }
        Some(s)
    }

    pub fn summary(&self) -> Option<String> {
        if self.sent.is_empty() && self.waiting == 0 {
            return None;
        }
        let mut s = format!("Zune: {} artist picture(s) sent", self.sent.len());
        if self.restarts > 0 {
            s += &format!(", restarting it {} time(s)", self.restarts);
        }
        if self.waiting > 0 {
            s += &format!(", {} still to come", self.waiting);
            s += &match &self.problem {
                Some(e) => format!(" (stopped: {e}); the next sync goes on from there"),
                None => ": the HD did not ask for them".into(),
            };
        }
        Some(s)
    }
}

/// What `read` finds in an artist's folder in the library, or else in a folder
/// with its name that holds a track on the Zune (`rels`, library paths).
fn find<T>(
    library: &Library,
    name: &str,
    rels: &[String],
    read: impl Fn(&Path) -> Option<T>,
) -> Option<T> {
    let read = |dir: &Path| {
        let dir = dir.to_string_lossy();
        library.folders().iter().find_map(|folder| {
            let dir = crate::storage::join(folder, &[&dir]);
            read(&crate::storage::on_disk(Path::new(&dir)))
        })
    };
    if !name.contains(['/', '\\']) {
        if let Some(s) = read(Path::new(name)) {
            return Some(s);
        }
    }
    let safe = super::objects::safe_name(name);
    read(Path::new(&safe)).or_else(|| {
        rels.iter()
            .flat_map(|r| Path::new(r).ancestors().skip(1))
            .find(|dir| {
                dir.file_name().is_some_and(|f| {
                    let f = f.to_string_lossy();
                    f.eq_ignore_ascii_case(name) || f.eq_ignore_ascii_case(&safe)
                })
            })
            .and_then(read)
    })
}

/// An artist's name as compared between the Zune and the tags.
fn plain(name: &str) -> String {
    let n = super::objects::zune_text(name).trim().to_lowercase();
    n.replace('\u{2019}', "'")
}

/// The id in the tags of this artist's tracks on the Zune. `rows` are those
/// tracks in the library.
fn tagged_id(library: &Library, name: &str, rows: &[FileRow]) -> Option<String> {
    let name = plain(name);
    let is = |s: &str| plain(s) == name;
    rows.iter()
        .filter(|r| is(&r.album_artist) || is(&r.artist))
        .take(3)
        .find_map(|r| {
            let path = crate::storage::on_disk(Path::new(&library.path(r.folder, &r.rel)));
            let (album_artist, artist) = crate::ipod::tags::artist_ids(&path);
            let by_album = album_artist.filter(|_| is(&r.album_artist));
            by_album.or(artist.filter(|_| is(&r.artist)))
        })
        .filter(|id| guid(id).is_some())
}

/// Gives the artists on a Zune HD their ids and hands over the pictures it asks
/// for, restarting the HD until it has them all: it asks for a few after each
/// restart, about a minute apiece. So this comes last in a sync. With `finder`,
/// pictures the library lacks are downloaded first. Does nothing on a
/// classic Zune, which has no artist pictures.
pub fn sync(
    on: &Target,
    key_setting: &str,
    library: &Library,
    finder: Option<&Finder>,
    cat: &mut Catalog,
    progress: ProgressFn,
) -> Result<Report, String> {
    let root = on.folder();
    let mut report = Report::default();
    let (Some(serial), Some(Model::Hd)) = (device::serial_of(root), device::model(root)) else {
        return Ok(report);
    };
    let keys = super::keys::load(key_setting).map_err(|e| e.to_string())?;
    let open = || Session::open(serial, Some(&keys)).map_err(|e| e.to_string());
    let mut session = open()?;
    let on_zune = session.artists().map_err(|e| e.to_string())?;
    // enough restarts to go past every artist once, and one to spare
    let whole_round = on_zune.len().div_ceil(PER_RESTART) + 1;
    let mut taken = cat.zune_pictures(serial);
    let rels: Vec<String> = cat
        .zune_objects(serial)
        .into_values()
        .map(|o| o.rel.replace('\\', "/"))
        .collect();
    let mut offered: Vec<(Source, String)> = Vec::new();
    let mut sources: Vec<(OnZune, Source)> = Vec::new();
    let mut without: Vec<(OnZune, String)> = Vec::new();
    let mut rows: Option<Vec<FileRow>> = None;
    for a in on_zune {
        if let Some(src) = find(library, &a.name, &rels, source) {
            sources.push((a, src));
        } else if finder.is_some() {
            let id = find(library, &a.name, &rels, library_id).or_else(|| {
                let rows = rows.get_or_insert_with(|| {
                    let on: HashSet<String> =
                        rels.iter().map(|r| crate::storage::fold_rel(r)).collect();
                    let mut all = library.rows(cat);
                    all.retain(|r| on.contains(&crate::storage::fold_rel(&r.rel)));
                    all
                });
                tagged_id(library, &a.name, rows)
            });
            match id {
                Some(id) => without.push((a, id)),
                None => report.no_id += 1,
            }
        }
    }
    if let Some(finder) = finder {
        let mut ids: Vec<String> = without
            .iter()
            .map(|(_, id)| id.clone())
            .filter(|id| finder.saved(id).is_none() && !finder.known_none(id))
            .collect();
        ids.sort();
        ids.dedup();
        if !ids.is_empty() {
            // the Zune isn't kept waiting on the internet
            drop(session);
            let found = finder.fetch(&ids, &mut |n| {
                progress(
                    "Zune: looking for artist pictures",
                    n as u64,
                    ids.len() as u64,
                )
            });
            report.downloaded = found.downloaded;
            report.not_found = found.none;
            report.download_problem = found.problem;
            report.no_key = !finder.has_key();
            session = open()?;
        }
        for (a, id) in without {
            if let Some(picture) = finder.saved(&id) {
                sources.push((a, Source { id, picture }));
            }
        }
    }
    for (a, src) in sources {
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
    let left = |taken: &HashSet<String>| -> HashSet<String> {
        offered
            .iter()
            .map(|(s, _)| s.id.clone())
            .filter(|id| !taken.contains(id))
            .collect()
    };
    // artists the HD never asked for, however often it was restarted: not
    // worth restarting it for again until there is another one
    let ignored_key = format!("{serial}:ignored");
    let ignored = cat.zune_pictures(&ignored_key);
    let mut waiting = left(&taken);
    let mut empty = 0;
    let mut breaks = 0;
    let mut first = true;
    let mut session = Some(session);
    while !waiting.is_empty() {
        if !first {
            if waiting.is_subset(&ignored) {
                break;
            }
            if empty >= whole_round {
                cat.set_zune_pictures(&ignored_key, &waiting)
                    .map_err(|e| e.to_string())?;
                break;
            }
            let label = format!(
                "Zune: restarting it for artist pictures, {} to come",
                waiting.len()
            );
            progress(&label, 0, 0);
            let back = match session.take() {
                Some(s) => s.restart(),
                None => device::wait_until_back(serial),
            };
            match back.map_err(|e| e.to_string()).and_then(|()| open()) {
                Ok(s) => session = Some(s),
                Err(e) => {
                    report.problem = Some(e);
                    break;
                }
            }
            report.restarts += 1;
        }
        let mut sent = Vec::new();
        if let Some(s) = &mut session {
            match serve_round(s, &offered, waiting.len(), &mut sent, progress) {
                Ok(()) => breaks = 0,
                Err(e) => {
                    // it can drop off USB once more after a restart
                    session = None;
                    breaks += 1;
                    if breaks == MOST_BREAKS {
                        report.problem = Some(e.to_string());
                    }
                }
            }
        }
        let before = waiting.len();
        taken.extend(sent.iter().cloned());
        cat.set_zune_pictures(serial, &taken)
            .map_err(|e| e.to_string())?;
        waiting = left(&taken);
        if waiting.len() < before {
            empty = 0;
        } else if !first {
            empty += 1;
        }
        first = false;
        for (s, name) in &offered {
            if sent.contains(&s.id) && !report.sent.contains(name) {
                report.sent.push(name.clone());
            }
        }
        if report.problem.is_some() {
            break;
        }
    }
    report.waiting = waiting.len();
    Ok(report)
}

/// One link to the HD, when it has something to look up: the ids it took a
/// picture for go in `sent`.
fn serve_round(
    session: &mut Session,
    offered: &[(Source, String)],
    waiting: usize,
    sent: &mut Vec<String>,
    progress: ProgressFn,
) -> Result<(), ZuneError> {
    if !session.wants_to_look_up()? {
        return Ok(());
    }
    let pictures: Pictures = offered
        .iter()
        .map(|(s, _)| {
            let path = s.picture.clone();
            let make: Box<dyn Fn() -> Option<Vec<u8>>> = Box::new(move || picture_jpeg(&path));
            (s.id.clone(), make)
        })
        .collect();
    progress(
        &format!("Zune: sending artist pictures, {waiting} to come"),
        0,
        0,
    );
    session.serve_pictures(pictures, Duration::from_secs(60), sent, &mut |n| {
        progress(
            &format!(
                "Zune: sending artist pictures, {} to come",
                waiting.saturating_sub(n)
            ),
            0,
            0,
        )
    })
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
            .contains("0 artist picture(s) sent, 3 still to come"));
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
    fn an_artist_deeper_in_the_library_is_found_by_its_tracks() {
        let lib = tempfile::tempdir().unwrap();
        let dir = lib.path().join("MUSIC/AFI");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "1c3919b2-43ca-4a4a-935d-9d50135ec0ef";
        let nfo = format!("<musicBrainzArtistID>{id}</musicBrainzArtistID>");
        std::fs::write(dir.join("artist.nfo"), nfo).unwrap();
        std::fs::write(dir.join("backdrop.jpg"), b"x").unwrap();
        assert_eq!(
            find(
                &Library::one(lib.path().to_str().unwrap()),
                "AFI",
                &[],
                source
            ),
            None
        );
        // in the second of two folders, when the first has no picture
        let first = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(first.path().join("AFI")).unwrap();
        let folders = [first.path().to_path_buf(), lib.path().join("MUSIC")];
        let both = Library::new(folders.map(|f| f.to_string_lossy().into_owned()));
        assert_eq!(find(&both, "AFI", &[], source).unwrap().id, id);
        let rels = ["MUSIC/AFI/Decemberunderground/01 x.flac".to_string()];
        assert_eq!(
            find(
                &Library::one(lib.path().to_str().unwrap()),
                "afi",
                &rels,
                source
            )
            .unwrap()
            .id,
            id
        );
        assert_eq!(
            find(
                &Library::one(lib.path().to_str().unwrap()),
                "Other",
                &rels,
                source
            ),
            None
        );
    }

    #[test]
    fn an_id_comes_from_the_tags_of_the_artists_own_tracks() {
        use lofty::config::WriteOptions;
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};
        let lib = tempfile::tempdir().unwrap();
        let (a, b) = (
            "945d3b69-0000-4000-8000-000000000001",
            "149326c2-0000-4000-8000-000000000002",
        );
        let song = |rel: &str, album_artist: &str, artist: &str, ids: (&str, &str)| {
            // a silent WAV: 44-byte header and a few samples
            let mut wav = b"RIFF\x34\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
            wav.extend(44100u32.to_le_bytes());
            wav.extend(88200u32.to_le_bytes());
            wav.extend(b"\x02\0\x10\0data\x10\0\0\0");
            wav.extend([0; 16]);
            let path = lib.path().join(rel);
            std::fs::write(&path, wav).unwrap();
            let mut tag = Tag::new(TagType::Id3v2);
            assert!(tag.insert_text(ItemKey::MusicBrainzReleaseArtistId, ids.0.into()));
            assert!(tag.insert_text(ItemKey::MusicBrainzArtistId, ids.1.into()));
            tag.save_to_path(&path, WriteOptions::default()).unwrap();
            FileRow {
                rel: rel.into(),
                album_artist: album_artist.into(),
                artist: artist.into(),
                ..Default::default()
            }
        };
        let both = format!("{a}/{b}");
        let rows = [
            song("1.wav", "Joyce Manor", "Joyce Manor feat. X", (a, &both)),
            song("2.wav", "Various Artists", "Liz\u{2019}s", (a, b)),
            song("3.wav", "Duo", "Duo", (&both, &both)),
        ];
        let id = |name: &str| tagged_id(&Library::one(lib.path().to_str().unwrap()), name, &rows);
        assert_eq!(id("joyce manor").as_deref(), Some(a));
        assert_eq!(id("Liz's").as_deref(), Some(b), "the track's artist");
        assert_eq!(id("Duo"), None, "two ids: whose is whose?");
        assert_eq!(id("Nobody"), None);
    }

    #[test]
    fn the_log_says_what_was_downloaded() {
        assert_eq!(Report::default().download_summary(), None);
        let r = Report {
            downloaded: 8,
            not_found: 16,
            no_key: true,
            no_id: 1,
            ..Default::default()
        };
        assert_eq!(
            r.download_summary().unwrap(),
            "Zune: 8 artist picture(s) downloaded, none found for 16 artist(s) (a free fanart.tv key in Settings may find more), 1 have no MusicBrainz id"
        );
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
