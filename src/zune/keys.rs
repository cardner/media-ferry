//! The MTPZ key file a Zune needs before it accepts writes.
//!
//! The keys are the user's own file: `~/.mtpz-data` by default, or the path in
//! Settings ▸ Player ▸ Key file. Media Ferry never ships, commits or compiles them
//! in, and never prints them. squirt-mtp can embed keys from the
//! `SQUIRT_MTPZ_DATA` variable at build time, so this module never calls
//! `MtpzKeys::find` or `MtpzKeys::builtin`, and a test fails if a build has
//! picked keys up that way.

use std::path::{Path, PathBuf};

pub use squirt_mtp::mtpz::MtpzKeys;

/// The file name other Zune tools use, in the home folder.
pub const DEFAULT_NAME: &str = ".mtpz-data";

/// Why there are no usable keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// No home folder to look in, and no path set.
    NoHome,
    Missing(PathBuf),
    /// The file is there but is not a key file (or cannot be read).
    Invalid(PathBuf, String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::NoHome => write!(f, "no MTPZ key file: set Settings ▸ Player ▸ Key file"),
            Problem::Missing(p) => write!(
                f,
                "no MTPZ key file at {} — the Zune can be read but not written to",
                shown(p)
            ),
            Problem::Invalid(p, why) => write!(f, "{} is not an MTPZ key file: {why}", shown(p)),
        }
    }
}

/// The key file to use: the setting, else `~/.mtpz-data`. A leading `~` in the
/// setting is the home folder.
pub fn path(setting: &str) -> Option<PathBuf> {
    let setting = setting.trim();
    if setting.is_empty() {
        return dirs::home_dir().map(|h| h.join(DEFAULT_NAME));
    }
    if let Some(rest) = setting
        .strip_prefix("~/")
        .or_else(|| setting.strip_prefix("~\\"))
    {
        return dirs::home_dir().map(|h| h.join(rest));
    }
    if setting == "~" {
        return dirs::home_dir();
    }
    Some(PathBuf::from(setting))
}

/// Loads and checks the key file named by `setting`.
pub fn load(setting: &str) -> Result<MtpzKeys, Problem> {
    let path = path(setting).ok_or(Problem::NoHome)?;
    if !path.is_file() {
        return Err(Problem::Missing(path));
    }
    MtpzKeys::load(&path).map_err(|e| Problem::Invalid(path, e.to_string()))
}

/// One line for Settings: where the key file is and whether it is usable.
pub fn status(setting: &str) -> String {
    let Some(path) = path(setting) else {
        return "not set (no home folder)".into();
    };
    if !path.is_file() {
        return format!("{} · missing", shown(&path));
    }
    match MtpzKeys::load(&path) {
        Ok(_) if others_can_read(&path) => format!(
            "{0} · ready, but other users can read it (chmod 600 {0})",
            shown(&path)
        ),
        Ok(_) => format!("{} · ready", shown(&path)),
        Err(e) => format!("{} · not a key file ({e})", shown(&path)),
    }
}

/// Only said, never changed: the file is the user's own.
fn others_can_read(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o044 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// A path with the home folder written as `~`.
pub fn shown(path: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(rest) = path.strip_prefix(&home) {
            let rest = rest.to_string_lossy();
            return if rest.is_empty() {
                "~".into()
            } else {
                format!("~/{rest}")
            };
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A well-formed file with a throwaway RSA-1024 modulus (not MTPZ key material).
    fn fake_key_file() -> String {
        let modulus = format!("c4{}", "93".repeat(127));
        format!(
            "010001\n{}\n{modulus}\n{modulus}\n{}\n",
            "00".repeat(16),
            "ab".repeat(40)
        )
    }

    #[test]
    fn no_keys_are_compiled_in() {
        assert!(
            MtpzKeys::builtin().is_none(),
            "squirt-mtp was built with SQUIRT_MTPZ_DATA set; media-ferry must never embed MTPZ keys"
        );
    }

    #[test]
    fn blank_setting_means_home_mtpz_data() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(path(""), Some(home.join(DEFAULT_NAME)));
        assert_eq!(path("  "), Some(home.join(DEFAULT_NAME)));
        assert_eq!(path("~/keys/zune"), Some(home.join("keys/zune")));
        assert_eq!(path("/etc/zune"), Some(PathBuf::from("/etc/zune")));
    }

    #[test]
    fn missing_invalid_and_ready_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none");
        let setting = missing.to_string_lossy().into_owned();
        assert_eq!(
            load(&setting).err(),
            Some(Problem::Missing(missing.clone()))
        );
        assert!(status(&setting).ends_with("· missing"));

        let bad = dir.path().join("bad");
        std::fs::write(&bad, "00\n11\n").unwrap();
        let setting = bad.to_string_lossy().into_owned();
        assert!(matches!(load(&setting), Err(Problem::Invalid(_, _))));
        assert!(status(&setting).contains("not a key file"));

        let good = dir.path().join("good");
        std::fs::write(&good, fake_key_file()).unwrap();
        let setting = good.to_string_lossy().into_owned();
        assert!(load(&setting).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let set = |m| std::fs::set_permissions(&good, PermissionsExt::from_mode(m)).unwrap();
            set(0o644);
            assert!(status(&setting).contains("other users can read it"));
            assert!(load(&setting).is_ok(), "a warning, not a refusal");
            set(0o600);
        }
        assert!(status(&setting).ends_with("· ready"));
    }

    #[test]
    fn messages_never_hold_key_material() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("k");
        let text = fake_key_file();
        std::fs::write(&file, &text).unwrap();
        let setting = file.to_string_lossy().into_owned();
        let keys = load(&setting).unwrap();
        let debug = format!("{keys:?}");
        for line in text.lines().filter(|l| l.len() > 8) {
            assert!(!debug.contains(line));
            assert!(!status(&setting).contains(line));
        }
    }
}
