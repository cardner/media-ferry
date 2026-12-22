//! ListenBrainz client: token check, loved tracks (feedback score 1), and listens.
//!
//! API: <https://listenbrainz.readthedocs.io/en/latest/users/api/>. A user token
//! (`Authorization: Token …`) authenticates every write. Loving a track needs a
//! MusicBrainz recording id, found with the metadata lookup endpoint.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::credentials::Credentials;
use crate::likes::{track_key, TrackMeta};

const USER_AGENT: &str = concat!("media-ferry/", env!("CARGO_PKG_VERSION"));
const MIN_INTERVAL: f64 = 0.1;
const FEEDBACK_PAGE: usize = 1000;
/// `MAX_ITEMS_PER_GET` for stats and listens.
const GET_PAGE: usize = 1000;
/// ListenBrainz only computes the top 1000 all-time recordings; stop well past that.
const STATS_MAX_PAGES: usize = 5;
/// ListenBrainz accepts up to 1000 listens per request; smaller batches keep one
/// bad row from holding back a whole log.
pub const LISTEN_BATCH: usize = 100;
/// ListenBrainz rejects `listened_at` before 2002-10-01.
pub const MIN_LISTENED_AT: i64 = 1_033_430_400;

/// `media_player` for listens whose log names no other player.
pub const DEFAULT_MEDIA_PLAYER: &str = "Sony Walkman";

/// In every error where the server refused the token.
pub const TOKEN_REJECTED: &str = "token rejected";

/// The error when ListenBrainz knows no recording for an artist and title.
pub const NO_MATCH: &str = "no MusicBrainz match on ListenBrainz";

#[derive(Debug, Clone)]
pub struct LbError(pub String);

impl LbError {
    pub fn token_rejected(&self) -> bool {
        self.0.contains(TOKEN_REJECTED)
    }

    /// ListenBrainz answered, but has no recording to love.
    pub fn no_match(&self) -> bool {
        self.0 == NO_MATCH
    }
}

impl std::fmt::Display for LbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for LbError {}

/// How a loved track is addressed when it is un-loved.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordingId {
    Mbid(String),
    Msid(String),
}

/// Plays of one recording, from the user's stats or recent listens.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingPlays {
    pub artist: String,
    pub track: String,
    pub release: String,
    /// All-time listen count (0 for a single recent listen).
    pub plays: u32,
    /// Unix seconds of the listen (0 for stats rows).
    pub last_played: i64,
}

/// One play to submit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listen {
    pub artist: String,
    pub track: String,
    pub release: String,
    pub listened_at: i64,
    pub track_number: String,
    pub duration_secs: u32,
    pub recording_mbid: String,
    /// `additional_info.media_player`; empty means a Sony Walkman.
    pub media_player: String,
}

pub struct ListenBrainz {
    pub api: String,
    pub token: String,
    pub username: String,
    ids: HashMap<String, RecordingId>,
    last_call: Instant,
    /// Opens the token's store at the first request, if it is in one.
    creds: Credentials,
}

impl ListenBrainz {
    /// `None` when no token is saved.
    pub fn new(creds: &Credentials) -> Option<Self> {
        if !creds.listenbrainz_ready() {
            return None;
        }
        Some(Self {
            api: creds.listenbrainz_api(),
            token: creds.listenbrainz_token.trim().to_string(),
            username: creds.listenbrainz_user.trim().to_string(),
            ids: HashMap::new(),
            last_call: Instant::now() - Duration::from_secs(1),
            creds: creds.clone(),
        })
    }

    fn throttle(&mut self) {
        let gap = self.last_call.elapsed().as_secs_f64();
        if gap < MIN_INTERVAL {
            std::thread::sleep(Duration::from_secs_f64(MIN_INTERVAL - gap));
        }
        self.last_call = Instant::now();
    }

