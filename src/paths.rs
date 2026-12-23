//! Where settings, catalog, and likes state live.
//!
//! `SONY_SYNC_ROOT`, else the repo for a build still in its Cargo `target`
//! folder, else this user's own data folder. Never the current directory, nor
//! one around the program: these files choose servers and programs to run, and
//! the app can be started from anywhere, such as a downloaded folder.

use std::env;
use std::path::{Path, PathBuf};

pub fn data_root() -> PathBuf {
    if let Ok(value) = env::var("SONY_SYNC_ROOT") {
        let path = PathBuf::from(value);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    default_root()
}

#[cfg(not(test))]
fn default_root() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|exe| checkout_of(&exe))
        .unwrap_or_else(user_data_dir)
}

/// Unit tests run from the repo's `target`, where the repo's own data would be
/// found. They get an empty folder instead, one for each run.
#[cfg(test)]
fn default_root() -> PathBuf {
    static ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        tempfile::Builder::new()
            .prefix("media-ferry-tests-")
            .tempdir()
            .expect("a data folder for the tests")
    })
    .path()
    .to_path_buf()
}

/// The repo a program was built in, while it is in that repo's `target`.
fn checkout_of(exe: &Path) -> Option<PathBuf> {
    // target/release/x, target/debug/deps/x, target/<system>/release/x
    exe.ancestors()
        .skip(2)
        .take(3)
        .filter(|dir| dir.file_name().is_some_and(|n| n == "target"))
        .filter_map(Path::parent)
        .find(|repo| repo.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

fn user_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(env::temp_dir)
        .join(crate::channel::TITLE)
}

/// Where the install script puts the program. A dev build has a folder of its
/// own that nothing installs to, so it never updates or uninstalls production.
pub fn program_dir() -> PathBuf {
    if cfg!(windows) {
        return dirs::data_local_dir()
            .unwrap_or_else(env::temp_dir)
            .join("Programs")
            .join(crate::channel::TITLE);
    }
    user_data_dir().join("app")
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

/// Closes the app's data to other users of the computer: the folders with the
/// catalog, logs, playlists and likes, and the settings files beside them.
pub fn protect_data() {
    protect_data_in(&data_root());
}

fn protect_data_in(root: &Path) {
    for folder in [".sony-sync", ".likesync"] {
        // episodes are copied to players with the permissions they have here
        crate::private_file::close_folder(&root.join(folder), &["podcasts"]);
    }
    for file in ["sync.json", "likesync.json", ".env"] {
        crate::private_file::close(&root.join(file));
    }
}

pub fn env_path() -> PathBuf {
    data_root().join(".env")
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
    fn unit_tests_leave_the_repo_data_alone() {
        if env::var_os("SONY_SYNC_ROOT").is_none() {
            assert!(!data_root().starts_with(env!("CARGO_MANIFEST_DIR")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn data_is_closed_to_other_users() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let set = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        let outside = tmp.path().join("mine.txt");
        fs::create_dir_all(root.join(".sony-sync/logs")).unwrap();
        fs::create_dir_all(root.join(".sony-sync/podcasts/show")).unwrap();
        for (file, m) in [
            ("sync.json", 0o644),
            (".env", 0o644),
            ("README.md", 0o644),
            (".sony-sync/catalog.sqlite", 0o644),
            (".sony-sync/logs/a.log", 0o664),
            (".sony-sync/ffmpeg", 0o755),
            (".sony-sync/podcasts/show/1.mp3", 0o644),
        ] {
            fs::write(root.join(file), "x").unwrap();
            set(&root.join(file), m);
        }
        fs::write(&outside, "x").unwrap();
        set(&outside, 0o644);
        std::os::unix::fs::symlink(&outside, root.join(".sony-sync/link")).unwrap();
        set(&root, 0o755);
        set(&root.join(".sony-sync"), 0o755);

        protect_data_in(&root);
        for (file, m) in [
            (".sony-sync", 0o700),
            // made now, so nothing is ever written to an open one
            (".likesync", 0o700),
            ("sync.json", 0o600),
            (".env", 0o600),
            (".sony-sync/catalog.sqlite", 0o600),
            (".sony-sync/logs/a.log", 0o600),
            (".sony-sync/ffmpeg", 0o700),
            (".sony-sync/podcasts/show/1.mp3", 0o644),
            // not the app's data
            ("README.md", 0o644),
            ("", 0o755),
        ] {
            assert_eq!(mode(&root.join(file)), m, "{file}");
        }
        assert_eq!(mode(&outside), 0o644, "a link's target is not ours");
        assert!(!root.join("likesync.json").exists());
    }

    #[test]
    fn only_a_build_in_its_repo_keeps_data_there() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let built = |below: &str| {
            checkout_of(&below.split('/').fold(repo.clone(), |p, n| p.join(n)))
        };
        assert_eq!(built("target/release/media-ferry"), None, "no Cargo.toml");
        for file in ["Cargo.toml", "sync.json"] {
            std::fs::write(repo.join(file), "").unwrap();
        }
        for exe in [
            "target/release/media-ferry",
            "target/debug/deps/media_ferry-1",
            "target/x86_64-apple-darwin/release/media-ferry",
        ] {
            assert_eq!(built(exe).as_ref(), Some(&repo), "{exe}");
        }
        // a sync.json around the program counts for nothing
        for exe in ["media-ferry", "app/media-ferry", "a/b/media-ferry"] {
            assert_eq!(built(exe), None, "{exe}");
        }
    }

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
