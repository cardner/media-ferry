//! AudioMuse mixes + Channels scores for Cinder.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::storage;
use crate::sync::config::AppConfig;
use crate::util::http;
use crate::walkman;

pub const PLAYLIST_IMPORT: &str = "cinder_playlist_import.tsv";
pub const SCORE_IMPORT: &str = "cinder_audiomuse_import.tsv";
const AUDIOMUSE_ID_PREFIX: &str = "am:";
const MAX_TRACKS: usize = 4096;
const ENERGY_MIN: f64 = 0.01;
const ENERGY_MAX: f64 = 0.15;
const MOOD_FLOOR: f64 = 0.05;
const PAGE_LIMIT: u32 = 500;
const LAST_PAGE: u32 = 40;
/// The longest one request may take, from connecting to the answer's end.
const TIME_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub artist: String,
    pub title: String,
    pub album: String,
}

#[derive(Clone, Debug, Default)]
pub struct Playlist {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default)]
pub struct Score {
    pub id: String,
    pub fp: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub valence: f64,
    pub arousal: f64,
    pub bpm: f64,
    pub dance: f64,
    pub moods: String,
}

#[derive(Clone, Debug, Default)]
pub struct PullResult {
    pub skipped: String,
    pub error: String,
    pub mixes: Vec<Playlist>,
    pub scores: Vec<Score>,
    pub playlist_body: String,
    pub score_body: String,
    pub playlist_path: String,
    pub score_path: String,
    pub written: bool,
    pub logs: Vec<String>,
    pub stock: bool,
    pub stock_dir: String,
    pub source_dir: String,
    /// iPod: mixes go to `/Playlists` as `.m3u8` with absolute paths, planned
    /// with every other playlist source (see `crate::playlists`).
    pub ipod: bool,
    pub entry_prefix: String,
    pub ipod_root: String,
    pub ipod_folder: String,
    pub playlist_dir: String,
    /// The player's selection: playlists it leaves out are not written.
    pub selection: crate::selection::Selection,
    /// The player's music folder, and what it is checked against at the write.
    pub target: String,
    pub guard: crate::target::Guard,
}

impl PullResult {
    pub fn log(&mut self, m: impl Into<String>) {
        self.logs.push(m.into());
    }
}

pub fn configured(config: &AppConfig) -> bool {
    config.credentials.audiomuse_ready()
}

pub(crate) fn normalize_base(url: &str) -> String {
    let text = url.trim().trim_end_matches('/');
    if text.is_empty() {
        return String::new();
    }
    if text.starts_with("http://") || text.starts_with("https://") {
        text.to_string()
    } else {
        format!("http://{text}")
    }
}

fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn classify(name: &str) -> (String, String) {
    let text = clean(name);
    if text == "Sonic Fingerprint by AudioMuse-AI" {
        return ("fingerprint".into(), text);
    }
    for (suffix, kind) in [
        ("_automatic", "automatic"),
        ("_instant", "instant"),
        ("_radio", "radio"),
    ] {
        if let Some(rest) = text.strip_suffix(suffix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return (kind.into(), rest.to_string());
            }
        }
    }
    (
        "playlist".into(),
        if text.is_empty() {
            "Playlist".into()
        } else {
            text
        },
    )
}

fn json_str(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(s)) = obj.get(*key) {
            return s.clone();
        }
    }
    String::new()
}

fn as_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

pub fn playlists_from_json(body: &str) -> Result<Vec<Playlist>, String> {
    let value: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let obj = value
        .as_object()
        .ok_or("audiomuse playlists: expected an object")?;
    let mut out = Vec::new();
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for playlists in playlist_groups(obj) {
        append_playlists(playlists, &mut out, &mut seen);
    }
    Ok(out)
}

