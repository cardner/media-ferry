//! Pictures for artists the library has none for, downloaded by MusicBrainz id
//! from fanart.tv (with the user's key) and TheAudioDB. Only the id is sent.
//!
//! They are kept in Media Ferry's data folder as `<id>.jpg`; the library is
//! never written to. An artist nobody has a picture of gets a `<id>.none`
//! naming the sites asked, and is looked up again after [`AGAIN`], or once
//! there is a key for a site not asked before.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const AGAIN: Duration = Duration::from_secs(30 * 24 * 3600);
/// TheAudioDB's free key allows 30 questions a minute.
const PAUSE: Duration = Duration::from_millis(2100);
const LARGEST: u64 = 20 << 20;
/// Failures in a row (no internet, a site down) before giving up.
const MOST_FAILURES: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The site turned the key down.
    Key,
    Other(String),
}

/// Fetches a page: `None` when there is none (404). The second argument is the
/// key for fanart.tv.
type Get<'a> = &'a dyn Fn(&str, Option<&str>) -> Result<Option<Vec<u8>>, Failure>;

/// Where downloaded pictures are, and the fanart.tv key if there is one.
#[derive(Debug, Clone)]
pub struct Finder {
    dir: PathBuf,
    key: Option<String>,
}

/// What `fetch` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub downloaded: usize,
    /// Artists no site has a picture of.
    pub none: usize,
    pub problem: Option<String>,
}

impl Finder {
    pub fn new(fanart_key: &str) -> Self {
        Self::at(
            crate::paths::data_root().join(".sony-sync/artist-pictures"),
            fanart_key,
        )
    }

    fn at(dir: PathBuf, fanart_key: &str) -> Self {
        let key = Some(fanart_key.trim().to_string()).filter(|k| !k.is_empty());
        Finder { dir, key }
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// The picture downloaded for this artist. `id` is a checked UUID.
    pub fn saved(&self, id: &str) -> Option<PathBuf> {
        Some(self.dir.join(format!("{id}.jpg"))).filter(|p| p.is_file())
    }

    /// Whether the sites were asked lately and had none.
    pub fn known_none(&self, id: &str) -> bool {
        let p = self.dir.join(format!("{id}.none"));
        let fresh = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().map_or(true, |age| age < AGAIN));
        fresh
            && (self.key.is_none()
                || std::fs::read_to_string(&p).is_ok_and(|s| s.contains("fanart")))
    }

    /// Downloads pictures for these artist ids.
    pub fn fetch(&self, ids: &[String], progress: &mut dyn FnMut(usize)) -> Found {
        self.fetch_with(ids, &get, PAUSE, progress)
    }

    fn fetch_with(
        &self,
        ids: &[String],
        get: Get,
        pause: Duration,
        progress: &mut dyn FnMut(usize),
    ) -> Found {
        let mut out = Found::default();
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            out.problem = Some(format!("no folder for them: {e}"));
            return out;
        }
        let mut key = self.key.as_deref();
        let mut failures = 0;
        for (i, id) in ids.iter().enumerate() {
            progress(i);
            if i > 0 {
                std::thread::sleep(pause);
            }
            let mut picture = None;
            if let Some(k) = key {
                match fanart(id, k, get) {
                    Ok(p) => picture = p,
                    Err(Failure::Key) => {
                        out.problem = Some("fanart.tv refused the key in Settings".into());
                        key = None;
                    }
                    Err(Failure::Other(e)) => {
                        failures += 1;
                        out.problem = Some(e);
                        if failures == MOST_FAILURES {
                            break;
                        }
                        continue;
                    }
                }
            }
            if picture.is_none() {
                picture = match audiodb(id, get) {
                    Ok(p) => p,
                    Err(e) => {
                        failures += 1;
                        out.problem = Some(match e {
                            Failure::Key => "TheAudioDB refused the question".into(),
                            Failure::Other(e) => e,
                        });
                        if failures == MOST_FAILURES {
                            break;
                        }
                        continue;
                    }
                };
            }
            failures = 0;
            let none = self.dir.join(format!("{id}.none"));
            let saved = match picture {
                Some(jpeg) => {
                    out.downloaded += 1;
                    let _ = std::fs::remove_file(&none);
                    save(&self.dir.join(format!("{id}.jpg")), &jpeg)
                }
                None => {
                    out.none += 1;
                    let asked = if key.is_some() {
                        "theaudiodb fanart"
                    } else {
                        "theaudiodb"
                    };
                    save(&none, asked.as_bytes())
                }
            };
            if let Err(e) = saved {
                out.problem = Some(format!("not saved: {e}"));
                break;
            }
        }
        out
    }
}

/// Written whole or not at all.
fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, path)
}

fn fanart(id: &str, key: &str, get: Get) -> Result<Option<Vec<u8>>, Failure> {
    let url = format!("https://webservice.fanart.tv/v3/music/{id}");
    let Some(page) = get(&url, Some(key))? else {
        return Ok(None);
    };
    let page = json(&page, "fanart.tv")?;
    // the best liked come first
    let urls = page["artistbackground"].as_array().into_iter().flatten();
    first_picture(
        urls.filter_map(|b| b["url"].as_str()).take(3),
        "fanart.tv",
        get,
    )
}

fn audiodb(id: &str, get: Get) -> Result<Option<Vec<u8>>, Failure> {
    // 123 is the site's public key for free use
    let url = format!("https://www.theaudiodb.com/api/v1/json/123/artist-mb.php?i={id}");
    let Some(page) = get(&url, None)? else {
        return Ok(None);
    };
    let page = json(&page, "TheAudioDB")?;
    let artist = &page["artists"][0];
    let fields = ["strArtistFanart", "strArtistFanart2", "strArtistFanart3"];
    first_picture(
        fields.iter().filter_map(|f| artist[*f].as_str()),
        "theaudiodb.com",
        get,
    )
}

