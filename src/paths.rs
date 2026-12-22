//! Where settings, catalog, and likes state live.
//!
//! `SONY_SYNC_ROOT`, else the executable's directory or the nearest parent that
//! holds `sync.json` (so `cargo run` from `target/debug` still finds the repo).
//! Never the current directory: these files choose servers and programs to run,
//! and the app can be started from anywhere, such as a downloaded folder.

use std::env;
use std::path::{Path, PathBuf};

pub fn data_root() -> PathBuf {
    if let Ok(value) = env::var("SONY_SYNC_ROOT") {
        let path = PathBuf::from(value);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    if let Ok(exe) = env::current_exe() {
        let mut dir = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
        for _ in 0..6 {
            if dir.join("sync.json").is_file()
                || dir.join("assets").join("media-ferry.ico").is_file()
            {
                return dir;
            }
            if !dir.pop() {
                break;
            }
        }
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(env::temp_dir)
        .join(crate::walkman::APP_TITLE)
}

pub fn settings_path() -> PathBuf {
    data_root().join("sync.json")
}

pub fn catalog_path() -> PathBuf {
    if let Ok(value) = env::var("SONY_SYNC_CATALOG") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    data_root().join(".sony-sync").join("catalog.sqlite")
}

pub fn likes_state_path() -> PathBuf {
    data_root().join(".likesync").join("state.json")
}

pub fn env_path() -> PathBuf {
    data_root().join(".env")
}

pub fn assets_dir() -> PathBuf {
    data_root().join("assets")
}

/// Reads account variables from `.env` into the environment, where they are not
/// set already. Only those: a file must not choose which programs run or where
/// other files are (`SONY_SYNC_ADB`, `SONY_SYNC_CREDENTIALS`, …).
pub fn load_dotenv() {
    let Ok(text) = std::fs::read_to_string(env_path()) else {
        return;
    };
    for (key, value) in parse_dotenv(&text) {
        if env::var_os(&key).is_none() {
            env::set_var(key, value);
        }
    }
}

fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, _)| crate::credentials::is_account_var(key))
        .map(|(key, value)| {
            let bare = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
                .unwrap_or(value);
            (key.to_string(), bare.to_string())
        })
        .collect()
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
}
