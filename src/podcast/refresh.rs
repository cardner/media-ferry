//! Checks feeds, four at a time, and brings the catalog up to date.

use std::collections::VecDeque;
use std::sync::{mpsc, Mutex};

use super::feed::{self, Fetched};
use super::http;
use super::store::{Podcast, Store};
use crate::catalog::Catalog;
use crate::util::clock;

const AT_ONCE: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub id: String,
    /// How many episodes were not known before, or why the check failed.
    pub result: Result<usize, String>,
}

/// Checks the podcasts named in `ids`, or all of them when it is empty.
/// A feed that fails keeps the episodes it had and says why in
/// [`Podcast::error`]. The caller saves the store.
pub fn refresh(
    store: &mut Store,
    catalog: &mut Catalog,
    ids: &[String],
    progress: &mut dyn FnMut(&str, usize, usize),
) -> Vec<Checked> {
    let todo: VecDeque<Podcast> = store
        .podcasts
        .iter()
        .filter(|p| ids.is_empty() || ids.contains(&p.id))
        .cloned()
        .map(|mut p| {
            // "not changed" is no use without what it refers to
            if !catalog.has_podcast_episodes(&p.id) || p.description.is_none() {
                p.etag.clear();
                p.last_modified.clear();
            }
            p
        })
        .collect();
    let total = todo.len();
    let queue = Mutex::new(todo);
    let (send, results) = mpsc::channel();
    let mut out = Vec::with_capacity(total);
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(total) {
            let send = send.clone();
            let queue = &queue;
            scope.spawn(move || loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some(p) = next else { return };
                let got = feed::fetch(&p.url, &p.etag, &p.last_modified);
                if send.send((p.id, got)).is_err() {
                    return;
                }
            });
        }
        drop(send);
        for (id, got) in results {
            let result = apply(store, catalog, &id, got);
            let title = store.get(&id).map_or("", |p| p.title.as_str());
            progress(title, out.len() + 1, total);
            out.push(Checked { id, result });
        }
    });
    out
}

fn apply(
    store: &mut Store,
    catalog: &mut Catalog,
    id: &str,
    got: Result<Fetched, String>,
) -> Result<usize, String> {
    // the new address may be one already followed
    let taken = |store: &Store, url: &str| store.find_url(url).is_some_and(|p| p.id != id);
    let result = match got {
        Err(e) => Err(e),
        Ok(Fetched::Unchanged) => Ok(0),
        Ok(Fetched::New {
            feed,
            etag,
            last_modified,
            moved_to,
        }) => match catalog.merge_podcast_episodes(id, &feed.episodes, clock::secs()) {
            Err(e) => Err(format!("could not save its episodes: {e}")),
            Ok(new) => {
                let moved_to = moved_to
                    .and_then(|u| http::clean_url(&u).ok())
                    .filter(|u| !taken(store, u));
                if let Some(p) = store.get_mut(id) {
                    p.title = feed.title;
                    p.author = feed.author;
                    p.image = feed.image;
                    // the panel has room for two lines
                    p.description = Some(feed.description.chars().take(400).collect());
                    p.etag = etag;
                    p.last_modified = last_modified;
                    if let Some(url) = moved_to {
                        p.url = url;
                    }
                }
                Ok(new)
            }
        },
    };
    if let Some(p) = store.get_mut(id) {
        match &result {
            Ok(_) => {
                p.checked = clock::secs();
                p.error.clear();
            }
            Err(e) => p.error = e.clone(),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::feed::tests::{item, rss};
    use super::super::testserver::{response, serve};
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn a_failing_or_empty_feed_keeps_its_episodes() {
        let step = Arc::new(AtomicU32::new(0));
        let at = Arc::clone(&step);
        let two = rss(&(item("b", "B", "https://a.example/b.mp3", 2)
            + &item("a", "A", "https://a.example/a.mp3", 1)));
        let (base, _) = serve(move |path, req| match (path, at.load(Ordering::SeqCst)) {
            ("/old", _) => response("301 Moved", &[("Location", "/rss")], b""),
            (_, 0) if req.contains("if-none-match") => response("304 Not Modified", &[], b""),
            (_, 0) => response("200 OK", &[("ETag", "\"1\"")], two.as_bytes()),
            (_, 1) => response("500 Oops", &[], b""),
            (_, _) => response("200 OK", &[], rss("").as_bytes()),
        });
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        let mut store = Store::default();
        let (id, _) = store.follow(&format!("{base}/old"), "").unwrap();
        let mut run = |store: &mut Store| {
            let r = refresh(store, &mut cat, &[], &mut |_, _, _| {});
            (r[0].result.clone(), cat.podcast_episodes(&id).len())
        };
        assert_eq!(run(&mut store), (Ok(2), 2));
        let p = store.podcasts[0].clone();
        assert_eq!(
            (p.title.as_str(), p.url),
            ("Salt & Tide", format!("{base}/rss"))
        );
        assert_eq!(run(&mut store), (Ok(0), 2));

        step.store(1, Ordering::SeqCst);
        assert_eq!(run(&mut store), (Err("HTTP 500".into()), 2));
        assert_eq!(store.podcasts[0].error, "HTTP 500");
        step.store(2, Ordering::SeqCst);
        assert_eq!(run(&mut store).1, 2);
        assert!(store.podcasts[0].error.contains("no audio episodes"));

        // the catalog was deleted: "not changed" must not leave it empty
        step.store(0, Ordering::SeqCst);
        let mut fresh = Catalog::open(Some(&dir.path().join("d.sqlite"))).unwrap();
        let r = refresh(&mut store, &mut fresh, &[], &mut |_, _, _| {});
        assert_eq!(r[0].result, Ok(2));
        assert!(store.podcasts[0].error.is_empty());
    }

    #[test]
    fn checks_only_the_podcasts_asked_for() {
        let body = rss(&item("a", "A", "https://a.example/a.mp3", 1));
        let (base, seen) = serve(move |_, _| response("200 OK", &[], body.as_bytes()));
        let dir = tempfile::tempdir().unwrap();
        let mut cat = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
        let mut store = Store::default();
        let ids: Vec<String> = (0..9)
            .map(|n| store.follow(&format!("{base}/{n}"), "").unwrap().0)
            .collect();
        refresh(&mut store, &mut cat, &ids[3..4], &mut |_, _, _| {});
        assert_eq!(seen.lock().unwrap().len(), 1);
        let mut last = (0, 0);
        let r = refresh(&mut store, &mut cat, &[], &mut |_, n, of| last = (n, of));
        assert_eq!((r.len(), last), (9, (9, 9)));
    }
}
