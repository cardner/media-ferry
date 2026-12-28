//! Writes files only their owner may read: accounts, podcast addresses, settings.

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

/// Replaces `path` with `bytes` in one step, so a crash leaves the old file
/// or the new one. The file is `0600` from the moment it exists, and folders
/// made for it (and the app's own folder) are `0700`. Windows keeps the
/// per-user rights of the folder.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // one at a time: two saves of a file would share its temporary one
    static SAVING: Mutex<()> = Mutex::new(());
    let _saving = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
    // a link (say, to a synced folder) stays one: its target is replaced
    let target = std::fs::canonicalize(path);
    let path = target.as_deref().unwrap_or(path);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        private_dir(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    // a leftover one would keep its own permissions
    let _ = std::fs::remove_file(&tmp);
    let written = write_new(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut make = std::fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        make.mode(0o700);
        make.create(dir)?;
        // one made by an older version; never a folder that is not the app's
        if dir
            .file_name()
            .is_some_and(|n| n == crate::channel::APP_TITLE)
        {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    make.create(dir)
}

/// Takes away other users' access to a file or folder the app made, keeping
/// the owner's. Links are left alone. Does nothing on Windows, where files
/// have the rights of the folder they are in.
pub fn close(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        let mode = meta.permissions().mode();
        if !meta.is_symlink() && mode & 0o077 != 0 {
            let _ = std::fs::set_permissions(path, PermissionsExt::from_mode(mode & 0o700));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Makes `dir` when it is missing, and [`close`]s it and all it holds. Of the
/// folders named in `skip`, only the folder itself.
pub fn close_folder(dir: &Path, skip: &[&str]) {
    let _ = private_dir(dir);
    if !cfg!(unix) || std::fs::symlink_metadata(dir).map_or(true, |m| m.is_symlink()) {
        return;
    }
    close(dir);
    for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let skipped = skip.iter().any(|s| item.file_name() == *s);
        if !skipped && item.file_type().is_ok_and(|t| t.is_dir()) {
            close_folder(&item.path(), skip);
        } else {
            close(&item.path());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn only_the_owner_can_read_it() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join(crate::channel::APP_TITLE);
        std::fs::create_dir(&app).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        // a leftover anyone can read must not lend its permissions
        let left = app.join("a.json.tmp");
        std::fs::write(&left, "old").unwrap();
        std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o644)).unwrap();

        write(&app.join("a.json"), b"new").unwrap();
        assert_eq!(std::fs::read(app.join("a.json")).unwrap(), b"new");
        assert_eq!(mode(&app.join("a.json")), 0o600);
        assert_eq!(mode(&app), 0o700);
        assert!(!left.exists());

        // the temporary file itself, before it is renamed
        write_new(&left, b"x").unwrap();
        assert_eq!(mode(&left), 0o600);
    }

    #[test]
    fn saves_of_one_file_at_once_all_work() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.json");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| (0..20).for_each(|_| write(&path, b"whole").unwrap()));
            }
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
    }

    #[test]
    fn someone_elses_folder_keeps_its_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("shared");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        write(&dir.join("a.json"), b"x").unwrap();
        assert_eq!(mode(&dir), 0o755);
        write(&dir.join("sub/a.json"), b"x").unwrap();
        assert_eq!(mode(&dir.join("sub")), 0o700);
    }
}