    /// GET or POST JSON with retries on rate limits (429), 5xx, and network errors.
    fn request(
        &mut self,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, LbError> {
        if self.token.is_empty() {
            let token = self.creds.secret("listenbrainz_token");
            let token = token.map_err(|e| LbError(format!("ListenBrainz token: {e}")))?;
            self.token = token.trim().to_string();
        }
        let url = format!("{}{path}", self.api);
        let mut last_err = LbError("ListenBrainz request failed".into());
        for attempt in 0..5u32 {
            self.throttle();
            let mut req = if body.is_some() {
                ureq::post(&url)
            } else {
                ureq::get(&url)
            };
            req = req
                .set("User-Agent", USER_AGENT)
                .set("Authorization", &format!("Token {}", self.token))
                .timeout(Duration::from_secs(30));
            for (k, v) in query {
                req = req.query(k, v);
            }
            let result = match body {
                Some(b) => req.send_json(b),
                None => req.call(),
            };
            match result {
                Ok(resp) => {
                    wait_if_exhausted(&resp);
                    let text = resp.into_string().unwrap_or_default();
                    if text.trim().is_empty() {
                        return Ok(Value::Null);
                    }
                    return serde_json::from_str(&text)
                        .map_err(|e| LbError(format!("ListenBrainz: bad response ({e})")));
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let reset = reset_in(&resp);
                    let text = resp.into_string().unwrap_or_default();
                    last_err = LbError(status_error(code, &text));
                    if code == 429 {
                        std::thread::sleep(Duration::from_secs(reset.unwrap_or(2).clamp(1, 60)));
                        continue;
                    }
                    if code >= 500 {
                        std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
                        continue;
                    }
                    return Err(last_err);
                }
                Err(err) => {
                    last_err = LbError(format!("ListenBrainz: {err}"));
                    std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
                }
            }
        }
        Err(last_err)
    }

    /// Check the token. Returns the ListenBrainz user name it belongs to.
    pub fn validate_token(&mut self) -> Result<String, LbError> {
        let value = self.request("/1/validate-token", &[], None)?;
        if value.get("valid").and_then(Value::as_bool) != Some(true) {
            return Err(LbError(format!("ListenBrainz: {TOKEN_REJECTED}")));
        }
        let name = value
            .get("user_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.username = name.clone();
        Ok(name)
    }

    fn ensure_username(&mut self) -> Result<(), LbError> {
        if self.username.is_empty() {
            self.validate_token()?;
        }
        Ok(())
    }

    /// Tracks the user loved (feedback score 1), keyed like the other sources.
    pub fn loved_tracks(&mut self) -> Result<BTreeMap<String, TrackMeta>, LbError> {
        self.ensure_username()?;
        let path = format!(
            "/1/feedback/user/{}/get-feedback",
            path_segment(&self.username)
        );
        let mut loved = BTreeMap::new();
        let mut offset = 0usize;
        loop {
            let value = self.request(
                &path,
                &[
                    ("score", "1".into()),
                    ("count", FEEDBACK_PAGE.to_string()),
                    ("offset", offset.to_string()),
                    ("metadata", "true".into()),
                ],
                None,
            )?;
            let items = value
                .get("feedback")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in &items {
                if let Some((key, meta, id)) = parse_feedback(item) {
                    self.ids.insert(key.clone(), id);
                    loved.insert(key, meta);
                }
            }
            offset += items.len();
            let total = value
                .get("total_count")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(offset);
            if items.is_empty() || offset >= total {
                break;
            }
        }
        Ok(loved)
    }

    /// MusicBrainz recording id for an artist + title, if ListenBrainz can match it.
    pub fn lookup_recording(
        &mut self,
        artist: &str,
        title: &str,
    ) -> Result<Option<String>, LbError> {
        let value = self.request(
            "/1/metadata/lookup/",
            &[
                ("artist_name", artist.to_string()),
                ("recording_name", title.to_string()),
            ],
            None,
        )?;
        Ok(value
            .get("recording_mbid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }

    fn send_feedback(&mut self, id: &RecordingId, score: i32) -> Result<(), LbError> {
        let body = match id {
            RecordingId::Mbid(m) => json!({ "recording_mbid": m, "score": score }),
            RecordingId::Msid(m) => json!({ "recording_msid": m, "score": score }),
        };
        self.request("/1/feedback/recording-feedback", &[], Some(&body))
            .map(|_| ())
    }

    pub fn love(&mut self, artist: &str, title: &str) -> Result<(), LbError> {
        let mbid = self
            .lookup_recording(artist, title)?
            .ok_or_else(|| LbError(NO_MATCH.into()))?;
        let id = RecordingId::Mbid(mbid);
        self.send_feedback(&id, 1)?;
        self.ids.insert(track_key(artist, title), id);
        Ok(())
    }

    /// Clear the love. Uses the id from `loved_tracks` when there is one.
    pub fn unlove(&mut self, artist: &str, title: &str) -> Result<(), LbError> {
        let key = track_key(artist, title);
        let id = match self.ids.get(&key).cloned() {
            Some(id) => id,
            None => RecordingId::Mbid(
                self.lookup_recording(artist, title)?
                    .ok_or_else(|| LbError(NO_MATCH.into()))?,
            ),
        };
        self.send_feedback(&id, 0)?;
        self.ids.remove(&key);
        Ok(())
    }

    /// All-time listen counts per recording. ListenBrainz computes them about
    /// once a day and only for the user's top 1000 recordings; empty until the
    /// first stats run.
    pub fn recording_counts(&mut self) -> Result<Vec<RecordingPlays>, LbError> {
        self.ensure_username()?;
        let path = format!("/1/stats/user/{}/recordings", path_segment(&self.username));
        let mut out = Vec::new();
        for _ in 0..STATS_MAX_PAGES {
            let value = self.request(
                &path,
                &[
                    ("range", "all_time".into()),
                    ("count", GET_PAGE.to_string()),
                    ("offset", out.len().to_string()),
                ],
                None,
            )?;
            let (page, total) = parse_recording_stats(&value);
            let got = page.len();
            out.extend(page);
            if got == 0 || out.len() >= total {
                break;
            }
        }
        Ok(out)
    }

    /// Listens newer than `since` (Unix seconds), newest first, reading back at
    /// most `max_pages` pages of 1000. ListenBrainz asks clients not to page
    /// through a whole history, so the cap stays small.
    pub fn listens_since(
        &mut self,
        since: i64,
        max_pages: usize,
    ) -> Result<Vec<RecordingPlays>, LbError> {
        self.ensure_username()?;
        let path = format!("/1/user/{}/listens", path_segment(&self.username));
        let mut out: Vec<RecordingPlays> = Vec::new();
        let mut max_ts: Option<i64> = None;
        for _ in 0..max_pages {
            let mut query = vec![("count", GET_PAGE.to_string())];
            if let Some(ts) = max_ts {
                query.push(("max_ts", ts.to_string()));
            }
            let value = self.request(&path, &query, None)?;
            let page = parse_listens(&value);
            let Some(oldest) = page.iter().map(|l| l.last_played).min() else {
                break;
            };
            out.extend(page.into_iter().filter(|l| l.last_played > since));
            if oldest <= since {
                break;
            }
            max_ts = Some(oldest);
        }
        Ok(out)
    }

    /// Submit past plays (`listen_type: import`). Returns how many were sent.
    pub fn submit_listens(&mut self, listens: &[Listen]) -> Result<usize, LbError> {
        if listens.is_empty() {
            return Ok(0);
        }
        let body = listens_payload(listens);
        self.request("/1/submit-listens", &[], Some(&body))?;
        Ok(listens.len())
    }
}

pub fn listens_payload(listens: &[Listen]) -> Value {
    let payload: Vec<Value> = listens.iter().map(listen_json).collect();
    json!({ "listen_type": "import", "payload": payload })
}

fn listen_json(listen: &Listen) -> Value {
    let mut info = serde_json::Map::new();
    info.insert("submission_client".into(), json!("Media Ferry"));
    info.insert(
        "submission_client_version".into(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    let player = listen.media_player.trim();
    let player = if player.is_empty() {
        DEFAULT_MEDIA_PLAYER
    } else {
        player
    };
    info.insert("media_player".into(), json!(player));
    if !listen.track_number.trim().is_empty() {
        info.insert("tracknumber".into(), json!(listen.track_number.trim()));
    }
    if listen.duration_secs > 0 {
        info.insert(
            "duration_ms".into(),
            json!(u64::from(listen.duration_secs) * 1000),
        );
    }
    if is_mbid(&listen.recording_mbid) {
        info.insert("recording_mbid".into(), json!(listen.recording_mbid.trim()));
    }
    let mut meta = serde_json::Map::new();
    meta.insert("artist_name".into(), json!(listen.artist.trim()));
    meta.insert("track_name".into(), json!(listen.track.trim()));
    if !listen.release.trim().is_empty() {
        meta.insert("release_name".into(), json!(listen.release.trim()));
    }
    meta.insert("additional_info".into(), Value::Object(info));
    json!({ "listened_at": listen.listened_at, "track_metadata": Value::Object(meta) })
}

/// Rows and `total_recording_count` of a user recordings stats response
/// (`Null` when the stats are not computed yet, HTTP 204).
fn parse_recording_stats(value: &Value) -> (Vec<RecordingPlays>, usize) {
    let payload = value.get("payload");
    let text = |v: &Value, k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let rows: Vec<RecordingPlays> = payload
        .and_then(|p| p.get("recordings"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|r| RecordingPlays {
                    artist: text(r, "artist_name"),
                    track: text(r, "track_name"),
                    release: text(r, "release_name"),
                    plays: r.get("listen_count").and_then(Value::as_u64).unwrap_or(0) as u32,
                    last_played: 0,
                })
                .filter(|r| !r.artist.is_empty() && !r.track.is_empty() && r.plays > 0)
                .collect()
        })
        .unwrap_or_default();
    let total = payload
        .and_then(|p| p.get("total_recording_count"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);
    (rows, total)
}

fn parse_listens(value: &Value) -> Vec<RecordingPlays> {
    let text = |v: &Value, k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    value
        .get("payload")
        .and_then(|p| p.get("listens"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|l| {
                    let meta = l.get("track_metadata")?;
                    Some(RecordingPlays {
                        artist: text(meta, "artist_name"),
                        track: text(meta, "track_name"),
                        release: text(meta, "release_name"),
                        plays: 0,
                        last_played: l.get("listened_at").and_then(Value::as_i64)?,
                    })
                })
                .filter(|l| !l.artist.is_empty() && !l.track.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_feedback(item: &Value) -> Option<(String, TrackMeta, RecordingId)> {
    let meta = item.get("track_metadata")?;
    let artist = meta.get("artist_name").and_then(Value::as_str)?.trim();
    let title = meta.get("track_name").and_then(Value::as_str)?.trim();
    if artist.is_empty() || title.is_empty() {
        return None;
    }
    let text = |k: &str| {
        item.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let id = text("recording_mbid")
        .map(RecordingId::Mbid)
        .or_else(|| text("recording_msid").map(RecordingId::Msid))?;
    let when = item.get("created").and_then(Value::as_i64).unwrap_or(0);
    Some((
        track_key(artist, title),
        TrackMeta {
            artist: artist.to_string(),
            title: title.to_string(),
            when,
        },
        id,
    ))
}

/// 8-4-4-4-12 hex UUID, as MusicBrainz ids are.
pub fn is_mbid(value: &str) -> bool {
    let v = value.trim();
    let parts: Vec<&str> = v.split('-').collect();
    v.len() == 36
        && parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn reset_in(resp: &ureq::Response) -> Option<u64> {
    resp.header("X-RateLimit-Reset-In")
        .and_then(|v| v.trim().parse::<u64>().ok())
}

fn wait_if_exhausted(resp: &ureq::Response) {
    let remaining = resp
        .header("X-RateLimit-Remaining")
        .and_then(|v| v.trim().parse::<i64>().ok());
    if remaining == Some(0) {
        if let Some(secs) = reset_in(resp) {
            std::thread::sleep(Duration::from_secs(secs.clamp(1, 60)));
        }
    }
}

fn status_error(code: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect());
    match code {
        401 => format!("ListenBrainz: {TOKEN_REJECTED} (401) — check the token in Settings"),
        _ if detail.trim().is_empty() => format!("ListenBrainz: HTTP {code}"),
        _ => format!("ListenBrainz: HTTP {code} — {}", detail.trim()),
    }
}

fn path_segment(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_shape_matches_submit_listens() {
        let listens = vec![Listen {
            artist: "Boards of Canada".into(),
            track: "Roygbiv".into(),
            release: "Music Has the Right to Children".into(),
            listened_at: 1_700_000_000,
            track_number: "8".into(),
            duration_secs: 151,
            recording_mbid: "not-a-uuid".into(),
            media_player: String::new(),
        }];
        let body = listens_payload(&listens);
        assert_eq!(body["listen_type"], "import");
        let first = &body["payload"][0];
        assert_eq!(first["listened_at"], 1_700_000_000);
        let meta = &first["track_metadata"];
        assert_eq!(meta["artist_name"], "Boards of Canada");
        assert_eq!(meta["track_name"], "Roygbiv");
        assert_eq!(meta["release_name"], "Music Has the Right to Children");
        assert_eq!(meta["additional_info"]["duration_ms"], 151_000);
        assert_eq!(meta["additional_info"]["tracknumber"], "8");
        assert!(meta["additional_info"].get("recording_mbid").is_none());
    }

    #[test]
    fn recording_stats_parse_and_204_is_empty() {
        let value = json!({"payload": {
            "recordings": [
                {"artist_name": "Queen", "track_name": "Night", "release_name": "Opera", "listen_count": 12, "recording_mbid": "x"},
                {"artist_name": "", "track_name": "No Artist", "listen_count": 3},
                {"artist_name": "B", "track_name": "No Count"}
            ],
            "total_recording_count": 3, "range": "all_time"
        }});
        let (rows, total) = parse_recording_stats(&value);
        assert_eq!(total, 3);
        assert_eq!(
            rows,
            vec![RecordingPlays {
                artist: "Queen".into(),
                track: "Night".into(),
                release: "Opera".into(),
                plays: 12,
                last_played: 0
            }]
        );
        assert_eq!(parse_recording_stats(&Value::Null), (Vec::new(), 0));
    }

    #[test]
    fn listens_parse_time_and_tags() {
        let value = json!({"payload": {"count": 2, "listens": [
            {"listened_at": 1_700_000_500, "track_metadata": {"artist_name": "Queen", "track_name": "Night", "release_name": "Opera"}},
            {"track_metadata": {"artist_name": "No", "track_name": "Time"}}
        ]}});
        let rows = parse_listens(&value);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].last_played, 1_700_000_500);
        assert_eq!(rows[0].release, "Opera");
    }

    #[test]
    fn media_player_defaults_to_walkman_and_can_be_named() {
        let mut listen = Listen {
            artist: "A".into(),
            track: "T".into(),
            listened_at: 1_700_000_000,
            ..Listen::default()
        };
        assert_eq!(
            listen_json(&listen)["track_metadata"]["additional_info"]["media_player"],
            "Sony Walkman"
        );
        listen.media_player = "iPod (RepriseOS)".into();
        assert_eq!(
            listen_json(&listen)["track_metadata"]["additional_info"]["media_player"],
            "iPod (RepriseOS)"
        );
    }

    #[test]
    fn empty_release_is_omitted_and_valid_mbid_kept() {
        let listen = Listen {
            artist: "A".into(),
            track: "T".into(),
            listened_at: 1_700_000_000,
            recording_mbid: "a1b2c3d4-0000-1111-2222-333344445555".into(),
            ..Listen::default()
        };
        let v = listen_json(&listen);
        assert!(v["track_metadata"].get("release_name").is_none());
        assert_eq!(
            v["track_metadata"]["additional_info"]["recording_mbid"],
            "a1b2c3d4-0000-1111-2222-333344445555"
        );
    }

    #[test]
    fn feedback_rows_parse_with_mbid_or_msid() {
        let with_mbid = json!({
            "created": 1_690_000_000,
            "recording_mbid": "a1b2c3d4-0000-1111-2222-333344445555",
            "recording_msid": "ffffffff-0000-1111-2222-333344445555",
            "score": 1,
            "track_metadata": {"artist_name": "Björk", "track_name": "Jóga"}
        });
        let (key, meta, id) = parse_feedback(&with_mbid).unwrap();
        assert_eq!(key, track_key("Björk", "Jóga"));
        assert_eq!(meta.when, 1_690_000_000);
        assert_eq!(
            id,
            RecordingId::Mbid("a1b2c3d4-0000-1111-2222-333344445555".into())
        );

        let msid_only = json!({
            "recording_mbid": null,
            "recording_msid": "ffffffff-0000-1111-2222-333344445555",
            "track_metadata": {"artist_name": "X", "track_name": "Y"}
        });
        assert!(matches!(
            parse_feedback(&msid_only).unwrap().2,
            RecordingId::Msid(_)
        ));

        let no_meta = json!({"recording_mbid": "a1b2c3d4-0000-1111-2222-333344445555"});
        assert!(parse_feedback(&no_meta).is_none());
    }

    #[test]
    fn mbid_check() {
        assert!(is_mbid("a1b2c3d4-0000-1111-2222-333344445555"));
        assert!(!is_mbid(""));
        assert!(!is_mbid("a1b2c3d4000011112222333344445555"));
        assert!(!is_mbid("g1b2c3d4-0000-1111-2222-333344445555"));
    }

    #[test]
    fn unauthorized_is_marked_as_token_rejected() {
        let err = LbError(status_error(
            401,
            r#"{"code":401,"error":"Invalid authorization token."}"#,
        ));
        assert!(err.token_rejected());
        let other = LbError(status_error(400, r#"{"code":400,"error":"bad listen"}"#));
        assert!(!other.token_rejected());
        assert!(other.0.contains("bad listen"));
    }

    #[test]
    fn user_names_are_escaped_in_paths() {
        assert_eq!(path_segment("rob w/c"), "rob%20w%2Fc");
    }
}