fn json(page: &[u8], site: &str) -> Result<serde_json::Value, Failure> {
    serde_json::from_slice(page)
        .map_err(|_| Failure::Other(format!("{site} sent something unreadable")))
}

/// The first of these addresses, all on `site`, that holds a picture.
fn first_picture<'a>(
    urls: impl Iterator<Item = &'a str>,
    site: &str,
    get: Get,
) -> Result<Option<Vec<u8>>, Failure> {
    for url in urls {
        let Ok(mut url) = url::Url::parse(url) else {
            continue;
        };
        let host = url.host_str().unwrap_or_default();
        if host != site && !host.ends_with(&format!(".{site}")) {
            continue;
        }
        if url.scheme() == "http" {
            let _ = url.set_scheme("https");
        }
        if let Some(bytes) = get(url.as_str(), None)? {
            if image::load_from_memory(&bytes).is_ok() {
                return Ok(Some(bytes));
            }
        }
    }
    Ok(None)
}

fn get(url: &str, key: Option<&str>) -> Result<Option<Vec<u8>>, Failure> {
    let site = url.split('/').nth(2).unwrap_or_default();
    let mut req = ureq::get(url)
        .timeout(Duration::from_secs(20))
        .set("User-Agent", crate::podcast::http::USER_AGENT);
    if let Some(key) = key {
        req = req.set("api-key", key);
    }
    match req.call() {
        Ok(r) => {
            let mut bytes = Vec::new();
            r.into_reader()
                .take(LARGEST)
                .read_to_end(&mut bytes)
                .map_err(|e| Failure::Other(format!("{site}: {e}")))?;
            Ok(Some(bytes))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(401 | 403, _)) => Err(Failure::Key),
        Err(ureq::Error::Status(code, _)) => Err(Failure::Other(format!("{site}: HTTP {code}"))),
        Err(ureq::Error::Transport(t)) => Err(Failure::Other(format!("{site}: {}", t.kind()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const ID: &str = "0743b15a-3c32-48c8-ad58-cb325350befa";

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn run(f: &Finder, ids: &[&str], get: Get) -> Found {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        f.fetch_with(&ids, get, Duration::ZERO, &mut |_| {})
    }

    #[test]
    fn a_picture_comes_from_fanart_first_then_theaudiodb() {
        let dir = tempfile::tempdir().unwrap();
        let asked = RefCell::new(Vec::new());
        let get = |url: &str, key: Option<&str>| {
            asked.borrow_mut().push((url.to_string(), key.is_some()));
            Ok(Some(match url {
                u if u.contains("webservice.fanart.tv") => {
                    br#"{"artistbackground":[{"url":"https://evil.example/a.jpg"},{"url":"http://assets.fanart.tv/a.jpg"}]}"#.to_vec()
                }
                u if u.contains("/api/v1/") => {
                    br#"{"artists":[{"strArtistFanart":"https://r2.theaudiodb.com/b.jpg"}]}"#.to_vec()
                }
                _ => png(),
            }))
        };
        let f = Finder::at(dir.path().join("p"), " k ");
        assert_eq!(run(&f, &[ID], &get).downloaded, 1);
        assert!(f.saved(ID).is_some());
        let urls = asked.take();
        assert_eq!(
            urls[0].0,
            format!("https://webservice.fanart.tv/v3/music/{ID}")
        );
        assert!(urls[0].1, "the key goes to fanart.tv, in a header");
        assert_eq!(urls[1], ("https://assets.fanart.tv/a.jpg".into(), false));
        assert_eq!(urls.len(), 2);

        let f = Finder::at(dir.path().join("q"), "");
        assert_eq!(run(&f, &[ID], &get).downloaded, 1);
        assert!(asked
            .borrow()
            .iter()
            .all(|(u, _)| u.contains("theaudiodb.com")));
    }

    #[test]
    fn an_artist_without_one_is_not_looked_up_again_until_there_is_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let none = |_: &str, _: Option<&str>| Ok(Some(br#"{"artists":null}"#.to_vec()));
        let f = Finder::at(dir.path().into(), "");
        assert!(!f.known_none(ID));
        assert_eq!(run(&f, &[ID], &none).none, 1);
        assert!(f.known_none(ID) && f.saved(ID).is_none());
        let keyed = Finder::at(dir.path().into(), "k");
        assert!(!keyed.known_none(ID), "fanart.tv was not asked yet");
        run(&keyed, &[ID], &none);
        assert!(keyed.known_none(ID));
    }

    #[test]
    fn a_failure_is_not_taken_for_no_picture() {
        let dir = tempfile::tempdir().unwrap();
        let asked = RefCell::new(0);
        let down = |_: &str, _: Option<&str>| {
            *asked.borrow_mut() += 1;
            Err(Failure::Other("no internet".into()))
        };
        let f = Finder::at(dir.path().into(), "");
        let r = run(&f, &["a", "b", "c", "d", "e"], &down);
        assert_eq!((r.downloaded, r.none, *asked.borrow()), (0, 0, 3));
        assert_eq!(r.problem.as_deref(), Some("no internet"));
        assert!(!f.known_none("a"));

        // a bad key: TheAudioDB is still asked, and fanart.tv counts as not asked
        let refused = |_: &str, key: Option<&str>| match key {
            Some(_) => Err(Failure::Key),
            None => Ok(Some(br#"{"artists":null}"#.to_vec())),
        };
        let f = Finder::at(dir.path().into(), "bad");
        let r = run(&f, &[ID], &refused);
        assert_eq!(r.none, 1);
        assert!(r.problem.unwrap().contains("refused the key"));
        assert!(!f.known_none(ID));
    }
}
