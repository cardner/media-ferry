//! Finds podcasts by name in Apple's directory and, with a key, in Podcast
//! Index, which also has podcasts Apple does not list. The search words go to
//! both; adding by address or OPML contacts neither. Apple allows about 20
//! searches a minute, so search on ⏎, not on each letter.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;
use sha1::{Digest, Sha1};

use super::http;
use crate::util::clock;

const APPLE: &str = "https://itunes.apple.com/search";
const INDEX: &str = "https://api.podcastindex.org/api/1.0/search/byterm";
const RESULTS: usize = 25;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub author: String,
    pub feed_url: String,
    pub genre: String,
    /// Address of its cover, at the smallest size that is enough.
    pub image: String,
    pub episodes: u32,
    /// The newest episode, `2026-11-03`; empty when not given.
    pub latest: String,
    /// Its number in Apple's directory; 0 when not known.
    pub apple_id: u64,
    /// Podcast Index's answer, not Apple's.
    pub from_index: bool,
}

/// What a search found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// Why one of the two directories is missing from it; empty when none is.
    pub trouble: String,
}

/// Podcast Index, with the user's own key and secret: its terms don't let an
/// open source app carry one.
struct Index {
    base: String,
    key: String,
    secret: String,
}

/// Remembers this session's answers.
pub struct Directory {
    apple: String,
    index: Option<Index>,
    seen: HashMap<String, Found>,
}

impl Directory {
    /// `index`: a Podcast Index key and secret. Without them only Apple is
    /// searched.
    pub fn new(index: Option<(String, String)>) -> Self {
        Self {
            apple: APPLE.into(),
            index: index.map(|(key, secret)| Index {
                base: INDEX.into(),
                key,
                secret,
            }),
            seen: HashMap::new(),
        }
    }

    /// Who hears the search words.
    pub fn names(&self) -> &'static str {
        match self.index {
            Some(_) => "Apple and Podcast Index",
            None => "Apple",
        }
    }

    /// Fails only when no directory answered.
    pub fn search(&mut self, words: &str) -> Result<Found, String> {
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        if words.is_empty() {
            return Ok(Found::default());
        }
        let key = words.to_lowercase();
        if let Some(found) = self.seen.get(&key) {
            return Ok(found.clone());
        }
        let (apple, index) = std::thread::scope(|scope| {
            let index = self
                .index
                .as_ref()
                .map(|index| scope.spawn(|| index.search(&words, RESULTS)));
            let apple = search_apple(&self.apple, &words);
            let index = index.map(|job| {
                job.join().unwrap_or(Err(
                    "Podcast Index sent an answer that broke the search".into()
                ))
            });
            (apple, index)
        });
        let found = match (apple, index) {
            (Ok(hits), None) => Found {
                hits,
                trouble: String::new(),
            },
            (Ok(apple), Some(Ok(index))) => Found {
                hits: merge(&key, apple, index),
                trouble: String::new(),
            },
            // not remembered, so searching again asks the missing one again
            (Ok(hits), Some(Err(trouble))) | (Err(trouble), Some(Ok(hits))) => {
                return Ok(Found { hits, trouble })
            }
            (Err(e), None) => return Err(e),
            (Err(a), Some(Err(i))) => return Err(format!("{a}; {i}")),
        };
        self.seen.insert(key, found.clone());
        Ok(found)
    }
}

/// Both directories' answers as one list: Apple's, exact names first, then
/// those Apple does not have. Podcast Index's own exact names come right after
/// Apple's best answer, never above it: anyone can name a feed after a famous
/// podcast, and it lists many such feeds.
fn merge(words: &str, mut apple: Vec<Hit>, index: Vec<Hit>) -> Vec<Hit> {
    let exact = |h: &Hit| h.title.to_lowercase() == words;
    let name = |h: &Hit| (h.title.to_lowercase(), h.author.to_lowercase());
    apple.sort_by_key(|h| !exact(h));
    let mut more: Vec<Hit> = Vec::new();
    for hit in index {
        let same = |h: &Hit| {
            (hit.apple_id != 0 && h.apple_id == hit.apple_id)
                || http::same_key(&h.feed_url) == http::same_key(&hit.feed_url)
                || (!hit.author.is_empty() && name(h) == name(&hit))
        };
        // one without episodes is an abandoned copy
        if hit.episodes > 0 && !apple.iter().chain(&more).any(same) {
            more.push(hit);
        }
    }
    let best = apple.iter().filter(|h| exact(h)).count().max(1);
    let rest = apple.split_off(best.min(apple.len()));
    let (named, others): (Vec<Hit>, Vec<Hit>) = more.into_iter().partition(exact);
    apple
        .into_iter()
        .chain(named)
        .chain(rest)
        .chain(others)
        .collect()
}

