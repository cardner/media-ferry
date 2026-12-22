//! Navidrome (OpenSubsonic) playlists for the iPod.
//!
//! This module talks to the server (API key or Subsonic token auth), fetches
//! every playlist and matches its songs to library files: by path first
//! (Navidrome reports it relative to its music folder), then by artist and
//! title. Which playlists go on the iPod, and as which files, is decided with
//! every other playlist source in [`crate::playlists`].

use std::time::Duration;

use serde_json::Value;

use crate::credentials::Credentials;
use crate::likes::{Entry, LibraryIndex};
use crate::sync::AppConfig;

const CLIENT: &str = "media-ferry";
const API_VERSION: &str = "1.16.1";
const USER_AGENT: &str = "media-ferry/navidrome";
const MAX_TRACKS: usize = 5000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Song {
    pub artist: String,
    pub title: String,
    pub album: String,
    /// Relative to Navidrome's music folder (may be a made-up path when the
    /// server hides real paths).
    pub path: String,
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub songs: Vec<Song>,
}

pub fn configured(config: &AppConfig) -> bool {
    config.credentials.navidrome_ready()
}

// ── Subsonic API ───────────────────────────────────────────────

pub(crate) fn base_url(url: &str) -> String {
    let text = url.trim().trim_end_matches('/');
    let text = text.strip_suffix("/rest").unwrap_or(text);
    if text.is_empty() || text.starts_with("http://") || text.starts_with("https://") {
        text.to_string()
    } else {
        format!("http://{text}")
    }
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn new_salt() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let digest = md5::compute(format!("{nanos}:{}", std::process::id()));
    format!("{digest:x}")[..12].to_string()
}

/// OpenSubsonic extension that offers `apiKey` auth.
const API_KEY_EXTENSION: &str = "apiKeyAuthentication";
/// Subsonic error codes.
const ERR_MISSING_PARAMETER: i64 = 10;
const ERR_WRONG_CREDENTIALS: i64 = 40;
const ERR_TOKEN_AUTH_UNSUPPORTED: i64 = 41;
const ERR_AUTH_UNSUPPORTED: i64 = 42;
const ERR_INVALID_API_KEY: i64 = 44;

/// Auth and client parameters. With an API key only `apiKey` is sent (the spec
/// treats a key plus `u` as an error); otherwise Subsonic token auth, so the
/// password itself never goes over the wire.
fn auth_query(creds: &Credentials, salt: &str) -> String {
    let common = format!("v={API_VERSION}&c={CLIENT}&f=json");
    if creds.navidrome_uses_key() {
        return format!("apiKey={}&{common}", encode(creds.navidrome_api_key.trim()));
    }
    let token = md5::compute(format!("{}{salt}", creds.navidrome_password));
    format!(
        "u={}&t={token:x}&s={salt}&{common}",
        encode(creds.navidrome_user.trim())
    )
}

/// A failed call. `code` is the Subsonic error code; `answered` is false when
/// the server could not be reached at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub code: Option<i64>,
    pub answered: bool,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Navidrome: {}", self.message)
    }
}

fn api_error(answered: bool, message: impl Into<String>) -> ApiError {
    ApiError {
        code: None,
        answered,
        message: message.into(),
    }
}

/// The `subsonic-response` object, or the server's error.
fn response(body: &str) -> Result<Value, ApiError> {
    let value: Value = serde_json::from_str(body).map_err(|e| api_error(true, e.to_string()))?;
    let resp = value
        .get("subsonic-response")
        .cloned()
        .ok_or_else(|| api_error(true, "not a Subsonic response"))?;
    if resp.get("status").and_then(|s| s.as_str()) == Some("ok") {
        return Ok(resp);
    }
    Err(ApiError {
        code: resp.pointer("/error/code").and_then(|c| c.as_i64()),
        answered: true,
        message: resp
            .pointer("/error/message")
            .and_then(|m| m.as_str())
            .unwrap_or("request failed")
            .to_string(),
    })
}

fn get(url: &str) -> Result<Value, ApiError> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .build();
    let body = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => api_error(true, format!("HTTP {code}")),
            other => api_error(false, other.kind().to_string()),
        })?
        .into_string()
        .map_err(|e| api_error(false, e.to_string()))?;
    response(&body)
}