/// Current AudioMuse groups mixes per server. Older servers return one object of
/// mix name → track array. The `servers` array itself is not a playlist.
fn playlist_groups(obj: &serde_json::Map<String, Value>) -> Vec<&serde_json::Map<String, Value>> {
    let Some(servers) = obj.get("servers").and_then(|v| v.as_array()) else {
        return vec![obj];
    };
    let groups: Vec<_> = servers
        .iter()
        .filter_map(|server| server.get("playlists").and_then(|v| v.as_object()))
        .collect();
    if groups.is_empty() {
        vec![obj]
    } else {
        groups
    }
}

fn append_playlists(
    playlists: &serde_json::Map<String, Value>,
    out: &mut Vec<Playlist>,
    seen: &mut std::collections::HashMap<String, u32>,
) {
    for (name, tracks) in playlists {
        let Some(arr) = tracks.as_array() else {
            continue;
        };
        let (kind, display) = classify(name);
        let mut list_id = format!("{AUDIOMUSE_ID_PREFIX}{}", clean(name));
        if list_id == AUDIOMUSE_ID_PREFIX {
            continue;
        }
        let count = seen.entry(list_id.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            list_id = format!("{list_id}#{count}");
        }
        let mut parsed = Vec::new();
        for item in arr {
            let Some(map) = item.as_object() else {
                continue;
            };
            let artist = clean(&json_str(map, &["author", "artist", "albumartist"]));
            let title = clean(&json_str(map, &["title", "name"]));
            if artist.is_empty() || title.is_empty() {
                continue;
            }
            parsed.push(Track {
                artist,
                title,
                album: clean(&json_str(map, &["album"])),
            });
            if parsed.len() >= MAX_TRACKS {
                break;
            }
        }
        if parsed.is_empty() {
            continue;
        }
        out.push(Playlist {
            id: list_id,
            kind,
            name: display,
            tracks: parsed,
        });
    }
}

fn mood_labels(raw: &str) -> String {
    let mut labels = Vec::new();
    for part in raw.split(',') {
        let Some((name, score)) = part.split_once(':') else {
            continue;
        };
        let name = name.trim().to_lowercase();
        let Ok(n) = score.trim().parse::<f64>() else {
            continue;
        };
        if n >= MOOD_FLOOR && !name.is_empty() {
            labels.push(name);
        }
    }
    labels.join(",")
}

fn map_track(track: &serde_json::Map<String, Value>) -> Option<Score> {
    let artist = clean(track.get("artist")?.as_str()?);
    let title = clean(track.get("title")?.as_str()?);
    if artist.is_empty() || title.is_empty() {
        return None;
    }
    let tempo = as_float(track.get("tempo")?)?;
    let energy = as_float(track.get("energy")?)?;
    let features_raw = track
        .get("other_features")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut happy = 0.0;
    let mut sad = 0.0;
    let mut dance = 0.0;
    for part in features_raw.split(',') {
        let Some((name, score)) = part.split_once(':') else {
            continue;
        };
        let Ok(n) = score.trim().parse::<f64>() else {
            continue;
        };
        match name.trim().to_lowercase().as_str() {
            "happy" => happy = n,
            "sad" => sad = n,
            "danceable" => dance = n,
            _ => {}
        }
    }
    let arousal = (energy - ENERGY_MIN) / (ENERGY_MAX - ENERGY_MIN);
    let valence = (happy - sad + 1.0) / 2.0;
    Some(Score {
        id: track
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        fp: track
            .get("fp")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        artist,
        title,
        album: clean(track.get("album").and_then(|v| v.as_str()).unwrap_or("")),
        valence: valence.clamp(0.0, 1.0),
        arousal: arousal.clamp(0.0, 1.0),
        bpm: tempo,
        dance: dance.clamp(0.0, 1.0),
        moods: mood_labels(
            track
                .get("mood_vector")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        ),
    })
}

