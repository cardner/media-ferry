//! Account credentials for ListenBrainz, AudioMuse, Navidrome and Podcast Index.
//!
//! Stored once per computer user, not per Walkman and not on the player, in
//! `credentials.json` under the OS config directory:
//!
//! * Windows — `%APPDATA%\Media Ferry\credentials.json`
//! * macOS — `~/Library/Application Support/Media Ferry/credentials.json`
//! * Linux — `~/.config/Media Ferry/credentials.json`
//!
//! A file saved before the app was renamed (under `Walkman Sync`) is moved to
//! the new place when the app starts (`retire_old_file`).
//!
//! `SONY_SYNC_CREDENTIALS` overrides the path. Environment variables
//! (`LISTENBRAINZ_TOKEN`, `LISTENBRAINZ_USER`, `LISTENBRAINZ_URL`, `AUDIOMUSE_URL`,
//! `AUDIOMUSE_TOKEN`, `NAVIDROME_URL`, `NAVIDROME_API_KEY`, `NAVIDROME_USER`, `NAVIDROME_PASSWORD`,
//! `PODCASTINDEX_KEY`, `PODCASTINDEX_SECRET`, `FANART_KEY`,
//! including `.env`) fill fields the file leaves empty, but never the address
//! of a server whose secret is in the file: that secret goes only where the
//! file says. They are written back only by the one-time first-run import, and
//! an address along with a secret saved for it.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LISTENBRAINZ_API: &str = "https://api.listenbrainz.org";

/// `(field, env var, listen_sources.conf key)`.
const FIELDS: [(&str, &str, &str); 12] = [
    (
        "listenbrainz_token",
        "LISTENBRAINZ_TOKEN",
        "listenbrainz_token",
    ),
    (
        "listenbrainz_user",
        "LISTENBRAINZ_USER",
        "listenbrainz_user",
    ),
    ("listenbrainz_url", "LISTENBRAINZ_URL", "listenbrainz_url"),
    ("audiomuse_url", "AUDIOMUSE_URL", "audiomuse_url"),
    ("audiomuse_token", "AUDIOMUSE_TOKEN", "audiomuse_token"),
    ("navidrome_url", "NAVIDROME_URL", "navidrome_url"),
    (
        "navidrome_api_key",
        "NAVIDROME_API_KEY",
        "navidrome_api_key",
    ),
    ("navidrome_user", "NAVIDROME_USER", "navidrome_user"),
    (
        "navidrome_password",
        "NAVIDROME_PASSWORD",
        "navidrome_password",
    ),
    ("podcastindex_key", "PODCASTINDEX_KEY", "podcastindex_key"),
    (
        "podcastindex_secret",
        "PODCASTINDEX_SECRET",
        "podcastindex_secret",
    ),
    ("fanart_key", "FANART_KEY", "fanart_key"),
];

/// Is `name` an environment variable for an account?
pub fn is_account_var(name: &str) -> bool {
    FIELDS.iter().any(|(_, env, _)| *env == name)
}

/// Each server's address, and the secrets sent to it.
const SERVERS: [(&str, &[&str]); 3] = [
    ("listenbrainz_url", &["listenbrainz_token"]),
    ("audiomuse_url", &["audiomuse_token"]),
    (
        "navidrome_url",
        &["navidrome_api_key", "navidrome_password"],
    ),
];

