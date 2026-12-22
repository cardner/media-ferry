//! Episode audio, kept in `.sony-sync/podcasts/<podcast>/`: never inside the
//! music library, or the index would list episodes as songs.
//!
//! A download goes to a `.partial` file and carries on after an interruption
//! when the server confirms the file is the same one. Many hosts splice
//! different adverts into each request, so without that confirmation it
//! starts again rather than join two versions.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use super::store::Podcast;
use super::{http, short_hash, Episode};
use crate::catalog::Catalog;

/// Nothing real is this large; stops a runaway server filling the disk.
const MAX_EPISODE: u64 = 4 << 30;

pub fn default_dir() -> PathBuf {
    crate::paths::data_root()
        .join(".sony-sync")
        .join("podcasts")
}

/// Whether `dir` may hold episodes: not in the music library, nor around it.
pub fn check_dir(dir: &Path, library: &Path) -> Result<(), String> {
    let real = |p: &Path| {
        // the folder may not exist yet: resolve the part that does
        let mut head = p.to_path_buf();
        let mut tail = Vec::new();
        loop {
            if let Ok(full) = fs::canonicalize(&head) {
                return tail.iter().rev().fold(full, |p, n| p.join(n));
            }
            match (head.file_name().map(|n| n.to_owned()), head.pop()) {
                (Some(name), true) => tail.push(name),
                _ => return p.to_path_buf(),
            }
        }
    };
    if library.as_os_str().is_empty() {
        return Ok(());
    }
    let (dir, library) = (real(dir), real(library));
    if dir.starts_with(&library) || library.starts_with(&dir) {
        return Err(
            "podcasts can't be kept in the music library: they would be listed as songs".into(),
        );
    }
    Ok(())
}

/// Where an episode's download is, when the file is really there.
pub fn existing(dir: &Path, episode: &Episode) -> Option<PathBuf> {
    let rel = Path::new(&episode.file);
    // a path from the catalog never leads out of the folder
    if episode.file.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let path = dir.join(rel);
    let len = fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
    (len == episode.file_size).then_some(path)
}

/// Downloads an episode unless it is there already, and records the result
/// in the catalog. `progress` hears bytes so far and in all (0 = unknown);
/// it returns false to stop, which keeps the part that arrived.
pub fn episode(
    dir: &Path,
    podcast: &Podcast,
    episode: &Episode,
    catalog: &Catalog,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<PathBuf, String> {
    if let Some(path) = existing(dir, episode) {
        return Ok(path);
    }
    let folder = format!("{} {}", file_name(&podcast.title), podcast.id);
    // the hash keeps apart episodes whose titles are the same
    let stem = format!("{} {}", file_name(&episode.title), short_hash(&episode.id));
    let result = fs::create_dir_all(dir.join(&folder))
        .map_err(|e| format!("could not make its folder: {e}"))
        .and_then(|()| fetch(&episode.url, &dir.join(&folder), &stem, progress));
    let saved = match &result {
        Ok((path, size)) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let rel = format!("{folder}/{name}");
            catalog.set_podcast_file(&episode.show, &episode.id, &rel, *size)
        }
        Err(e) if e == STOPPED => Ok(()),
        Err(e) => catalog.set_podcast_error(&episode.show, &episode.id, e),
    };
    saved.map_err(|e| format!("could not save the download: {e}"))?;
    result.map(|(path, _)| path)
}

pub const STOPPED: &str = "stopped";

/// A name from a feed as part of a file name: no path, nothing Windows
/// refuses, not too long. Always followed by a hash, so it may be empty-ish
/// or a reserved word.
fn file_name(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(60)
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() { "_" } else { trimmed }.to_string()
}