pub fn scores_from_json(body: &str) -> Result<(Vec<Score>, bool), String> {
    let value: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let tracks = value
        .get("tracks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut rows = Vec::new();
    for item in tracks {
        if let Some(map) = item.as_object() {
            if let Some(score) = map_track(map) {
                rows.push(score);
            }
        }
    }
    let has_more = value
        .get("has_more")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok((rows, has_more))
}

fn render_playlists(lists: &[Playlist]) -> String {
    let mut lines = vec![
        "# navidrome playlists — sony-sync".to_string(),
        "# playlist\tid\tkind\tname".into(),
        "# track\tid\tartist\ttitle\talbum".into(),
    ];
    for item in lists {
        lines.push(format!(
            "playlist\t{}\t{}\t{}",
            clean(&item.id),
            item.kind,
            clean(&item.name)
        ));
        for track in item.tracks.iter().take(MAX_TRACKS) {
            lines.push(format!(
                "track\t{}\t{}\t{}\t{}",
                clean(&item.id),
                track.artist,
                track.title,
                track.album
            ));
        }
    }
    lines.join("\n") + "\n"
}

fn render_scores(scores: &[Score]) -> String {
    let mut lines = vec!["# audiomuse scores — sony-sync".to_string()];
    for s in scores {
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}\t{:.4}\t{:.4}\t{:.1}\t{:.4}\t{}",
            s.id, s.fp, s.artist, s.title, s.album, s.valence, s.arousal, s.bpm, s.dance, s.moods
        ));
    }
    lines.join("\n") + "\n"
}

fn fetch(url: &str, token: &str) -> Result<String, String> {
    fetch_within(TIME_LIMIT, url, token)
}

