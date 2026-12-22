//! Account credentials for ListenBrainz, AudioMuse and Navidrome.
//!
//! Stored once per computer user, not per Walkman and not on the player, in
//! `credentials.json` under the OS config directory:
//!
//! * Windows — `%APPDATA%\Media Ferry\credentials.json`
//! * macOS — `~/Library/Application Support/Media Ferry/credentials.json`
//! * Linux — `~/.config/Media Ferry/credentials.json`
//!
//! A file saved before the app was renamed (under `Walkman Sync`) is copied to
//! the new place the first time it is looked for.
//!
//! `SONY_SYNC_CREDENTIALS` overrides the path. Environment variables
//! (`LISTENBRAINZ_TOKEN`, `LISTENBRAINZ_USER`, `LISTENBRAINZ_URL`, `AUDIOMUSE_URL`,
//! `AUDIOMUSE_TOKEN`, `NAVIDROME_URL`, `NAVIDROME_API_KEY`, `NAVIDROME_USER`, `NAVIDROME_PASSWORD`,
//! including `.env`) fill fields the file leaves empty; they
//! are never written back except by the one-time first-run import.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LISTENBRAINZ_API: &str = "https://api.listenbrainz.org";

/// `(field, env var, listen_sources.conf key)`.
const FIELDS: [(&str, &str, &str); 10] = [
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
    ("fanart_key", "FANART_KEY", "fanart_key"),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// fanart.tv: more artist pictures for a Zune HD (`zune::artist_find`).
    #[serde(default)]
    pub fanart_key: String,
}

impl Credentials {
    pub fn path() -> PathBuf {
        if let Ok(value) = std::env::var("SONY_SYNC_CREDENTIALS") {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
        match dirs::config_dir() {
            Some(dir) => {
                let path = dir.join(crate::walkman::APP_TITLE).join("credentials.json");
                let old = dir
                    .join(crate::walkman::OLD_APP_TITLE)
                    .join("credentials.json");
                if !path.exists() && old.is_file() {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::copy(&old, &path);
                }
                path
            }
            None => crate::paths::data_root().join(".credentials.json"),
        }
    }

    /// Only what is saved in the credentials file.
    pub fn load_stored() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Saved values, with environment variables filling empty fields.
    pub fn load() -> Self {
        let _span = crate::trace::span("credentials.load");
        let mut creds = Self::load_stored();
        for (field, env, _) in FIELDS {
            if creds.get(field).is_empty() {
                if let Ok(value) = std::env::var(env) {
                    creds.set(field, value.trim());
                }
            }
        }
        creds
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text + "\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path)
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
            "fanart_key" => self.fanart_key = value,
            _ => {}
        }
    }

    /// Set one field in the credentials file (and in `self`), keeping the rest.
    pub fn store(&mut self, field: &str, value: &str) -> std::io::Result<()> {
        let mut stored = Self::load_stored();
        stored.set(field, value);
        stored.save()?;
        self.set(field, value);
        Ok(())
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

    /// API key auth wins over user and password when both are saved.
    pub fn navidrome_uses_key(&self) -> bool {
        !self.navidrome_api_key.trim().is_empty()
    }

    /// Fill empty fields from a parsed `listen_sources.conf`. True if any changed.
    pub fn fill_missing(&mut self, values: &BTreeMap<String, String>) -> bool {
        let mut changed = false;
        for (field, _, key) in FIELDS {
            if self.get(field).is_empty() {
                if let Some(value) = values.get(key).filter(|v| !v.is_empty()) {
                    self.set(field, value);
                    changed = true;
                }
            }
        }
        changed
    }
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
    creds.fill_missing(&crate::walkman::read_listen_sources(internal, sd));
    for (field, env, _) in FIELDS {
        if creds.get(field).is_empty() {
            if let Ok(value) = std::env::var(env) {
                creds.set(field, value.trim());
            }
        }
    }
    if creds == Credentials::default() {
        return false;
    }
    creds.save_to(path).is_ok()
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
        let back = Credentials::load_from(&path);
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
        let saved = Credentials::load_from(&path);
        assert_eq!(saved.listenbrainz_token, "abc");
        assert_eq!(saved.audiomuse_url, "http://am");

        // A cleared value stays cleared: the device is not read again.
        let mut cleared = saved.clone();
        cleared.listenbrainz_token.clear();
        cleared.save_to(&path).unwrap();
        assert!(!import_first_run_to(&path, &root, ""));
        assert_eq!(Credentials::load_from(&path).listenbrainz_token, "");
    }
}