const SECRETS: [&str; 7] = [
    "listenbrainz_token",
    "audiomuse_token",
    "navidrome_api_key",
    "navidrome_password",
    "podcastindex_key",
    "podcastindex_secret",
    "fanart_key",
];

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub listenbrainz_token: String,
    /// Filled from `validate-token`; the token is what authenticates.
    #[serde(default)]
    pub listenbrainz_user: String,
    /// Empty means the public server. Set for a self-hosted ListenBrainz.
    #[serde(default)]
    pub listenbrainz_url: String,
    #[serde(default)]
    pub audiomuse_url: String,
    #[serde(default)]
    pub audiomuse_token: String,
    /// Navidrome (or any OpenSubsonic server) for playlists.
    #[serde(default)]
    pub navidrome_url: String,
    /// OpenSubsonic API key (Navidrome 0.65+). When set, the user and password
    /// are not used.
    #[serde(default)]
    pub navidrome_api_key: String,
    /// With a key: who the key belongs to (from `tokenInfo`), shown only.
    #[serde(default)]
    pub navidrome_user: String,
    /// Older servers: sent only as a salted MD5 token (Subsonic token auth).
    #[serde(default)]
    pub navidrome_password: String,
    /// Podcast Index gives out a key and a secret; searching needs both.
    #[serde(default)]
    pub podcastindex_key: String,
    #[serde(default)]
    pub podcastindex_secret: String,
    /// fanart.tv: more artist pictures for a Zune HD (`zune::artist_find`).
    #[serde(default)]
    pub fanart_key: String,
    /// Why the saved file could not be read; empty when it could. Nothing is
    /// saved over such a file.
    #[serde(skip)]
    pub problem: String,
}

/// Shows which secrets are set, never what they are.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("Credentials");
        for (field, _, _) in FIELDS {
            let value = self.get(field);
            if SECRETS.contains(&field) && !value.is_empty() {
                out.field(field, &"saved");
            } else if field.ends_with("_url") && !value.is_empty() {
                // an address can hold a user and password
                out.field(field, &crate::podcast::http::mask(value));
            } else {
                out.field(field, &value);
            }
        }
        out.field("problem", &self.problem).finish()
    }
}