fn fetch_within(limit: Duration, url: &str, token: &str) -> Result<String, String> {
    let mut req = http::agent(limit).build().get(url);
    if !token.is_empty() {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let began = Instant::now();
    let answer = match req.call() {
        Ok(answer) => answer.into_string().map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    // a socket's timer can go off a few milliseconds early
    let spent = began.elapsed() + Duration::from_millis(50);
    answer.map_err(|e| match spent >= limit {
        true => format!("the server gave no full answer within {limit:?}"),
        false => e,
    })
}

/// AudioMuse may need none.
fn token(config: &AppConfig) -> Result<String, String> {
    let token = config.credentials.secret("audiomuse_token");
    token.map_err(|e| format!("AudioMuse token: {e}"))
}

/// The server's address and token.
fn server(config: &AppConfig) -> Result<(String, String), String> {
    let base = normalize_base(&config.credentials.audiomuse_url);
    Ok((base, token(config)?))
}

fn mixes(base: &str, token: &str) -> Result<Vec<Playlist>, String> {
    playlists_from_json(&fetch(&format!("{base}/api/playlists"), token)?)
}

/// AudioMuse's mixes alone (no scores), for the iPod's playlist plan.
pub fn fetch_mixes(config: &AppConfig) -> Result<Vec<Playlist>, String> {
    server(config)
        .and_then(|(base, token)| mixes(&base, &token))
        .map_err(|e| format!("AudioMuse: {e}"))
}

pub fn android_blocks_audiomuse(config: &AppConfig) -> bool {
    config.is_android()
}

pub fn prepare(config: &AppConfig, progress: &mut dyn FnMut(&str)) -> PullResult {
    let mut result = PullResult::default();
    if android_blocks_audiomuse(config) {
        result.skipped = "AudioMuse skipped (android-walkman)".into();
        return result;
    }
    if !configured(config) {
        result.skipped = "AudioMuse not configured".into();
        return result;
    }
    let pulled = if config.is_stock() || config.is_ipod() {
        pull_stock(config, &mut result, progress)
    } else {
        pull(config, &mut result, progress)
    };
    if let Err(why) = pulled {
        result.error = why;
    }
    result
}

/// What will be written goes to `dest`; an error when it is not there
/// (`missing`) or may not be written to.
fn aim(
    config: &AppConfig,
    result: &mut PullResult,
    dest: &str,
    missing: &str,
) -> Result<(), String> {
    if dest.is_empty() || !storage::isdir(dest) {
        return Err(missing.into());
    }
    if let Some(why) = config.refusal_for(dest) {
        return Err(why);
    }
    result.target = dest.to_string();
    result.guard = config.guard();
    Ok(())
}

/// Reads the mixes. Returns the server, for what else is wanted from it.
fn pull_mixes(
    config: &AppConfig,
    result: &mut PullResult,
    progress: &mut dyn FnMut(&str),
) -> Result<(String, String), String> {
    let (base, token) = server(config)?;
    progress("Fetching AudioMuse playlists...");
    result.mixes = mixes(&base, &token)?;
    result.log(format!("{} mix(es)", result.mixes.len()));
    Ok((base, token))
}

/// Cinder: the mixes and scores, as the two files its app imports.
fn pull(
    config: &AppConfig,
    result: &mut PullResult,
    progress: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let dest = config.internal_drive();
    aim(
        config,
        result,
        &dest,
        "Walkman internal volume is not connected",
    )?;
    let root = walkman::volume_root(&dest);
    result.playlist_path = storage::join(&root, &[PLAYLIST_IMPORT]);
    result.score_path = storage::join(&root, &[SCORE_IMPORT]);
    let (base, token) = pull_mixes(config, result, progress)?;
    progress("Fetching AudioMuse scores...");
    let scores = pull_scores(&base, &token, &mut result.scores);
    result.playlist_body = render_playlists(&result.mixes);
    result.score_body = render_scores(&result.scores);
    result.log(format!("{} score(s)", result.scores.len()));
    scores
}

/// Adds every page to `scores`; those read before a failure stay.
fn pull_scores(base: &str, token: &str, scores: &mut Vec<Score>) -> Result<(), String> {
    for page in 1..=LAST_PAGE {
        let url =
            format!("{base}/api/sync?include_embeddings=false&page={page}&limit={PAGE_LIMIT}");
        let (rows, more) = scores_from_json(&fetch(&url, token)?)?;
        scores.extend(rows);
        if !more {
            break;
        }
    }
    Ok(())
}

/// Stock Walkman and iPod: the mixes, planned with the other playlists.
fn pull_stock(
    config: &AppConfig,
    result: &mut PullResult,
    progress: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let dest = if config.dest_is_connected() {
        config.dest_drive()
    } else {
        config.internal_drive()
    };
    aim(config, result, &dest, "Walkman is not connected")?;
    result.stock = true;
    if config.is_ipod() {
        let (root, folder) = crate::ipod::device::ipod_layout(&dest)
            .ok_or("iPod not connected (no iPod_Control folder)")?;
        result.ipod = true;
        result.stock_dir = root
            .join(crate::ipod::PLAYLISTS)
            .to_string_lossy()
            .into_owned();
        result.entry_prefix = format!("/{folder}/");
        result.ipod_root = root.to_string_lossy().into_owned();
        result.ipod_folder = folder;
        result.playlist_dir = config.playlist_dir();
    } else {
        result.stock_dir = dest;
    }
    result.source_dir = config.source_dir();
    result.selection = config.selection();
    pull_mixes(config, result, progress)?;
    // preview the shared plan: the mixes with the player's other playlists
    let index = crate::likes::LibraryIndex::from_catalog(&result.source_dir);
    if !index.entries.is_empty() {
        let mut notes = Vec::new();
        crate::playlists::remember(
            config,
            &[crate::playlists::audiomuse_source(&result.mixes, &index)],
            &mut notes,
        );
        result.logs.extend(notes);
        let plan = ipod_plan(result, &index);
        result.logs.extend(crate::playlists::summary(&plan.0));
        result.logs.extend(plan.1);
    }
    result.log("Channels scores were not written");
    Ok(())
}

/// The player's playlists with these mixes. iPod: AudioMuse and library
/// playlists read now, Navidrome's kept as they are. Stock Walkman: the mixes
/// read now; the library playlists are kept as the last sync wrote them
/// (only it knows which tracks are on the Walkman). Returns the plan and notes.
fn ipod_plan(
    result: &PullResult,
    index: &crate::likes::LibraryIndex,
) -> (crate::playlists::IpodPlan, Vec<String>) {
    use crate::playlists;
    let mut notes = Vec::new();
    let sel = &result.selection;
    let mut mixes = playlists::audiomuse_source(&result.mixes, index);
    mixes
        .playlists
        .retain(|p| sel.wants_playlist("audiomuse", &p.name, &p.id));
    let mut sources = vec![mixes];
    // a copy this app wrote of a playlist not chosen is removed
    let left_out =
        |origin: playlists::Origin, name: &str| !sel.wants_playlist(origin.as_str(), name, "");
    if !result.ipod {
        let dev = playlists::Device::stock(std::path::Path::new(&result.stock_dir));
        return (playlists::plan_device_with(&dev, sources, &left_out), notes);
    }
    match playlists::library_source(&result.playlist_dir, &result.source_dir, index) {
        Some(mut s) => {
            s.playlists.retain(|p| sel.wants_library_playlist(&p.name));
            sources.push(s)
        }
        None => notes
            .push("playlist folder not reachable; library playlists on the iPod kept".to_string()),
    }
    // as Choose music shows them: one per name, none mostly missing
    let dropped = playlists::drop_hidden(&mut sources, &|origin, p| {
        sel.includes_playlist(origin.as_str(), &p.name, &p.id)
    });
    playlists::hidden_notes(dropped, &mut notes);
    let dev = playlists::Device::ipod(std::path::Path::new(&result.ipod_root), &result.ipod_folder);
    (playlists::plan_device_with(&dev, sources, &left_out), notes)
}

pub fn commit(preview: &PullResult, dry_run: bool) -> PullResult {
    let mut result = preview.clone();
    if !result.error.is_empty() || !result.skipped.is_empty() {
        return result;
    }
    if let (Some(why), false) = (result.guard.refusal(&result.target), dry_run) {
        result.error = why.to_string();
        return result;
    }
    if result.stock {
        return commit_stock(result, dry_run);
    }
    if dry_run {
        result.log("dry run — nothing written");
        return result;
    }
    if !result.playlist_path.is_empty() {
        if let Err(err) = storage::write_text(&result.playlist_path, &result.playlist_body) {
            result.error = err.to_string();
            return result;
        }
        result.log(format!("wrote {}", result.playlist_path));
    }
    if !result.score_path.is_empty() {
        if let Err(err) = storage::write_text(&result.score_path, &result.score_body) {
            result.error = err.to_string();
            return result;
        }
        result.log(format!("wrote {}", result.score_path));
    }
    result.written = true;
    result
}

fn commit_stock(mut result: PullResult, dry_run: bool) -> PullResult {
    if dry_run {
        result.log("dry run — nothing written");
        result.log("Channels scores were not written");
        return result;
    }
    let index = crate::likes::LibraryIndex::from_catalog(&result.source_dir);
    commit_ipod(result, &index)
}

/// The mixes join the player's other playlists in one plan, so a mix is never
/// written next to a playlist of the same name.
fn commit_ipod(mut result: PullResult, index: &crate::likes::LibraryIndex) -> PullResult {
    use crate::playlists;
    if index.entries.is_empty() {
        result.error =
            "The library is not indexed yet (Index library first); playlists on the player kept"
                .into();
        return result;
    }
    let (plan, notes) = ipod_plan(&result, index);
    result.logs.extend(notes);
    match playlists::apply(&plan) {
        Ok((written, removed)) => result.log(format!(
            "{written} playlist file(s) written, {} unchanged, {removed} removed",
            plan.write.len() - written
        )),
        Err(e) => {
            result.error = e;
            return result;
        }
    }
    // the plan itself is already in the preview rows
    if result.ipod {
        result.log("Tracks the iPod lacks are copied next, then the iTunesDB is rebuilt");
    } else {
        result.log("Channels scores were not written");
    }
    result.written = true;
    result
}

pub fn preview_rows(result: &PullResult) -> Vec<String> {
    let mut rows = result.logs.clone();
    if !result.skipped.is_empty() {
        rows.insert(0, result.skipped.clone());
    }
    if !result.error.is_empty() {
        rows.insert(0, result.error.clone());
    }
    rows.push(format!(
        "{} mix(es), {} score(s)",
        result.mixes.len(),
        result.scores.len()
    ));
    rows
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    /// An AudioMuse on localhost that takes one request and answers it with
    /// `parts`, `pause` apart, then keeps the line open without a word.
    /// Returns its address and the request it got.
    fn server(parts: Vec<&'static str>, pause: Duration) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/playlists", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            let _ = tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
            for part in parts {
                if conn.write_all(part.as_bytes()).is_err() {
                    return; // the app hung up
                }
                thread::sleep(pause);
            }
            let _ = conn.read(&mut buf); // until the app hangs up
        });
        (url, rx)
    }

    const HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n";

    /// What `fetch_within` says of a server; fails if it is still waiting
    /// long after its limit.
    fn asked(limit: Duration, url: String) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || tx.send(fetch_within(limit, &url, "")));
        rx.recv_timeout(Duration::from_secs(20))
            .expect("still waiting for the server")
    }

    #[test]
    fn a_server_that_stalls_is_given_up_on() {
        let limit = Duration::from_millis(300);
        let mut trickle = vec![HEAD];
        trickle.extend([" "; 1000]);
        for (what, parts) in [
            ("says nothing", vec![]),
            ("stops half way", vec![HEAD, "{"]),
            ("never stops trickling", trickle),
        ] {
            let (url, _request) = server(parts, Duration::from_millis(40));
            assert_eq!(
                asked(limit, url),
                Err("the server gave no full answer within 300ms".into()),
                "a server that {what}"
            );
        }
    }

    #[test]
    fn a_slow_answer_within_the_limit_is_taken() {
        let parts = vec!["HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n", "{", "}"];
        let (url, request) = server(parts, Duration::from_millis(100));
        assert_eq!(fetch(&url, "key"), Ok("{}".into()));
        let request = request.recv().unwrap();
        assert!(request.contains("Authorization: Bearer key"), "{request}");
    }

    #[test]
    fn other_failures_keep_their_own_words() {
        let refused = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
        let (url, _request) = server(vec![refused], Duration::ZERO);
        let said = asked(Duration::from_secs(10), url).unwrap_err();
        assert!(said.contains("401"), "{said}");
    }

    /// A player of this kind in `dest`, and an AudioMuse with one mix and
    /// three pages of scores, of which the server fails to give `broken`.
    fn player(kind: &str, dest: &std::path::Path, broken: &'static str) -> AppConfig {
        let (url, _) = crate::podcast::testserver::serve(move |path, _| {
            use crate::podcast::testserver::response;
            let page = path.split("page=").nth(1).and_then(|p| p.chars().next());
            let body = match page {
                _ if !broken.is_empty() && path.contains(broken) => {
                    return response("500 Oops", &[], b"")
                }
                None => r#"{"Calm":[{"title":"Song","author":"Band"}]}"#.to_string(),
                Some(n) => format!(
                    r#"{{"tracks":[{{"artist":"Band","title":"Song {n}","tempo":120,"energy":0.1}}],"has_more":{}}}"#,
                    n < '3'
                ),
            };
            response("200 OK", &[], body.as_bytes())
        });
        let mut config = AppConfig {
            settings: walkman::SyncSettings::default(),
            credentials: Default::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        };
        config.settings.active_device = "p".into();
        let profile = walkman::DeviceProfile {
            allow_same_volume: true,
            internal_drive: dest.to_string_lossy().into_owned(),
            dest: "internal".into(),
            device_kind: kind.into(),
            ..Default::default()
        };
        config.settings.devices.insert("p".into(), profile);
        config.credentials.audiomuse_url = url;
        config
    }

    #[test]
    fn a_pull_reads_what_the_player_can_use() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("MUSIC");
        let pull = |kind: &str, broken| prepare(&player(kind, &music, broken), &mut |_| {});
        let kinds = [
            walkman::KIND_CINDER,
            walkman::KIND_STOCK,
            walkman::KIND_IPOD,
        ];
        for kind in kinds {
            let got = pull(kind, "");
            assert!(got.error.ends_with("is not connected"), "{}", got.error);
            assert!(got.target.is_empty() && got.mixes.is_empty());
        }
        std::fs::create_dir(&music).unwrap();

        let got = pull(walkman::KIND_CINDER, "");
        assert_eq!((got.error.as_str(), got.stock), ("", false));
        assert_eq!(got.logs, ["1 mix(es)", "3 score(s)"]);
        assert!(got.playlist_body.contains("Calm") && got.score_body.contains("Song 3"));

        let got = pull(walkman::KIND_CINDER, "page=3");
        assert!(got.error.contains("500"), "{}", got.error);
        assert_eq!(got.logs, ["1 mix(es)", "2 score(s)"]);

        let got = pull(walkman::KIND_STOCK, "page=");
        assert_eq!((got.error.as_str(), got.stock, got.ipod), ("", true, false));
        assert_eq!(got.logs, ["1 mix(es)", "Channels scores were not written"]);

        let got = pull(walkman::KIND_IPOD, "");
        assert!(
            got.error.contains("no iPod_Control folder"),
            "{}",
            got.error
        );
        for kind in &kinds[..2] {
            let got = pull(kind, "playlists");
            assert!(got.error.contains("500") && got.logs.is_empty());

            let mut config = player(kind, &music, "");
            config.settings.source_dir = dir.path().to_string_lossy().into_owned();
            let got = prepare(&config, &mut |_| {});
            assert!(got.error.starts_with("Will not write to"), "{}", got.error);
            assert!(got.target.is_empty() && got.mixes.is_empty());
        }
    }

    #[test]
    fn grouped_servers_become_separate_mixes() {
        let body = r#"{
          "multi_server": true,
          "servers": [{
            "server_name": "Default",
            "is_default": true,
            "playlists": {
              "Late_automatic": [
                {"item_id": "1", "title": "Night", "author": "Queen", "album": "Opera"}
              ],
              "Bus_instant": [
                {"item_id": "2", "title": "One", "artist": "U2"}
              ],
              "Sonic Fingerprint by AudioMuse-AI": [
                {"item_id": "3", "title": "Stay", "author": "Rihanna", "album": "Talk"}
              ]
            }
          }]
        }"#;
        let lists = playlists_from_json(body).unwrap();
        assert_eq!(lists.len(), 3, "{lists:?}");
        assert!(lists.iter().all(|item| item.id.starts_with("am:")));
        assert_eq!(
            lists
                .iter()
                .find(|item| item.kind == "automatic")
                .unwrap()
                .name,
            "Late"
        );
        assert_eq!(
            lists
                .iter()
                .find(|item| item.kind == "instant")
                .unwrap()
                .name,
            "Bus"
        );
        let rendered = render_playlists(&lists);
        let playlist_rows = rendered
            .lines()
            .filter(|line| line.starts_with("playlist\t"))
            .count();
        assert_eq!(playlist_rows, 3);
        assert!(rendered.contains("track\tam:Late_automatic\tQueen\tNight\tOpera"));
        assert!(rendered.contains("track\tam:Bus_instant\tU2\tOne\t"));
    }

    #[test]
    fn flat_playlist_map_still_parses() {
        let body = r#"{
          "Late_automatic": [
            {"title": "Night", "author": "Queen", "album": "Opera"},
            {"title": "", "author": "Queen"}
          ],
          "Sonic Fingerprint by AudioMuse-AI": [
            {"title": "One", "artist": "U2"}
          ]
        }"#;
        let lists = playlists_from_json(body).unwrap();
        assert_eq!(lists.len(), 2);
        let late = lists.iter().find(|item| item.name == "Late").unwrap();
        assert_eq!(late.tracks.len(), 1);
        assert_eq!(late.id, "am:Late_automatic");
    }
}