fn fetch(
    url: &str,
    folder: &Path,
    stem: &str,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(PathBuf, u64), String> {
    let partial = folder.join(format!("{stem}.partial"));
    let tag = folder.join(format!("{stem}.partial-tag"));
    let disk = |e: std::io::Error| format!("could not write it to disk: {e}");

    let mut have = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
    let same = fs::read_to_string(&tag).unwrap_or_default();
    if same.is_empty() {
        have = 0;
    }
    let range = format!("bytes={have}-");
    let mut headers = vec![("Accept", "audio/*, */*;q=0.5")];
    if have > 0 {
        headers.push(("Range", range.as_str()));
        headers.push(("If-Range", same.as_str()));
    }
    let mut response = http::get(url, &headers, None)?.response;
    if response.status() == 416 {
        // the part is as long as the file or longer: start again
        have = 0;
        response = http::get(url, &headers[..1], None)?.response;
    }
    // "bytes 100-199/200"
    let from: Option<(u64, u64)> = response.header("Content-Range").and_then(|v| {
        let (start, rest) = v.trim().strip_prefix("bytes ")?.split_once('-')?;
        Some((
            start.parse().ok()?,
            rest.split_once('/')?.1.parse().unwrap_or(0),
        ))
    });
    let length = response
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    let total = match (response.status(), from) {
        (206, Some((start, total))) if have > 0 && start == have => total,
        (200, _) => {
            have = 0;
            length.unwrap_or(0)
        }
        (status, _) => {
            return Err(format!(
                "the server sent an unexpected answer (HTTP {status})"
            ))
        }
    };
    if total > MAX_EPISODE {
        return Err("it is larger than 4 GB".into());
    }

    let mut file = if have > 0 {
        OpenOptions::new().append(true).open(&partial)
    } else {
        // a weak tag (W/) does not promise the same bytes
        let strong = response
            .header("ETag")
            .filter(|t| !t.starts_with("W/"))
            .or_else(|| response.header("Last-Modified"))
            .unwrap_or("");
        fs::write(&tag, strong).map_err(disk)?;
        File::create(&partial)
    }
    .map_err(disk)?;

    let mut reader = response.into_reader();
    let mut buf = vec![0u8; 256 << 10];
    let mut size = have;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err("the connection dropped part way; it will carry on next time".into())
            }
        };
        file.write_all(&buf[..n]).map_err(disk)?;
        size += n as u64;
        if size > MAX_EPISODE {
            drop(file);
            discard(&partial, &tag);
            return Err("it is larger than 4 GB".into());
        }
        if !progress(size, total) {
            return Err(STOPPED.into());
        }
    }
    file.sync_all().map_err(disk)?;
    drop(file);
    if total > 0 && size != total {
        return Err("the connection dropped part way; it will carry on next time".into());
    }

    let mut head = Vec::new();
    File::open(&partial)
        .and_then(|f| f.take(64 << 10).read_to_end(&mut head))
        .map_err(disk)?;
    let Some(ext) = audio_kind(&head) else {
        discard(&partial, &tag);
        return Err("what the server sent is not audio".into());
    };
    let path = folder.join(format!("{stem}.{ext}"));
    fs::rename(&partial, &path).map_err(disk)?;
    let _ = fs::remove_file(&tag);
    Ok((path, size))
}

fn discard(partial: &Path, tag: &Path) {
    let _ = fs::remove_file(partial);
    let _ = fs::remove_file(tag);
}