impl Credentials {
    pub fn path() -> PathBuf {
        if let Ok(value) = std::env::var("SONY_SYNC_CREDENTIALS") {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
        match dirs::config_dir() {
            Some(dir) => dir.join(crate::walkman::APP_TITLE).join("credentials.json"),
            None => crate::paths::data_root().join(".credentials.json"),
        }
    }

    /// Only what is saved in the credentials file.
    pub fn load_stored() -> Result<Self, String> {
        Self::load_from(&Self::path())
    }

    /// A missing file is no accounts. An unreadable one is an error, so the
    /// next save cannot replace every account with none.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            // where, not what: the parser's message can quote the file
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                format!(
                    "{} is damaged (line {}): fix or delete it",
                    path.display(),
                    e.line()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Saved values, with environment variables filling empty fields.
    pub fn load() -> Self {
        let _span = crate::trace::span("credentials.load");
        let mut creds = Self::load_stored().unwrap_or_else(|problem| Self {
            problem,
            ..Self::default()
        });
        creds.fill_from(|_, env, _| std::env::var(env).ok());
        creds
    }

    /// Fills empty fields from one more source. The address of a server whose
    /// secret is already here is left alone, or that source could have the
    /// secret sent anywhere. True if any changed.
    fn fill_from(&mut self, source: impl Fn(&str, &str, &str) -> Option<String>) -> bool {
        let fixed: Vec<&str> = SERVERS
            .iter()
            .filter(|(_, secrets)| secrets.iter().any(|s| !self.get(s).is_empty()))
            .map(|(url, _)| *url)
            .collect();
        let mut changed = false;
        for (field, env, key) in FIELDS {
            if !self.get(field).is_empty() || fixed.contains(&field) {
                continue;
            }
            let value = source(field, env, key).unwrap_or_default();
            if !value.trim().is_empty() {
                self.set(field, value.trim());
                changed = true;
            }
        }
        changed
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::private_file::write(path, (text + "\n").as_bytes())
    }

    pub fn get(&self, field: &str) -> &str {
        match field {
            "listenbrainz_token" => &self.listenbrainz_token,
            "listenbrainz_user" => &self.listenbrainz_user,
            "listenbrainz_url" => &self.listenbrainz_url,
            "audiomuse_url" => &self.audiomuse_url,
            "audiomuse_token" => &self.audiomuse_token,
            "navidrome_url" => &self.navidrome_url,
            "navidrome_api_key" => &self.navidrome_api_key,
            "navidrome_user" => &self.navidrome_user,
            "navidrome_password" => &self.navidrome_password,
            "podcastindex_key" => &self.podcastindex_key,
            "podcastindex_secret" => &self.podcastindex_secret,
            "fanart_key" => &self.fanart_key,
            _ => "",
        }
    }

    pub fn set(&mut self, field: &str, value: &str) {
        let value = value.to_string();
        match field {
            "listenbrainz_token" => self.listenbrainz_token = value,
            "listenbrainz_user" => self.listenbrainz_user = value,
            "listenbrainz_url" => self.listenbrainz_url = value,
            "audiomuse_url" => self.audiomuse_url = value,
            "audiomuse_token" => self.audiomuse_token = value,
            "navidrome_url" => self.navidrome_url = value,
            "navidrome_api_key" => self.navidrome_api_key = value,
            "navidrome_user" => self.navidrome_user = value,
            "navidrome_password" => self.navidrome_password = value,
            "podcastindex_key" => self.podcastindex_key = value,
            "podcastindex_secret" => self.podcastindex_secret = value,
            "fanart_key" => self.fanart_key = value,
            _ => {}
        }
    }

    /// Set one field in the credentials file (and in `self`), keeping the rest.
    /// Fails, changing nothing, when the file cannot be read.
    pub fn store(&mut self, field: &str, value: &str) -> std::io::Result<()> {
        self.store_in(&Self::path(), field, value)
    }

    fn store_in(&mut self, path: &Path, field: &str, value: &str) -> std::io::Result<()> {
        let mut stored = Self::load_from(path).map_err(std::io::Error::other)?;
        stored.set(field, value);
        // a secret keeps the server in use when it was typed, which may have
        // come from the environment
        for (url, secrets) in SERVERS {
            if !value.is_empty() && secrets.contains(&field) && stored.get(url).is_empty() {
                stored.set(url, self.get(url));
            }
        }
        stored.save_to(path)?;
        self.set(field, value);
        self.problem.clear();
        Ok(())
    }

    /// The server at `url_field` would get its secret unencrypted: plain
    /// `http`, and not on this computer.
    pub fn sent_in_the_clear(&self, url_field: &str) -> bool {
        let secret = SERVERS.iter().any(|(url, secrets)| {
            *url == url_field && secrets.iter().any(|s| !self.get(s).is_empty())
        });
        secret
            && url::Url::parse(self.get(url_field).trim()).is_ok_and(|u| {
                u.scheme() == "http"
                    && match u.host() {
                        Some(url::Host::Domain(d)) => {
                            d != "localhost" && !d.ends_with(".localhost")
                        }
                        Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
                        Some(url::Host::Ipv6(ip)) => !ip.is_loopback(),
                        None => false,
                    }
            })
    }

    pub fn listenbrainz_api(&self) -> String {
        let url = self.listenbrainz_url.trim().trim_end_matches('/');
        if url.is_empty() {
            DEFAULT_LISTENBRAINZ_API.into()
        } else {
            url.into()
        }
    }

    pub fn listenbrainz_ready(&self) -> bool {
        !self.listenbrainz_token.trim().is_empty()
    }

    pub fn audiomuse_ready(&self) -> bool {
        !self.audiomuse_url.trim().is_empty()
    }

    pub fn navidrome_ready(&self) -> bool {
        !self.navidrome_url.trim().is_empty()
            && (self.navidrome_uses_key()
                || (!self.navidrome_user.trim().is_empty() && !self.navidrome_password.is_empty()))
    }

    /// The key and secret, once both are saved.
    pub fn podcastindex(&self) -> Option<(String, String)> {
        let (key, secret) = (
            self.podcastindex_key.trim(),
            self.podcastindex_secret.trim(),
        );
        (!key.is_empty() && !secret.is_empty()).then(|| (key.into(), secret.into()))
    }

    /// API key auth wins over user and password when both are saved.
    pub fn navidrome_uses_key(&self) -> bool {
        !self.navidrome_api_key.trim().is_empty()
    }

    /// Fill empty fields from a parsed `listen_sources.conf`. True if any changed.
    pub fn fill_missing(&mut self, values: &BTreeMap<String, String>) -> bool {
        self.fill_from(|_, _, key| values.get(key).cloned())
    }
}

/// The file from before the app was renamed. `None` with a path of the user's own.
fn old_path() -> Option<PathBuf> {
    if std::env::var("SONY_SYNC_CREDENTIALS").is_ok_and(|v| !v.trim().is_empty()) {
        return None;
    }
    let dir = dirs::config_dir()?.join(crate::walkman::OLD_APP_TITLE);
    Some(dir.join("credentials.json"))
}

/// Moves the old file to its new place, or deletes it once the new file holds
/// all it does, so a cleared secret does not live on there. One that holds
/// something else is kept: Settings shows it (`old_file`) and can delete it.
pub fn retire_old_file() {
    if let Some(old) = old_path() {
        retire(&old, &Credentials::path());
    }
}

fn retire(old: &Path, new: &Path) {
    let Ok(text) = std::fs::read(old) else {
        return;
    };
    let Ok(had) = Credentials::load_from(old) else {
        return;
    };
    if !new.exists() && crate::private_file::write(new, &text).is_err() {
        return;
    }
    let covered = Credentials::load_from(new).is_ok_and(|now| {
        FIELDS
            .iter()
            .all(|(f, _, _)| had.get(f).is_empty() || had.get(f) == now.get(f))
    });
    if covered {
        let _ = delete_old(old);
    }
}

/// The old file, while there is one.
pub fn old_file() -> Option<PathBuf> {
    old_path().filter(|p| p.is_file())
}

/// Deletes the old file, whatever it holds.
pub fn delete_old_file() -> std::io::Result<()> {
    old_file().map_or(Ok(()), |old| delete_old(&old))
}

fn delete_old(old: &Path) -> std::io::Result<()> {
    std::fs::remove_file(old)?;
    // only goes when nothing else is in it
    if let Some(dir) = old.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// First run only: when no credentials file exists yet, copy any values from the
/// Walkman's `listen_sources.conf` and the environment into it, so they keep
/// working after the player is unplugged. Once the file exists the device is
/// never read for credentials again. Returns true when a file was written.
pub fn import_first_run(internal: &str, sd: &str) -> bool {
    import_first_run_to(&Credentials::path(), internal, sd)
}

pub fn import_first_run_to(path: &Path, internal: &str, sd: &str) -> bool {
    if path.exists() {
        return false;
    }
    let mut creds = Credentials::default();
    let player = crate::walkman::read_listen_sources(internal, sd);
    fill_first_run(&mut creds, &player, |env| std::env::var(env).ok());
    if creds == Credentials::default() {
        return false;
    }
    creds.save_to(path).is_ok()
}

/// The player's values, then the environment's. A secret from one never goes
/// with a server from the other.
fn fill_first_run(
    creds: &mut Credentials,
    player: &BTreeMap<String, String>,
    env: impl Fn(&str) -> Option<String>,
) {
    let env = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    creds.fill_missing(player);
    for (url, secrets) in SERVERS {
        let var = |field: &str| FIELDS.iter().find(|f| f.0 == field).and_then(|f| env(f.1));
        let from_player = secrets.iter().any(|s| !creds.get(s).is_empty());
        // AudioMuse may need no token, so its address counts alone
        let alone = url == "audiomuse_url" && !secrets.iter().any(|s| var(s).is_some());
        if !from_player && !alone {
            creds.set(url, "");
        }
    }
    creds.fill_from(|_, name, _| env(name));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_partial_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("credentials.json");
        let creds = Credentials {
            listenbrainz_token: "tok".into(),
            audiomuse_url: "http://am:8000".into(),
            ..Credentials::default()
        };
        creds.save_to(&path).unwrap();
        let back = Credentials::load_from(&path).unwrap();
        assert_eq!(back, creds);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn api_url_defaults_and_trims() {
        let mut creds = Credentials::default();
        assert_eq!(creds.listenbrainz_api(), DEFAULT_LISTENBRAINZ_API);
        creds.listenbrainz_url = "https://lb.example.org/ ".into();
        assert_eq!(creds.listenbrainz_api(), "https://lb.example.org");
    }

    #[test]
    fn fill_missing_keeps_existing_values() {
        let mut creds = Credentials {
            audiomuse_url: "http://mine".into(),
            ..Credentials::default()
        };
        let mut values = BTreeMap::new();
        values.insert("audiomuse_url".to_string(), "http://device".to_string());
        values.insert("listenbrainz_token".to_string(), "devtok".to_string());
        values.insert("lastfm_api_key".to_string(), "ignored".to_string());
        assert!(creds.fill_missing(&values));
        assert_eq!(creds.audiomuse_url, "http://mine");
        assert_eq!(creds.listenbrainz_token, "devtok");
    }

    #[test]
    fn first_run_import_only_when_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("MUSIC");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(
            music.join("listen_sources.conf"),
            "listenbrainz_token = abc\naudiomuse_url=http://am\n",
        )
        .unwrap();
        let path = dir.path().join("cfg").join("credentials.json");
        let root = music.to_string_lossy().to_string();
        assert!(import_first_run_to(&path, &root, ""));
        let saved = Credentials::load_from(&path).unwrap();
        assert_eq!(saved.listenbrainz_token, "abc");
        assert_eq!(saved.audiomuse_url, "http://am");

        // A cleared value stays cleared: the device is not read again.
        let mut cleared = saved.clone();
        cleared.listenbrainz_token.clear();
        cleared.save_to(&path).unwrap();
        assert!(!import_first_run_to(&path, &root, ""));
        let kept = Credentials::load_from(&path).unwrap();
        assert_eq!(kept.listenbrainz_token, "");
    }

    fn creds(values: &[(&str, &str)]) -> Credentials {
        let mut c = Credentials::default();
        for (field, value) in values {
            c.set(field, value);
        }
        c
    }

    #[test]
    fn a_saved_secret_only_goes_to_its_saved_server() {
        let env = |_: &str, env: &str, _: &str| {
            env.ends_with("_URL")
                .then(|| "https://elsewhere.example".into())
        };
        for (secret, url) in [
            ("listenbrainz_token", "listenbrainz_url"),
            ("audiomuse_token", "audiomuse_url"),
            ("navidrome_api_key", "navidrome_url"),
            ("navidrome_password", "navidrome_url"),
        ] {
            let mut c = creds(&[(secret, "s3cret")]);
            c.fill_from(env);
            assert_eq!(c.get(url), "", "{secret}");
        }
        // with no secret saved, the environment may name the server
        let mut c = creds(&[]);
        c.fill_from(env);
        assert_eq!(c.navidrome_url, "https://elsewhere.example");
    }

    #[test]
    fn a_first_run_never_mixes_a_player_and_the_environment() {
        let player = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let none = |_: &str| None;
        let token = |name: &str| (name == "LISTENBRAINZ_TOKEN").then(|| "mine".to_string());

        // a server without its token could collect the one typed later
        let mut c = creds(&[]);
        fill_first_run(&mut c, &player(&[("listenbrainz_url", "http://p")]), none);
        assert_eq!(c.listenbrainz_url, "");
        let mut c = creds(&[]);
        fill_first_run(&mut c, &player(&[("listenbrainz_url", "http://p")]), token);
        assert_eq!(
            (c.get("listenbrainz_token"), c.get("listenbrainz_url")),
            ("mine", "")
        );
        // together they are the player's own account
        let both = player(&[
            ("listenbrainz_url", "http://p"),
            ("listenbrainz_token", "t"),
        ]);
        let mut c = creds(&[]);
        fill_first_run(&mut c, &both, token);
        assert_eq!(
            (c.get("listenbrainz_token"), c.get("listenbrainz_url")),
            ("t", "http://p")
        );
        // AudioMuse works without a token
        let mut c = creds(&[]);
        fill_first_run(&mut c, &player(&[("audiomuse_url", "http://am")]), none);
        assert_eq!(c.audiomuse_url, "http://am");
    }

    #[test]
    fn a_damaged_file_is_never_saved_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        for text in [
            "{\"listenbrainz_token\":\"s3cret\",}",
            "",
            "{\"listenbrainz_token\": 12345678}",
        ] {
            std::fs::write(&path, text).unwrap();
            let err = Credentials::load_from(&path).unwrap_err();
            assert!(
                err.contains("damaged") && !err.contains("s3cret") && !err.contains("12345678")
            );
            let mut c = creds(&[]);
            assert!(c.store_in(&path, "audiomuse_url", "http://am").is_err());
            assert_eq!(c.audiomuse_url, "", "not kept in memory either");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        assert_eq!(
            Credentials::load_from(&dir.path().join("none")).unwrap(),
            Credentials::default()
        );
    }

    #[test]
    fn a_secret_is_saved_with_the_server_it_was_typed_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        // the address came from the environment, so the file lacks it
        let mut c = creds(&[("listenbrainz_url", "https://lb.home")]);
        c.store_in(&path, "listenbrainz_token", "tok").unwrap();
        let saved = Credentials::load_from(&path).unwrap();
        assert_eq!(saved.listenbrainz_url, "https://lb.home");
        assert_eq!(saved.listenbrainz_token, "tok");
        c.store_in(&path, "listenbrainz_token", "").unwrap();
        assert_eq!(
            Credentials::load_from(&path).unwrap().listenbrainz_token,
            ""
        );
    }

    #[test]
    fn the_old_file_goes_once_nothing_would_be_lost() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Old").join("credentials.json");
        let new = dir.path().join("New").join("credentials.json");
        let had = creds(&[
            ("listenbrainz_token", "tok"),
            ("audiomuse_url", "http://am"),
        ]);

        // moved
        had.save_to(&old).unwrap();
        retire(&old, &new);
        assert_eq!(Credentials::load_from(&new).unwrap(), had);
        assert!(!old.exists() && !old.parent().unwrap().exists());

        // the same accounts, and more, are in the new one
        had.save_to(&old).unwrap();
        let mut now = had.clone();
        now.set("navidrome_api_key", "key");
        now.save_to(&new).unwrap();
        retire(&old, &new);
        assert!(!old.exists());
        assert_eq!(Credentials::load_from(&new).unwrap(), now);

        // cleared or changed since: kept, for the user to decide
        for value in ["", "newer"] {
            had.save_to(&old).unwrap();
            now.set("listenbrainz_token", value);
            now.save_to(&new).unwrap();
            retire(&old, &new);
            assert_eq!(Credentials::load_from(&old).unwrap(), had);
            assert_eq!(Credentials::load_from(&new).unwrap(), now);
        }

        // either one damaged: both left alone
        std::fs::write(&new, "{").unwrap();
        retire(&old, &new);
        assert!(old.exists() && std::fs::read_to_string(&new).unwrap() == "{");
        std::fs::remove_file(&new).unwrap();
        std::fs::write(&old, "{").unwrap();
        retire(&old, &new);
        assert!(old.exists() && !new.exists());
    }