fn call(creds: &Credentials, method: &str, extra: &str) -> Result<Value, String> {
    let mut creds = creds.clone();
    let field = if creds.navidrome_uses_key() {
        "navidrome_api_key"
    } else {
        "navidrome_password"
    };
    let secret = creds.secret(field);
    creds.set(field, &secret.map_err(|e| format!("Navidrome: {e}"))?);
    let url = format!(
        "{}/rest/{method}?{}{extra}",
        base_url(&creds.navidrome_url),
        auth_query(&creds, &new_salt())
    );
    get(&url).map_err(|e| e.to_string())
}

/// Why an API key was not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyProblem {
    /// The server refused this key.
    Rejected(String),
    /// The server answered but offers no API keys (Navidrome before 0.65).
    Unsupported(String),
    /// The server could not be reached; the key may still be good.
    Unreachable(String),
}

/// Does `getOpenSubsonicExtensions` list API key auth (version 1)?
pub fn supports_api_keys(resp: &Value) -> bool {
    items(resp.get("openSubsonicExtensions"))
        .into_iter()
        .any(|ext| {
            ext.get("name").and_then(|n| n.as_str()) == Some(API_KEY_EXTENSION)
                && items(ext.get("versions"))
                    .iter()
                    .any(|v| v.as_i64() == Some(1))
        })
}

/// Sort a `tokenInfo` failure into rejected / unsupported / unreachable.
fn key_problem(e: ApiError) -> KeyProblem {
    match e.code {
        _ if !e.answered => KeyProblem::Unreachable(e.to_string()),
        Some(ERR_INVALID_API_KEY | ERR_WRONG_CREDENTIALS) => KeyProblem::Rejected(e.to_string()),
        Some(ERR_MISSING_PARAMETER | ERR_TOKEN_AUTH_UNSUPPORTED | ERR_AUTH_UNSUPPORTED) | None => {
            KeyProblem::Unsupported(e.to_string())
        }
        Some(_) => KeyProblem::Rejected(e.to_string()),
    }
}

/// Check a key the way the spec asks: the server must list the extension
/// (`getOpenSubsonicExtensions` needs no auth), then `tokenInfo` names the
/// key's user.
pub fn check_api_key(url: &str, key: &str) -> Result<String, KeyProblem> {
    let base = base_url(url);
    let common = format!("v={API_VERSION}&c={CLIENT}&f=json");
    match get(&format!("{base}/rest/getOpenSubsonicExtensions?{common}")) {
        Ok(resp) if supports_api_keys(&resp) => {}
        Ok(_) => {
            return Err(KeyProblem::Unsupported(
                "Navidrome: this server has no API keys (needs Navidrome 0.65+)".into(),
            ))
        }
        Err(e) if e.answered => {
            return Err(KeyProblem::Unsupported(format!(
                "{e} (not an OpenSubsonic server?)"
            )))
        }
        Err(e) => return Err(KeyProblem::Unreachable(e.to_string())),
    }
    let resp = get(&format!(
        "{base}/rest/tokenInfo?apiKey={}&{common}",
        encode(key.trim())
    ))
    .map_err(key_problem)?;
    Ok(resp
        .pointer("/tokenInfo/username")
        .and_then(|u| u.as_str())
        .unwrap_or_default()
        .to_string())
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A single item may come back as an object rather than a one-item array.
fn items(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(obj @ Value::Object(_)) => vec![obj],
        _ => Vec::new(),
    }
}

/// `getPlaylists` -> (id, name).
pub fn parse_playlist_list(resp: &Value) -> Vec<(String, String)> {
    items(resp.pointer("/playlists/playlist"))
        .into_iter()
        .map(|p| (text(p, "id"), text(p, "name")))
        .filter(|(id, _)| !id.is_empty())
        .collect()
}

/// `getPlaylist` -> its songs, in order.
pub fn parse_playlist(resp: &Value) -> Playlist {
    let Some(list) = resp.get("playlist") else {
        return Playlist::default();
    };
    let songs = items(list.get("entry"))
        .into_iter()
        .filter(|e| e.get("isDir").and_then(|d| d.as_bool()) != Some(true))
        .map(|e| Song {
            artist: text(e, "artist"),
            title: text(e, "title"),
            album: text(e, "album"),
            path: text(e, "path"),
        })
        .take(MAX_TRACKS)
        .collect();
    Playlist {
        id: text(list, "id"),
        name: text(list, "name"),
        songs,
    }
}

