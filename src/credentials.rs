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
//! The secrets can be moved to the system's keychain or to 1Password
//! (`crate::secrets`); `secrets` in the file then says where they are.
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

use crate::storage::{self, volume};

use crate::secrets::{self, Place, Secrets, Store};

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

/// Reads account variables from `.env` into the environment, where they are not
/// set already. Only those: a file must not choose which programs run or where
/// other files are (`SONY_SYNC_ADB`, `SONY_SYNC_CREDENTIALS`, …).
pub fn load_dotenv() {
    let Ok(text) = std::fs::read_to_string(crate::paths::env_path()) else {
        return;
    };
    for (key, value) in parse_dotenv(&text) {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, _)| is_account_var(key))
        .map(|(key, value)| {
            let bare = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
                .unwrap_or(value);
            (key.to_string(), bare.to_string())
        })
        .collect()
}

/// AudioMuse's address, from what was typed.
pub(crate) fn audiomuse_base(url: &str) -> String {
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

/// Navidrome's address, from what was typed.
pub(crate) fn navidrome_base(url: &str) -> String {
    let text = url.trim().trim_end_matches('/');
    let text = text.strip_suffix("/rest").unwrap_or(text);
    if text.is_empty() || text.starts_with("http://") || text.starts_with("https://") {
        text.to_string()
    } else {
        format!("http://{text}")
    }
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

/// Before a Walkman's serial, the name of its token among the secrets.
const WALKMAN: &str = "walkman_";

/// The name of the token of the Walkman with this serial, for
/// [`Credentials::store`].
pub fn walkman_field(serial: &str) -> String {
    format!("{WALKMAN}{serial}")
}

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
    /// The token of each Walkman paired over Wi-Fi, by its serial. A secret
    /// like the others, under the name [`walkman_field`] gives it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub walkmans: BTreeMap<String, String>,
    /// Where the secrets are. Unless that is this file, their fields above
    /// are empty here, or hold one from the environment.
    #[serde(default, rename = "secrets", skip_serializing_if = "Place::is_file")]
    pub place: Place,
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
        out.field("walkmans", &self.walkmans.keys())
            .field("secrets", &self.place)
            .field("problem", &self.problem)
            .finish()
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
            Some(dir) => dir.join(crate::channel::APP_TITLE).join("credentials.json"),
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
            .filter(|(_, secrets)| secrets.iter().any(|s| self.has(s)))
            .map(|(url, _)| *url)
            .collect();
        let mut changed = false;
        for (field, env, key) in FIELDS {
            if self.has(field) || fixed.contains(&field) {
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
        let mut file = self.clone();
        if !self.place.is_file() {
            for field in SECRETS {
                file.set(field, "");
            }
            file.walkmans.clear();
        }
        let text = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)?;
        crate::private_file::write(path, (text + "\n").as_bytes())
    }

    /// Is this set? A secret in another store counts, read or not.
    pub fn has(&self, field: &str) -> bool {
        !self.get(field).is_empty() || self.place.held.contains_key(field)
    }

    /// A secret, from wherever it is; empty when there is none. The first
    /// read of another store may wait for the user: only for background tasks.
    pub fn secret(&self, field: &str) -> Result<String, String> {
        match self.get(field) {
            "" => secrets::secret(&self.place, field).map_err(|t| t.to_string()),
            here => Ok(here.to_string()),
        }
    }

    pub fn is_secret(field: &str) -> bool {
        SECRETS.contains(&field) || field.starts_with(WALKMAN)
    }

    /// The token of a Walkman paired over Wi-Fi; `None` when it has none, or
    /// its store no longer has it: then it is paired again. Reads another store
    /// as [`Self::secret`] does.
    pub fn walkman_token(&self, serial: &str) -> Result<Option<String>, String> {
        let field = walkman_field(serial);
        let token = match self.get(&field) {
            "" => secrets::secret(&self.place, &field),
            here => Ok(here.to_string()),
        };
        match token {
            Ok(token) => Ok(Some(token).filter(|t| !t.is_empty())),
            Err(secrets::Trouble::Gone(_)) => Ok(None),
            Err(why @ secrets::Trouble::Closed(_)) => Err(why.to_string()),
        }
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
            _ => field
                .strip_prefix(WALKMAN)
                .and_then(|serial| self.walkmans.get(serial))
                .map_or("", String::as_str),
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
            _ => {
                if let Some(serial) = field.strip_prefix(WALKMAN) {
                    if value.is_empty() {
                        self.walkmans.remove(serial);
                    } else {
                        self.walkmans.insert(serial.to_string(), value);
                    }
                }
            }
        }
    }

    /// Set one field in the credentials file (and in `self`), keeping the rest.
    /// Fails, changing nothing, when the file cannot be read.
    pub fn store(&mut self, field: &str, value: &str) -> std::io::Result<()> {
        self.store_in(&Self::path(), field, value)
    }

    /// [`Self::store`], in a file of the caller's choice.
    pub(crate) fn store_in(
        &mut self,
        path: &Path,
        field: &str,
        value: &str,
    ) -> std::io::Result<()> {
        let mut stored = Self::load_from(path).map_err(std::io::Error::other)?;
        let elsewhere = Self::is_secret(field) && !stored.place.is_file();
        let before = stored.place.clone();
        if Self::is_secret(field) {
            keep(&mut stored.place, field, value).map_err(std::io::Error::other)?;
        }
        if !elsewhere {
            stored.set(field, value);
        }
        // a secret keeps the server in use when it was typed, which may have
        // come from the environment
        for (url, secrets) in SERVERS {
            if !value.is_empty() && secrets.contains(&field) && stored.get(url).is_empty() {
                stored.set(url, self.get(url));
            }
        }
        if let Err(e) = stored.save_to(path) {
            // nothing would point at a new item
            if before.item != stored.place.item {
                let _ = secrets::discard(&stored.place);
            }
            return Err(e);
        }
        self.set(field, if elsewhere { "" } else { value });
        self.place = stored.place;
        self.problem.clear();
        Ok(())
    }

    /// Moves every saved secret to another store: written there, read back
    /// and compared before the old copy goes. When any step fails they stay
    /// where they were. `vault` and `account` are for 1Password.
    pub fn move_secrets(to: Store, vault: &str, account: &str) -> Result<Moved, String> {
        Self::move_secrets_in(&Self::path(), to, vault, account)
    }

    fn move_secrets_in(
        path: &Path,
        to: Store,
        vault: &str,
        account: &str,
    ) -> Result<Moved, String> {
        let mut stored = Self::load_from(path)?;
        let old = stored.place.clone();
        if old.store == to {
            return Err(format!("they are in {} already", to.name()));
        }
        let all: Secrets = if old.is_file() {
            let walkmans = stored.walkmans.keys().map(|serial| walkman_field(serial));
            SECRETS
                .iter()
                .map(|f| f.to_string())
                .chain(walkmans)
                .map(|f| (f.clone(), stored.get(&f).to_string()))
                .filter(|(_, value)| !value.is_empty())
                .collect()
        } else {
            secrets::read_all(&old).map_err(|t| t.to_string())?
        };
        let mut new = Place {
            store: to,
            vault: vault.into(),
            account: account.into(),
            ..Place::default()
        };
        if to == Store::File {
            for (field, value) in &all {
                stored.set(field, value);
            }
        } else if all.is_empty() {
            // nothing to move, but it has to be there
            secrets::vault(to).map_err(|t| t.to_string())?;
        } else {
            secrets::put(&mut new, &all).map_err(|t| t.to_string())?;
        }
        stored.place = new.clone();
        let saved = stored.save_to(path).map_err(|e| e.to_string());
        let saved = saved.and_then(|()| Self::load_from(path));
        let kept = saved.and_then(|now| {
            let same =
                now.place == new && (to != Store::File || all.iter().all(|(f, v)| now.get(f) == v));
            same.then_some(())
                .ok_or_else(|| format!("{} did not keep them", path.display()))
        });
        if let Err(why) = kept {
            if to != Store::File && !all.is_empty() {
                let _ = secrets::discard(&new);
            }
            return Err(why);
        }
        let mut moved = Moved {
            count: all.len(),
            ..Moved::default()
        };
        match old.store {
            Store::File => {}
            Store::Keychain => {
                if let Err(why) = secrets::discard(&old) {
                    moved.note = format!("the old copy is still there: {why}");
                }
            }
            // theirs to decide: 1Password may sync it to other devices
            Store::OnePassword if !old.item.is_empty() => moved.left = Some(old),
            Store::OnePassword => {}
        }
        Ok(moved)
    }

    /// The server at `url_field` would get its secret unencrypted: plain
    /// `http`, and not on this computer.
    pub fn sent_in_the_clear(&self, url_field: &str) -> bool {
        let secret = SERVERS
            .iter()
            .any(|(url, secrets)| *url == url_field && secrets.iter().any(|s| self.has(s)));
        // as it is used: these two take an address without a scheme as http
        let address = self.get(url_field);
        let address = match url_field {
            "navidrome_url" => navidrome_base(address),
            "audiomuse_url" => audiomuse_base(address),
            _ => address.trim().to_string(),
        };
        secret
            && url::Url::parse(&address).is_ok_and(|u| {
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
        self.has("listenbrainz_token")
    }

    pub fn audiomuse_ready(&self) -> bool {
        !self.audiomuse_url.trim().is_empty()
    }

    pub fn navidrome_ready(&self) -> bool {
        !self.navidrome_url.trim().is_empty()
            && (self.navidrome_uses_key()
                || (!self.navidrome_user.trim().is_empty() && self.has("navidrome_password")))
    }

    /// The key and secret, once both are saved. From another store only when
    /// it has been opened: the Podcasts screen asks for them as it draws.
    pub fn podcastindex(&self) -> Option<(String, String)> {
        let have = |field: &str| {
            let value = match self.get(field) {
                "" => secrets::peek(&self.place, field)?,
                here => here.to_string(),
            };
            Some(value.trim().to_string()).filter(|v| !v.is_empty())
        };
        Some((have("podcastindex_key")?, have("podcastindex_secret")?))
    }

    /// API key auth wins over user and password when both are saved.
    pub fn navidrome_uses_key(&self) -> bool {
        self.has("navidrome_api_key")
    }

    /// Fill empty fields from a parsed `listen_sources.conf`. True if any changed.
    pub fn fill_missing(&mut self, values: &BTreeMap<String, String>) -> bool {
        self.fill_from(|_, _, key| values.get(key).cloned())
    }
}

/// What [`Credentials::move_secrets`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Moved {
    pub count: usize,
    /// The app's 1Password item with the old copy, to ask the user about.
    pub left: Option<Place>,
    /// What did not work, though nothing is lost.
    pub note: String,
}

/// Puts one secret where `place` says (nothing to do for the file). One typed
/// as `op://…` is a field of the user's own to read it from.
fn keep(place: &mut Place, field: &str, value: &str) -> Result<(), String> {
    let done = match secrets::reference(value) {
        Some(_) if place.store != Store::OnePassword => {
            return Err(
                "that is a 1Password reference: choose 1Password under Keep secrets in first"
                    .into(),
            )
        }
        Some(reference) => secrets::point(place, field, &reference?),
        None if place.is_file() => Ok(()),
        None => secrets::put(place, &Secrets::from([(field.into(), value.into())])),
    };
    done.map_err(|t| t.to_string())
}

/// The file from before the app was renamed. `None` with a path of the user's own.
fn old_path() -> Option<PathBuf> {
    if std::env::var("SONY_SYNC_CREDENTIALS").is_ok_and(|v| !v.trim().is_empty()) {
        return None;
    }
    let dir = dirs::config_dir()?.join(crate::channel::OLD_APP_TITLE);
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

/// Values from a `listen_sources.conf` on the Walkman (music folder first, then
/// the volume root). Read only to seed the computer's credentials file on first
/// run — see [`import_first_run`].
pub fn read_listen_sources(internal: &str, sd: &str) -> BTreeMap<String, String> {
    for root in [internal, sd] {
        if root.is_empty() {
            continue;
        }
        let vol = volume::volume_root(root);
        for candidate in [
            storage::join(root, &["listen_sources.conf"]),
            storage::join(&vol, &["listen_sources.conf"]),
        ] {
            let Ok(text) = storage::read_text(&candidate) else {
                continue;
            };
            let parsed = parse_listen_sources(&text);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    BTreeMap::new()
}

pub fn parse_listen_sources(text: &str) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        if !value.is_empty() {
            values.insert(key.trim().to_string(), value.to_string());
        }
    }
    values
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
    let player = read_listen_sources(internal, sd);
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
    fn dotenv_sets_accounts_and_nothing_else() {
        let got = parse_dotenv(
            "# note\nLISTENBRAINZ_TOKEN = \"tok\"\nNAVIDROME_USER='joe'\nAUDIOMUSE_URL=http://am\n\
             SONY_SYNC_ADB=/tmp/evil\nSONY_SYNC_ROOT=/tmp\nSONY_SYNC_CREDENTIALS=/tmp/c\n\
             MEDIA_FERRY_TRACE_FILE=/tmp/t\nPATH=/tmp\nFANART_KEY=\"\nbroken",
        );
        let got: Vec<(&str, &str)> = got.iter().map(|(k, v)| (&**k, &**v)).collect();
        assert_eq!(
            got,
            [
                ("LISTENBRAINZ_TOKEN", "tok"),
                ("NAVIDROME_USER", "joe"),
                ("AUDIOMUSE_URL", "http://am"),
                ("FANART_KEY", "\""),
            ]
        );
    }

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
        // without a scheme both are asked over http
        assert!(clear("nas.example.com:4533") && clear("nas"));
        let nd = [
            ("navidrome_url", "nas.example.com:4533"),
            ("navidrome_api_key", "k"),
        ];
        assert!(creds(&nd).sent_in_the_clear("navidrome_url"));
    }

    /// A file with two secrets, a server and a name.
    fn saved_file(dir: &Path) -> (PathBuf, Credentials) {
        let path = dir.join("credentials.json");
        let c = creds(&[
            ("listenbrainz_token", "s3cret-lb"),
            ("listenbrainz_user", "joe"),
            ("navidrome_password", "s3cret \"nd\"\n"),
            ("navidrome_url", "https://nd.example"),
        ]);
        c.save_to(&path).unwrap();
        (path, c)
    }

    #[cfg(unix)]
    fn same_accounts(path: &Path, want: &Credentials) {
        let now = Credentials::load_from(path).unwrap();
        for (field, _, _) in FIELDS {
            let got = now.secret(field).unwrap();
            assert_eq!(got, want.get(field), "{field}");
            assert_eq!(now.has(field), want.has(field), "{field}");
        }
        assert!(now.listenbrainz_ready());
    }

    #[cfg(unix)]
    #[test]
    fn secrets_move_between_all_stores() {
        use crate::secrets::tests::{close_stores, keychain_entry, FakeOp};
        let dir = tempfile::tempdir().unwrap();
        let (path, had) = saved_file(dir.path());
        let op = FakeOp::install();
        let go = |to| {
            let moved = Credentials::move_secrets_in(&path, to, "", "").unwrap();
            assert_eq!(moved.count, 2);
            close_stores();
            same_accounts(&path, &had);
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text.contains("s3cret"), to == Store::File, "{text}");
            moved
        };
        go(Store::Keychain);
        assert!(keychain_entry().unwrap().contains("s3cret-lb"));
        assert_eq!(go(Store::OnePassword).left, None);
        assert_eq!(keychain_entry(), None, "the old copy goes");
        let left = go(Store::Keychain).left.unwrap();
        assert!(
            op.items()[&left.item].to_string().contains("s3cret-lb"),
            "asked about first"
        );
        go(Store::File);
        assert_eq!(Credentials::load_from(&path).unwrap(), had);
        assert!(!op.read("args.log").contains("s3cret"));
        assert!(Credentials::move_secrets_in(&path, Store::File, "", "").is_err());
    }

    #[cfg(unix)]
    /// A Walkman's token is a secret like the others, though its name is made
    /// from the serial.
    #[test]
    fn a_walkmans_token_moves_with_the_other_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let text = || std::fs::read_to_string(&path).unwrap();
        let mut creds = Credentials::default();
        let field = walkman_field("ab12cd");
        assert!(Credentials::is_secret(&field));
        assert_eq!(creds.walkman_token("ab12cd"), Ok(None));
        creds.store_in(&path, &field, "wmk_a_b").unwrap();
        assert!(!format!("{creds:?}").contains("wmk_a_b"));

        let moved = Credentials::move_secrets_in(&path, Store::Keychain, "", "").unwrap();
        assert_eq!(moved.count, 1);
        assert!(!text().contains("wmk_a_b"), "{}", text());
        let mut creds = Credentials::load_from(&path).unwrap();
        assert_eq!(creds.walkman_token("ab12cd"), Ok(Some("wmk_a_b".into())));
        // a new one goes there too
        creds.store_in(&path, &field, "wmk_c_d").unwrap();
        assert!(!text().contains("wmk_c_d"));
        assert_eq!(creds.walkman_token("ab12cd"), Ok(Some("wmk_c_d".into())));

        Credentials::move_secrets_in(&path, Store::File, "", "").unwrap();
        let mut creds = Credentials::load_from(&path).unwrap();
        assert_eq!(creds.get(&field), "wmk_c_d");
        creds.store_in(&path, &field, "").unwrap();
        assert!(!text().contains("ab12cd"));
    }

    #[test]
    fn a_move_that_fails_changes_nothing() {
        use crate::secrets::tests::{keychain_entry, lock_keychain, FakeOp};
        let dir = tempfile::tempdir().unwrap();
        let (path, had) = saved_file(dir.path());
        let before = std::fs::read(&path).unwrap();
        let op = FakeOp::install();
        for mode in ["dismissed", "garbage", "forgets"] {
            op.mode(mode);
            assert!(Credentials::move_secrets_in(&path, Store::OnePassword, "", "").is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before, "{mode}");
        }
        op.mode("");
        lock_keychain(true);
        assert!(Credentials::move_secrets_in(&path, Store::Keychain, "", "").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        lock_keychain(false);

        // out of a locked store, or one that lost something
        Credentials::move_secrets_in(&path, Store::Keychain, "", "").unwrap();
        let before = std::fs::read(&path).unwrap();
        lock_keychain(true);
        assert!(Credentials::move_secrets_in(&path, Store::File, "", "").is_err());
        lock_keychain(false);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        same_accounts(&path, &had);

        // the file cannot be written: the new copy is taken back
        use std::os::unix::fs::PermissionsExt;
        let set = |m| std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(m)).unwrap();
        set(0o500);
        let got = Credentials::move_secrets_in(&path, Store::OnePassword, "", "");
        set(0o700);
        assert!(got.is_err());
        let items = op.items();
        assert!(items
            .as_object()
            .unwrap()
            .values()
            .all(|i| i["archived"] == true));
        assert!(keychain_entry().is_some());
        same_accounts(&path, &had);
    }

    #[test]
    fn the_podcast_index_key_never_waits_for_a_store() {
        use crate::secrets::tests::close_stores;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let pair = [("podcastindex_key", "k"), ("podcastindex_secret", "s")];
        let c = creds(&pair);
        assert_eq!(c.podcastindex(), Some(("k".into(), "s".into())));
        c.save_to(&path).unwrap();
        Credentials::move_secrets_in(&path, Store::Keychain, "", "").unwrap();
        close_stores();
        let c = Credentials::load_from(&path).unwrap();
        assert!(c.podcastindex().is_none() && c.has("podcastindex_key"));
        c.secret("podcastindex_key").unwrap();
        assert_eq!(c.podcastindex(), Some(("k".into(), "s".into())));
    }

    #[test]
    fn a_locked_secret_is_set_and_keeps_its_server() {
        use crate::secrets::tests::lock_keychain;
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = saved_file(dir.path());
        Credentials::move_secrets_in(&path, Store::Keychain, "", "").unwrap();
        lock_keychain(true);
        let mut c = Credentials::load_from(&path).unwrap();
        // neither the environment's token nor its server gets in
        c.fill_from(|_, _, _| Some("https://elsewhere.example".into()));
        assert_eq!(
            (c.get("listenbrainz_token"), c.get("listenbrainz_url")),
            ("", "")
        );
        assert!(c.listenbrainz_ready() && c.navidrome_ready());
        assert!(c
            .secret("listenbrainz_token")
            .unwrap_err()
            .contains("locked"));
        // not saved, and nothing lost
        let before = std::fs::read(&path).unwrap();
        assert!(c.store_in(&path, "listenbrainz_token", "new").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // an address is not a secret
        c.store_in(&path, "audiomuse_url", "http://am").unwrap();

        lock_keychain(false);
        c.store_in(&path, "listenbrainz_token", "s3cret-new")
            .unwrap();
        assert_eq!(c.secret("listenbrainz_token").unwrap(), "s3cret-new");
        assert!(!format!("{c:?}").contains("s3cret"));
        c.store_in(&path, "listenbrainz_token", "").unwrap();
        assert!(!c.listenbrainz_ready());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("s3cret"));
    }

    #[cfg(unix)]
    #[test]
    fn a_reference_needs_one_password() {
        use crate::secrets::tests::FakeOp;
        let dir = tempfile::tempdir().unwrap();
        let (path, had) = saved_file(dir.path());
        let mut c = had.clone();
        let own = "op://Private/Own/password";
        let err = c.store_in(&path, "listenbrainz_token", own).unwrap_err();
        assert!(err.to_string().contains("choose 1Password"));
        assert_eq!(Credentials::load_from(&path).unwrap(), had);

        let op = FakeOp::install();
        op.write(
            "items.json",
            r#"{"Own": {"id": "Own", "fields": [{"id": "password", "label": "password", "value": "mine"}]}}"#,
        );
        Credentials::move_secrets_in(&path, Store::OnePassword, "", "").unwrap();
        let mut c = Credentials::load_from(&path).unwrap();
        c.store_in(&path, "listenbrainz_token", own).unwrap();
        assert_eq!(c.secret("listenbrainz_token").unwrap(), "mine");
        assert_eq!(
            c.secret("navidrome_password").unwrap(),
            had.navidrome_password
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains(own));
    }
}