/// What the file is by its first bytes, as an extension. Servers name and
/// label episodes wrongly, and send web pages in place of missing ones.
fn audio_kind(head: &[u8]) -> Option<&'static str> {
    const WMA: [u8; 4] = [0x30, 0x26, 0xb2, 0x75];
    let is = |at: usize, magic: &[u8]| head.get(at..).is_some_and(|h| h.starts_with(magic));
    if is(4, b"ftyp") {
        return Some("m4a");
    }
    if is(0, b"RIFF") && is(8, b"WAVE") {
        return Some("wav");
    }
    for (magic, ext) in [
        (&b"ID3"[..], "mp3"),
        (b"OggS", "ogg"),
        (b"fLaC", "flac"),
        (&WMA, "wma"),
    ] {
        if is(0, magic) {
            return Some(ext);
        }
    }
    // MPEG audio, sometimes after padding
    let start = head.iter().position(|b| *b != 0)?;
    match head.get(start..start + 2)? {
        // layer bits 00: AAC in its own (ADTS) framing
        [0xff, b] if b & 0xf6 == 0xf0 => Some("aac"),
        [0xff, b] if b & 0xe0 == 0xe0 && b & 0x06 != 0 => Some("mp3"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testserver::{response, serve};
    use super::*;
    use crate::podcast::feed::Item;

    struct Setup {
        dir: tempfile::TempDir,
        catalog: Catalog,
        podcast: Podcast,
    }

    impl Setup {
        fn new(url: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut catalog = Catalog::open(Some(&dir.path().join("c.sqlite"))).unwrap();
            let item = Item {
                guid: "g".into(),
                url: url.into(),
                title: "../../Q: who?".into(),
                ..Default::default()
            };
            catalog.merge_podcast_episodes("s", &[item], 1).unwrap();
            let podcast = Podcast {
                id: "s".into(),
                title: "Salt / Tide".into(),
                ..Default::default()
            };
            Self {
                dir,
                catalog,
                podcast,
            }
        }
        fn known(&self) -> Episode {
            self.catalog.podcast_episodes("s").remove(0)
        }
        fn get(&self, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf, String> {
            episode(
                self.dir.path(),
                &self.podcast,
                &self.known(),
                &self.catalog,
                progress,
            )
        }
        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.dir.path().join("Salt _ Tide s"))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    fn mp3(len: usize) -> Vec<u8> {
        let mut b = b"ID3".to_vec();
        b.extend((0..len - 3).map(|n| (n % 251) as u8));
        b
    }

    #[test]
    fn downloads_once_under_a_safe_name() {
        let (base, seen) = serve(|_, _| response("200 OK", &[], &mp3(5000)));
        let s = Setup::new(&format!("{base}/x"));
        let path = s.get(&mut |_, _| true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), mp3(5000));
        assert!(path.starts_with(s.dir.path().join("Salt _ Tide s")));
        assert_eq!(s.files().len(), 1);
        assert!(s.files()[0].starts_with("_.._Q_ who_ "), "{:?}", s.files());
        assert_eq!(s.known().file_size, 5000);
        assert_eq!(s.get(&mut |_, _| true).unwrap(), path);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // deleted by hand: fetched again
        fs::remove_file(&path).unwrap();
        s.get(&mut |_, _| true).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// Sends 600,000 bytes; honours `Range` when `If-Range` has its tag.
    fn resumable(tag: &'static str) -> (String, super::super::testserver::Seen) {
        serve(move |_, req| {
            let body = mp3(600_000);
            let from = req
                .split("range: bytes=")
                .nth(1)
                .and_then(|r| r.split('-').next()?.parse::<usize>().ok());
            match from {
                Some(at) if req.contains("if-range: \"now\"") && tag == "\"now\"" => {
                    let range = format!("bytes {at}-599999/600000");
                    response("206 Partial", &[("Content-Range", &range)], &body[at..])
                }
                _ => response("200 OK", &[("ETag", tag)], &body),
            }
        })
    }

    #[test]
    fn carries_on_only_when_it_is_the_same_file() {
        for (tag, resumes) in [("\"now\"", true), ("W/\"now\"", false)] {
            let (base, seen) = resumable(tag);
            let s = Setup::new(&base);
            assert_eq!(s.get(&mut |_, _| false).unwrap_err(), STOPPED);
            assert!(s.known().error.is_empty());
            let part = s.files().into_iter().find(|f| f.ends_with(".partial"));
            assert!(part.is_some(), "the part is kept");
            let mut first = 0;
            let path = s
                .get(&mut |n, total| {
                    assert_eq!(total, 600_000);
                    first = if first == 0 { n } else { first };
                    true
                })
                .unwrap();
            assert_eq!(fs::read(path).unwrap(), mp3(600_000), "{tag}");
            assert_eq!(s.files().len(), 1);
            assert_eq!(seen.lock().unwrap()[1].contains("range:"), resumes);
        }
    }

    #[test]
    fn a_short_answer_or_a_web_page_is_not_an_episode() {
        let (base, _) = serve(|path, _| match path {
            "/short" => {
                let mut r = b"HTTP/1.1 200 OK\r\nContent-Length: 9000\r\n\r\n".to_vec();
                r.extend(mp3(5000));
                r
            }
            "/page" => response(
                "200 OK",
                &[("Content-Type", "audio/mpeg")],
                b"<html>gone</html>",
            ),
            _ => response("404 Not Found", &[], b""),
        });
        for (path, why) in [
            ("short", "part way"),
            ("page", "not audio"),
            ("gone", "no longer there"),
        ] {
            let s = Setup::new(&format!("{base}/{path}"));
            let err = s.get(&mut |_, _| true).unwrap_err();
            assert!(err.contains(why), "{path}: {err}");
            assert_eq!(s.known().error, err);
            assert!(s.known().file.is_empty());
            assert!(existing(s.dir.path(), &s.known()).is_none());
        }
    }

    #[test]
    fn knows_audio_by_its_first_bytes() {
        assert_eq!(audio_kind(b"\0\0\0\x20ftypM4A "), Some("m4a"));
        assert_eq!(audio_kind(&[0xff, 0xfb, 0x90, 0]), Some("mp3"));
        assert_eq!(audio_kind(&[0, 0, 0xff, 0xf3, 0x90]), Some("mp3"));
        assert_eq!(audio_kind(&[0xff, 0xf1, 0x50]), Some("aac"));
        assert_eq!(audio_kind(b"RIFF1234WAVE"), Some("wav"));
        for junk in [
            &b"<!doctype html>"[..],
            b"",
            b"\0\0\0",
            b"{\"error\":1}",
            &[0xff, 0xff],
        ] {
            let want = (junk == [0xff, 0xff]).then_some("mp3");
            assert_eq!(audio_kind(junk), want);
        }
    }

    #[test]
    fn the_music_library_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("Music");
        fs::create_dir_all(&lib).unwrap();
        assert!(check_dir(&lib.join("Podcasts/new"), &lib).is_err());
        assert!(check_dir(&lib, &lib).is_err());
        assert!(check_dir(dir.path(), &lib).is_err());
        assert!(check_dir(&dir.path().join("Music podcasts"), &lib).is_ok());
        assert!(check_dir(&dir.path().join("x"), Path::new("")).is_ok());
    }

    #[test]
    fn a_catalog_path_never_leads_out() {
        let e = Episode {
            file: "../c.sqlite".into(),
            ..Default::default()
        };
        assert!(existing(Path::new("/tmp"), &e).is_none());
    }
}