pub fn fetch(creds: &Credentials, progress: &mut dyn FnMut(&str)) -> Result<Vec<Playlist>, String> {
    fetch_where(creds, progress, &|_, _| true).map(|(fetched, _)| fetched)
}

/// The playlists downloaded, and every playlist on the server as `(id, name)`.
pub type Fetched = (Vec<Playlist>, Vec<(String, String)>);

/// Every playlist on the server listed as `(id, name)` (one request), and the
/// songs of only those `wanted(name, id)` picks (one request each).
pub fn fetch_where(
    creds: &Credentials,
    progress: &mut dyn FnMut(&str),
    wanted: &dyn Fn(&str, &str) -> bool,
) -> Result<Fetched, String> {
    progress("Navidrome: listing playlists…");
    let list = parse_playlist_list(&call(creds, "getPlaylists", "")?);
    let picked: Vec<&(String, String)> =
        list.iter().filter(|(id, name)| wanted(name, id)).collect();
    let mut out = Vec::new();
    for (n, (id, name)) in picked.iter().enumerate() {
        progress(&format!("Navidrome: {} ({}/{})", name, n + 1, picked.len()));
        let mut playlist =
            parse_playlist(&call(creds, "getPlaylist", &format!("&id={}", encode(id)))?);
        if playlist.name.is_empty() {
            playlist.name = name.clone();
        }
        out.push(playlist);
    }
    Ok((out, list))
}

// ── matching and files ─────────────────────────────────────────

/// The song's path, then the same path with leading folders dropped (a server
/// reporting `/music/Artist/Album/x.flac`), down to artist/album/file.
fn path_candidates(path: &str) -> Vec<String> {
    let normalized = path.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    (0..parts.len())
        .filter(|&i| i == 0 || parts.len() - i >= 3)
        .map(|i| parts[i..].join("/"))
        .collect()
}