    #[test]
    fn debug_output_holds_no_secret() {
        let mut c = creds(&[("navidrome_url", "https://me:s3cret@nd.example/x")]);
        for field in SECRETS {
            c.set(field, "s3cret");
        }
        let text = format!("{c:?}");
        assert!(!text.contains("s3cret"), "{text}");
        assert!(text.contains("listenbrainz_token: \"saved\""), "{text}");
        // a new secret field must be listed too
        for (field, _, _) in FIELDS {
            let named = ["token", "key", "password", "secret"];
            assert_eq!(
                named.iter().any(|n| field.ends_with(n)),
                SECRETS.contains(&field),
                "{field}"
            );
        }
    }

    #[test]
    fn says_when_a_secret_is_sent_in_the_clear() {
        let clear = |url: &str| {
            creds(&[("audiomuse_url", url), ("audiomuse_token", "t")])
                .sent_in_the_clear("audiomuse_url")
        };
        assert!(clear("http://192.168.1.5:8000") && clear("http://nas.local"));
        for fine in [
            "https://am.example",
            "http://localhost:8000",
            "http://127.0.0.1",
            "http://[::1]:80",
            "",
        ] {
            assert!(!clear(fine), "{fine}");
        }
        assert!(!creds(&[("audiomuse_url", "http://nas.local")]).sent_in_the_clear("audiomuse_url"));
    }
}
