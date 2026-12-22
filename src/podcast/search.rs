//! Finds podcasts by name in Apple's directory. The search words go to
//! Apple; adding by address or OPML never does. Apple allows about 20
//! searches a minute, so search on ⏎, not on each letter.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use super::http;

const APPLE: &str = "https://itunes.apple.com/search";
const RESULTS: usize = 25;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub author: String,
    pub feed_url: String,
    pub genre: String,
    pub episodes: u32,
    /// The newest episode, `2026-11-03`; empty when not given.
    pub latest: String,
}

/// Remembers this session's answers.
pub struct Directory {
    base: String,
    seen: HashMap<String, Vec<Hit>>,
}

impl Default for Directory {
    fn default() -> Self {
        Self {
            base: APPLE.into(),
            seen: HashMap::new(),
        }
    }
}

impl Directory {
    pub fn search(&mut self, words: &str) -> Result<Vec<Hit>, String> {
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let key = words.to_lowercase();
        if let Some(hits) = self.seen.get(&key) {
            return Ok(hits.clone());
        }
        let url = url::Url::parse_with_params(
            &self.base,
            [
                ("media", "podcast"),
                ("entity", "podcast"),
                ("limit", &RESULTS.to_string()),
                ("term", &words),
            ],
        )
        .map_err(|e| e.to_string())?;
        let got = http::get(url.as_str(), &[], Some(Duration::from_secs(20))).map_err(|e| {
            if e.contains("403") || e.contains("429") {
                "Apple is limiting searches: wait a minute, or add by address".into()
            } else {
                format!("could not search: {e}")
            }
        })?;
        let json: Value = got
            .response
            .into_json()
            .map_err(|_| "Apple sent an answer that could not be read")?;
        let hits = read(&json);
        self.seen.insert(key, hits.clone());
        Ok(hits)
    }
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
                episodes: r["trackCount"].as_u64().unwrap_or(0) as u32,
                latest: r["releaseDate"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(10)
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::testserver::{response, serve};
    use super::*;

    #[test]
    fn searches_once_and_skips_podcasts_without_a_feed() {
        let (base, seen) = serve(|_, _| {
            response("200 OK", &[], br#"{"resultCount":2,"results":[
                {"collectionName":"Salt & Tide","artistName":"Dara Finch","feedUrl":"https://salt.example/rss",
                 "trackCount":41,"releaseDate":"2026-11-03T06:00:00Z","primaryGenreName":"History"},
                {"collectionName":"Subscribers only"}]}"#)
        });
        let mut dir = Directory {
            base,
            seen: HashMap::new(),
        };
        let hits = dir.search("salt & tide").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].episodes, hits[0].latest.as_str()),
            (41, "2026-11-03")
        );
        assert_eq!(dir.search("  Salt &  Tide ").unwrap(), hits);
        assert!(dir.search("  ").unwrap().is_empty());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("term=salt+%26+tide"), "{}", seen[0]);
    }

    #[test]
    #[ignore = "uses the network"]
    fn searches_apple() {
        for hit in Directory::default().search("history").unwrap() {
            println!("{hit:?}");
        }
    }

    #[test]
    fn a_limit_is_explained() {
        let (base, _) = serve(|_, _| response("403 Forbidden", &[], b""));
        let mut dir = Directory {
            base,
            seen: HashMap::new(),
        };
        assert!(dir.search("x").unwrap_err().contains("limiting"));
    }
}