pub fn match_song<'a>(index: &'a LibraryIndex, song: &Song) -> Option<&'a Entry> {
    if !song.path.is_empty() {
        if let Some(e) = path_candidates(&song.path)
            .iter()
            .find_map(|c| index.by_rel_path(c))
        {
            return Some(e);
        }
    }
    if song.artist.is_empty() || song.title.is_empty() {
        return None;
    }
    index.resolve(&song.artist, &song.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rel: &str, artist: &str, title: &str) -> Entry {
        Entry {
            rel_path: rel.into(),
            artist: artist.into(),
            title: title.into(),
            album: String::new(),
            track_no: 0,
        }
    }

    fn song(artist: &str, title: &str, path: &str) -> Song {
        Song {
            artist: artist.into(),
            title: title.into(),
            album: String::new(),
            path: path.into(),
        }
    }

    #[test]
    fn token_auth_hides_the_password() {
        // Subsonic API docs example: md5("sesame" + "c19b2d") = 26719a1196d2a940705a59634eb18eab
        let creds = Credentials {
            navidrome_user: "joe user".into(),
            navidrome_password: "sesame".into(),
            ..Credentials::default()
        };
        let q = auth_query(&creds, "c19b2d");
        assert!(q.contains("t=26719a1196d2a940705a59634eb18eab"), "{q}");
        assert!(q.contains("u=joe%20user&"), "{q}");
        assert!(!q.contains("sesame"));
        assert_eq!(base_url("nd.local:4533/rest/"), "http://nd.local:4533");
    }

    #[test]
    fn api_key_auth_sends_only_the_key() {
        let creds = Credentials {
            navidrome_url: "http://nd".into(),
            navidrome_api_key: " 7EF3C618-96A7 ".into(),
            navidrome_user: "joe".into(),
            navidrome_password: "sesame".into(),
            ..Credentials::default()
        };
        assert!(creds.navidrome_ready());
        let q = auth_query(&creds, "c19b2d");
        assert_eq!(q, "apiKey=7EF3C618-96A7&v=1.16.1&c=media-ferry&f=json");
        // a key alone is enough
        let key_only = Credentials {
            navidrome_user: String::new(),
            navidrome_password: String::new(),
            ..creds
        };
        assert!(key_only.navidrome_ready());
    }

    #[test]
    fn api_key_support_and_problems() {
        let ext = r#"{"subsonic-response":{"status":"ok","openSubsonic":true,"openSubsonicExtensions":[
            {"name":"songLyrics","versions":[1]},{"name":"apiKeyAuthentication","versions":[1]}]}}"#;
        assert!(supports_api_keys(&response(ext).unwrap()));
        let old = r#"{"subsonic-response":{"status":"ok","openSubsonicExtensions":[{"name":"songLyrics","versions":[1]}]}}"#;
        assert!(!supports_api_keys(&response(old).unwrap()));

        let info = r#"{"subsonic-response":{"status":"ok","tokenInfo":{"username":"joe"}}}"#;
        assert_eq!(
            response(info)
                .unwrap()
                .pointer("/tokenInfo/username")
                .unwrap(),
            "joe"
        );

        let bad = r#"{"subsonic-response":{"status":"failed","error":{"code":44,"message":"Invalid API key"}}}"#;
        assert!(matches!(
            key_problem(response(bad).unwrap_err()),
            KeyProblem::Rejected(_)
        ));
        let unsupported =
            r#"{"subsonic-response":{"status":"failed","error":{"code":42,"message":"no"}}}"#;
        assert!(matches!(
            key_problem(response(unsupported).unwrap_err()),
            KeyProblem::Unsupported(_)
        ));
        assert!(matches!(
            key_problem(api_error(false, "timed out")),
            KeyProblem::Unreachable(_)
        ));
    }

    #[test]
    fn parses_playlists_and_errors() {
        let list = r#"{"subsonic-response":{"status":"ok","version":"1.16.1",
            "playlists":{"playlist":[{"id":"p1","name":"Road Trip","songCount":2},{"id":"p2","name":"Gym"}]}}}"#;
        let got = parse_playlist_list(&response(list).unwrap());
        assert_eq!(
            got,
            vec![
                ("p1".into(), "Road Trip".into()),
                ("p2".into(), "Gym".into())
            ]
        );

        let one = r#"{"subsonic-response":{"status":"ok","playlist":{"id":"p1","name":"Road Trip",
            "entry":[{"id":"s1","title":"Dogs","artist":"Pink Floyd","album":"Animals","path":"Pink Floyd/Animals/02 Dogs.flac"},
                     {"id":"s2","title":"Time","artist":"Pink Floyd"}]}}}"#;
        let p = parse_playlist(&response(one).unwrap());
        assert_eq!(p.name, "Road Trip");
        assert_eq!(p.songs.len(), 2);
        assert_eq!(p.songs[0].path, "Pink Floyd/Animals/02 Dogs.flac");

        let err = r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#;
        let e = response(err).unwrap_err();
        assert_eq!(
            (e.code, e.to_string().as_str()),
            (Some(40), "Navidrome: Wrong username or password")
        );
    }

    #[test]
    fn matches_by_path_then_by_tags() {
        let index = LibraryIndex::from_entries(
            "/lib",
            vec![
                entry("Pink Floyd/Animals/02 Dogs.flac", "Pink Floyd", "Dogs"),
                entry("Pink Floyd/DSOTM/04 Time.flac", "Pink Floyd", "Time"),
            ],
        );
        // a real path under a server folder
        let hit = match_song(
            &index,
            &song("", "", "/music/Pink Floyd/Animals/02 Dogs.flac"),
        )
        .unwrap();
        assert_eq!(hit.rel_path, "Pink Floyd/Animals/02 Dogs.flac");
        // a made-up path falls back to artist + title
        let hit = match_song(
            &index,
            &song("Pink Floyd", "Time", "Pink Floyd/DSOTM/04 - Time.mp3"),
        )
        .unwrap();
        assert_eq!(hit.rel_path, "Pink Floyd/DSOTM/04 Time.flac");
        assert!(match_song(&index, &song("Nobody", "Nothing", "x/y/z.flac")).is_none());
        // two folders are never enough to match a path
        assert_eq!(
            path_candidates("/music/A/B/c.flac"),
            vec!["music/A/B/c.flac", "A/B/c.flac"]
        );
    }
}