fn search_apple(base: &str, words: &str) -> Result<Vec<Hit>, String> {
    let url = url::Url::parse_with_params(
        base,
        [
            ("media", "podcast"),
            ("entity", "podcast"),
            ("limit", &RESULTS.to_string()),
            ("term", words),
        ],
    )
    .map_err(|e| e.to_string())?;
    let got = http::get(url.as_str(), &[], Some(TIMEOUT)).map_err(|e| {
        if e.contains("403") || e.contains("429") {
            "Apple is limiting searches: wait a minute, or add by address".into()
        } else {
            format!("could not search Apple: {e}")
        }
    })?;
    let json: Value = got
        .response
        .into_json()
        .map_err(|_| "Apple sent an answer that could not be read")?;
    Ok(read(&json))
}

/// Podcast Index said no to the key or secret.
const REFUSED: &str = "Podcast Index refused the key or secret";

impl Index {
    fn search(&self, words: &str, max: usize) -> Result<Vec<Hit>, String> {
        let url =
            url::Url::parse_with_params(&self.base, [("q", words), ("max", &max.to_string())])
                .map_err(|e| e.to_string())?;
        let date = clock::secs().to_string();
        let proof = Sha1::digest(format!("{}{}{date}", self.key, self.secret));
        let proof = format!("{proof:x}");
        let headers = [
            ("X-Auth-Key", self.key.as_str()),
            ("X-Auth-Date", &date),
            ("Authorization", &proof),
        ];
        let got = http::get(url.as_str(), &headers, Some(TIMEOUT)).map_err(|e| {
            if e.contains("401") || e.contains("403") {
                // it takes a request only within 3 minutes of its own clock
                format!("{REFUSED}: check both, and this computer's clock")
            } else {
                format!("could not search Podcast Index: {e}")
            }
        })?;
        let json: Value = got
            .response
            .into_json()
            .map_err(|_| "Podcast Index sent an answer that could not be read")?;
        Ok(read_index(&json))
    }
}

/// Tries a key and secret. True: they work. False: the server could not be
/// asked, for the reason given. An error: it refused them.
pub fn check_index(key: String, secret: String) -> Result<(bool, String), String> {
    let index = Index {
        base: INDEX.into(),
        key,
        secret,
    };
    match index.search("podcast", 1) {
        Ok(_) => Ok((true, String::new())),
        Err(e) if e.starts_with(REFUSED) => Err(e),
        Err(e) => Ok((false, e)),
    }
}

