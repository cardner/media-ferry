//! The podcasts followed: `podcasts.json` in the folder `credentials.json` is
//! in, readable only by its owner, because a private feed's address is its
//! password. Shared by every player; what goes on which player is in
//! `sync.json` (`rules::PodcastSelection`), by [`Podcast::id`].
//!
//! `SONY_SYNC_PODCASTS` overrides the path.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{http, now, short_hash};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Podcast {
    /// Made from the address it was first followed at; kept if it moves.
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub image: String,
    /// For asking whether the feed has changed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub etag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_modified: String,
    /// Unix seconds of the last answer from the feed.
    #[serde(default)]
    pub checked: i64,
    /// Why the last check failed; empty when it did not.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// When its episodes were last looked at; later ones are new.
    #[serde(default)]
    pub opened: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub podcasts: Vec<Podcast>,
}

impl Store {
    pub fn path() -> PathBuf {
        if let Ok(value) = std::env::var("SONY_SYNC_PODCASTS") {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
        crate::credentials::Credentials::path().with_file_name("podcasts.json")
    }

    pub fn load() -> Result<Self, String> {
        Self::load_from(&Self::path())
    }

    /// A missing file is no podcasts. An unreadable one is an error, so the
    /// next save cannot replace every subscription with none.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| format!("{} is damaged: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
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
        // a leftover one would keep its own permissions
        let _ = std::fs::remove_file(&tmp);
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let mut file = open.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    }

    pub fn get(&self, id: &str) -> Option<&Podcast> {
        self.podcasts.iter().find(|p| p.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Podcast> {
        self.podcasts.iter_mut().find(|p| p.id == id)
    }

    pub fn find_url(&self, url: &str) -> Option<&Podcast> {
        let key = http::same_key(url);
        self.podcasts.iter().find(|p| http::same_key(&p.url) == key)
    }

    /// Follows the feed at `url`. Returns its id, and false when it was
    /// followed already. Following one again gives the same id, so its rules
    /// come back.
    pub fn follow(&mut self, url: &str, title: &str) -> Result<(String, bool), String> {
        let url = http::clean_url(url)?;
        if let Some(p) = self.find_url(&url) {
            return Ok((p.id.clone(), false));
        }
        let mut id = short_hash(&http::same_key(&url));
        // another podcast that has since moved can hold this id
        while self.get(&id).is_some() {
            id = short_hash(&id);
        }
        self.podcasts.push(Podcast {
            id: id.clone(),
            title: if title.trim().is_empty() {
                http::mask(&url)
            } else {
                title.trim().into()
            },
            url,
            // its back catalogue is not news
            opened: now(),
            ..Default::default()
        });
        Ok((id, true))
    }

    pub fn unfollow(&mut self, id: &str) -> Option<Podcast> {
        let at = self.podcasts.iter().position(|p| p.id == id)?;
        Some(self.podcasts.remove(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_feed_once_and_keeps_its_id() {
        let mut s = Store::default();
        let (id, new) = s.follow("https://salt.example/rss", "Salt & Tide").unwrap();
        assert!(new);
        assert_eq!(
            s.follow("http://salt.example/rss/", "").unwrap(),
            (id.clone(), false)
        );
        // the feed moves: same id, found at both the new address and by id
        s.get_mut(&id).unwrap().url = "https://new.example/rss".into();
        assert_eq!(
            s.follow("https://new.example/rss", "").unwrap(),
            (id.clone(), false)
        );
        // someone else at the old address is another podcast
        let (other, new) = s.follow("https://salt.example/rss", "").unwrap();
        assert!(new && other != id);
        s.unfollow(&id);
        s.unfollow(&other);
        assert_eq!(s.follow("https://salt.example/rss", "").unwrap().0, id);
        assert!(s.follow("not a feed", "").is_err());
    }

    #[test]
    fn saves_privately_and_never_reads_damage_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/podcasts.json");
        assert_eq!(Store::load_from(&path).unwrap(), Store::default());
        let mut s = Store::default();
        s.follow("https://salt.example/rss?auth=x", "").unwrap();
        s.save_to(&path).unwrap();
        s.save_to(&path).unwrap();
        assert_eq!(Store::load_from(&path).unwrap(), s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "{ half").unwrap();
        assert!(Store::load_from(&path).unwrap_err().contains("damaged"));
    }
}