fn read_index(json: &Value) -> Vec<Hit> {
    let text = |v: &Value, k: &str| super::plain_text(v[k].as_str().unwrap_or(""));
    json["feeds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["dead"].as_u64().unwrap_or(0) == 0)
        .filter_map(|f| {
            Some(Hit {
                feed_url: http::clean_url(f["url"].as_str()?).ok()?,
                title: text(f, "title"),
                author: text(f, "author"),
                genre: f["categories"]
                    .as_object()
                    .and_then(|c| c.values().next()?.as_str())
                    .unwrap_or("")
                    .into(),
                image: ["artwork", "image"]
                    .iter()
                    .find_map(|k| f[*k].as_str().filter(|u| !u.is_empty()))
                    .unwrap_or("")
                    .into(),
                episodes: f["episodeCount"].as_u64().unwrap_or(0) as u32,
                latest: ["newestItemPubdate", "newestItemPublishTime"]
                    .iter()
                    .find_map(|k| f[*k].as_i64().filter(|t| *t > 0))
                    .map(|t| {
                        let (y, m, d) = crate::util::format::civil(t);
                        format!("{y}-{m:02}-{d:02}")
                    })
                    .unwrap_or_default(),
                apple_id: f["itunesId"].as_u64().unwrap_or(0),
                from_index: true,
            })
        })
        .collect()
}

fn read(json: &Value) -> Vec<Hit> {
    let text = |v: &Value, k: &str| super::plain_text(v[k].as_str().unwrap_or(""));
    json["results"]
        .as_array()
        .into_iter()
        .flatten()
        // a few entries have no public feed: nothing to follow
        .filter_map(|r| {
            Some(Hit {
                feed_url: http::clean_url(r["feedUrl"].as_str()?).ok()?,
                title: text(r, "collectionName"),
                author: text(r, "artistName"),
                genre: text(r, "primaryGenreName"),
                image: ["artworkUrl100", "artworkUrl600", "artworkUrl60"]
                    .iter()
                    .find_map(|k| r[*k].as_str())
                    .unwrap_or("")
                    .into(),
                episodes: r["trackCount"].as_u64().unwrap_or(0) as u32,
                latest: r["releaseDate"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(10)
                    .collect(),
                apple_id: r["collectionId"].as_u64().unwrap_or(0),
                from_index: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::testserver::{response, serve};
    use super::*;

    fn directory(base: &str, with_index: bool) -> Directory {
        Directory {
            apple: format!("{base}/apple"),
            index: with_index.then(|| Index {
                base: format!("{base}/index"),
                key: "KEY".into(),
                secret: "S3CRET".into(),
            }),
            seen: HashMap::new(),
        }
    }

    const APPLE_TIDE: &[u8] = br#"{"results":[
        {"collectionName":"Tide Tables","feedUrl":"https://t.example/rss","collectionId":7},
        {"collectionName":"Low Tide","artistName":"Ann","feedUrl":"https://low.example/rss","collectionId":8}]}"#;
    const INDEX_TIDE: &[u8] = br#"{"status":"true","feeds":[
        {"title":"Tide Tables","url":"https://moved.example/rss","itunesId":7},
        {"title":"Low Tide","url":"http://low.example/rss/","itunesId":null},
        {"title":"Gone Tide","url":"https://gone.example/rss","dead":1},
        {"title":"High Tide","url":"https://high.example/rss","dead":0,"episodeCount":3},
        {"title":"Neap Tide","url":"https://neap.example/rss","episodeCount":0},
        {"title":"low tide","author":"ANN","url":"https://copy.example/rss","episodeCount":3},
        {"title":"Tide","author":null,"url":"https://tide.example/rss","artwork":"","image":"https://i.example/1.jpg",
         "episodeCount":19,"newestItemPubdate":1546399813,"categories":{"104":"Tv","105":"Film"},"itunesId":null}]}"#;

    #[test]
    fn both_directories_make_one_list() {
        let (base, _) = serve(|path, head| {
            if path.starts_with("/apple") {
                return response("200 OK", &[], APPLE_TIDE);
            }
            let head = head.to_lowercase();
            let value = |name: &str| {
                head.lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map_or(String::new(), |v| v.trim().to_string())
            };
            let date = value("x-auth-date:");
            let proof = format!("{:x}", Sha1::digest(format!("KEYS3CRET{date}")));
            if value("x-auth-key:") == "key" && value("authorization:") == proof {
                response("200 OK", &[], INDEX_TIDE)
            } else {
                response("401 Unauthorized", &[], b"no")
            }
        });
        let found = directory(&base, true).search("tide").unwrap();
        assert_eq!(found.trouble, "");
        let titles: Vec<&str> = found.hits.iter().map(|h| h.title.as_str()).collect();
        // Apple's best stays on top; each podcast once, by number, address or
        // name and author
        assert_eq!(titles, ["Tide Tables", "Tide", "Low Tide", "High Tide"]);
        let tide = &found.hits[1];
        assert!(tide.from_index && !found.hits[0].from_index);
        assert_eq!(tide.latest, "2019-01-02");
        assert_eq!((tide.episodes, tide.genre.as_str()), (19, "Tv"));
        assert_eq!(tide.image, "https://i.example/1.jpg");
    }

    #[test]
    fn one_directory_failing_leaves_the_other() {
        let (base, seen) = serve(|path, _| match path.starts_with("/apple") {
            true => response("200 OK", &[], APPLE_TIDE),
            false => response("401 Unauthorized", &[], b"no"),
        });
        let mut dir = directory(&base, true);
        let found = dir.search("tide").unwrap();
        assert_eq!(found.hits.len(), 2);
        assert!(found.trouble.starts_with(REFUSED), "{}", found.trouble);
        dir.search("tide").unwrap();
        assert_eq!(seen.lock().unwrap().len(), 4, "asked again");

        let (base, _) = serve(|path, _| match path.starts_with("/apple") {
            true => response("403 Forbidden", &[], b""),
            false => response("200 OK", &[], INDEX_TIDE),
        });
        let found = directory(&base, true).search("tide").unwrap();
        assert_eq!(found.hits.len(), 6);
        assert!(found.trouble.contains("Apple is limiting"));

        let (base, _) = serve(|_, _| response("500 Oops", &[], b""));
        let e = directory(&base, true).search("tide").unwrap_err();
        assert!(e.contains("Apple") && e.contains("Podcast Index"), "{e}");
        assert!(!e.contains("KEY") && !e.contains("S3CRET"), "{e}");
    }

    #[test]
    fn searches_once_and_skips_podcasts_without_a_feed() {
        let (base, seen) = serve(|_, _| {
            response("200 OK", &[], br#"{"resultCount":2,"results":[
                {"collectionName":"Salt & Tide","artistName":"Dara Finch","feedUrl":"https://salt.example/rss",
                 "trackCount":41,"releaseDate":"2026-11-03T06:00:00Z","primaryGenreName":"History",
                 "artworkUrl60":"https://a.example/60.jpg","artworkUrl100":"https://a.example/100.jpg"},
                {"collectionName":"Subscribers only"}]}"#)
        });
        let mut dir = directory(&base, false);
        let hits = dir.search("salt & tide").unwrap().hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].episodes, hits[0].latest.as_str()),
            (41, "2026-11-03")
        );
        assert_eq!(hits[0].image, "https://a.example/100.jpg");
        assert_eq!(dir.search("  Salt &  Tide ").unwrap().hits, hits);
        assert!(dir.search("  ").unwrap().hits.is_empty());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("term=salt+%26+tide"), "{}", seen[0]);
    }

    #[test]
    #[ignore = "uses the network"]
    fn searches_apple() {
        for hit in Directory::new(None).search("history").unwrap().hits {
            println!("{hit:?}");
        }
    }

    /// `MF_SEARCH="one;another"`: what both directories make of them, with
    /// the key and secret saved in Settings.
    #[test]
    #[ignore = "uses the network and the saved Podcast Index key"]
    fn searches_both() {
        let keys = crate::credentials::Credentials::load().podcastindex();
        println!("key and secret saved: {}", keys.is_some());
        let mut dir = Directory::new(keys);
        for words in std::env::var("MF_SEARCH").unwrap_or_default().split(';') {
            let start = std::time::Instant::now();
            let found = dir.search(words).unwrap();
            println!("== {words} ({:?}) {}", start.elapsed(), found.trouble);
            for h in &found.hits {
                let from = if h.from_index { "index" } else { "apple" };
                let art = if h.image.is_empty() { "no art" } else { "" };
                println!(
                    "{from} | {} | {} | {} ep | {} | {} {art}",
                    h.title, h.author, h.episodes, h.latest, h.genre
                );
            }
        }
    }

    #[test]
    fn a_limit_is_explained() {
        let (base, _) = serve(|_, _| response("403 Forbidden", &[], b""));
        let mut dir = directory(&base, false);
        assert!(dir.search("x").unwrap_err().contains("limiting"));
    }
}
