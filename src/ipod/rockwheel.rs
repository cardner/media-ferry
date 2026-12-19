//! RockWheel iPods, and macOS clutter on any iPod.
//!
//! RockWheel (a Rockbox fork, github.com/ssarkisy/RockWheel) treats
//! `/iPod_Control/Music` as Finder's folder: songs there are listed only from
//! an iTunesDB (`apps/itunesdb.h`, `itunesdb_synced_path()`). Music anywhere
//! else is "sideloaded" and indexed from its own tags. This app therefore
//! syncs a RockWheel iPod to `/Music` under the library's own names and writes
//! no iTunesDB.
//!
//! An iPod first synced as a plain iPod has this app's music in
//! `iPod_Control/Music/Fnn/` with no iTunesDB, so RockWheel shows none of it
//! and every playlist line is "unmatched". `migrate_out_of_control` moves that
//! music (only files this app's manifest lists) to `/Music`, and points the
//! playlists and the manifest at the new paths.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::manifest::Manifest;
use crate::storage;

/// Root-relative folder Finder (and older syncs of this app) use.
pub const CONTROL_MUSIC: &str = "iPod_Control/Music";

/// Move this app's music out of `iPod_Control/Music` into `to` (root-relative,
/// e.g. "Music"). `library` is the library's relative paths: a short `Fnn/NAME`
/// file whose long path is known goes back to that path; any other keeps its
/// short name (RockWheel reads its tags either way). Files are renamed, never
/// copied; a file whose new path is taken stays. Returns how many moved.
pub fn migrate_out_of_control(
    root: &Path,
    to: &str,
    library: &[String],
    logs: &mut Vec<String>,
) -> usize {
    let Some(control) = crate::walkman::child_named(root, "iPod_Control") else {
        return 0;
    };
    let Some(old_music) = crate::walkman::child_named(&control, "Music") else {
        return 0;
    };
    let old_music_s = old_music.to_string_lossy().into_owned();
    let to = to.trim_matches('/');
    let new_music = root.join(to);
    let dropped = drop_dead_playlists(&old_music, &new_music);
    if dropped > 0 {
        logs.push(format!(
            "Playlists: removed {dropped} old copy(ies) left in /iPod_Control/Music"
        ));
    }
    let emptied = remove_empty_short_dirs(root, &old_music);
    if emptied > 0 {
        logs.push(format!(
            "iPod (RockWheel): removed {emptied} empty Fnn folder(s) from /iPod_Control/Music"
        ));
    }
    let mut old_manifest = Manifest::load(&old_music_s);
    if old_manifest.is_empty() {
        return 0;
    }
    let new_music_s = new_music.to_string_lossy().into_owned();
    // on-disk spelling of the old folder, root-relative
    let from = format!(
        "{}/{}",
        control
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "iPod_Control".into()),
        old_music
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Music".into()),
    );
    let long_of: HashMap<String, String> = library
        .iter()
        .map(|rel| {
            let rel = rel.replace('\\', "/");
            (storage::fold_rel(&super::short_path(&rel)), rel)
        })
        .collect();

    let mut pairs = Vec::new();
    let mut inner_moves: Vec<(String, String)> = Vec::new();
    let mut taken = 0usize;
    for (old_inner, _) in old_manifest.records() {
        let old_inner = old_inner.replace('\\', "/");
        if !old_music.join(&old_inner).is_file() {
            continue;
        }
        let new_inner = long_of
            .get(&storage::fold_rel(&old_inner))
            .cloned()
            .unwrap_or_else(|| old_inner.clone());
        if new_music.join(&new_inner).exists() {
            taken += 1;
            continue;
        }
        pairs.push((format!("{from}/{old_inner}"), format!("{to}/{new_inner}")));
        inner_moves.push((old_inner, new_inner));
    }
    let moved = super::relocate(root, pairs);
    let moved_set: std::collections::HashSet<&String> = moved.iter().map(|(o, _)| o).collect();
    let inner_moves: Vec<(String, String)> = inner_moves
        .into_iter()
        .filter(|(o, _)| moved_set.contains(&format!("{from}/{o}")))
        .collect();

    if !inner_moves.is_empty() {
        let mut new_manifest = Manifest::load(&new_music_s);
        for (old_inner, new_inner) in &inner_moves {
            if let Some(r) = old_manifest.lookup(old_inner).cloned() {
                new_manifest.remember(
                    new_inner,
                    r.source_size,
                    r.source_mtime,
                    r.copy_size,
                    &r.content_key,
                );
            }
            old_manifest.forget(old_inner);
        }
        let _ = fs::create_dir_all(&new_music);
        if let Err(e) = new_manifest.save(&new_music_s) {
            logs.push(format!("iPod: manifest in /{to} not saved: {e}"));
        }
        if old_manifest.is_empty() {
            let _ = fs::remove_file(Manifest::path_for(&old_music_s));
            remove_sidecar(Path::new(&Manifest::path_for(&old_music_s)));
        } else {
            let _ = old_manifest.save(&old_music_s);
        }
        logs.push(format!(
            "iPod (RockWheel): moved {} file(s) from /{from} to /{to}, where RockWheel reads their tags",
            inner_moves.len()
        ));
    }
    if taken > 0 {
        logs.push(format!(
            "iPod (RockWheel): {taken} file(s) left in /{from}: their place in /{to} is taken"
        ));
    }

    let by_old: HashMap<String, String> = inner_moves
        .iter()
        .map(|(o, n)| (storage::fold_rel(o), n.clone()))
        .collect();
    let fixed = repoint_playlists(root, &from, to, &old_music, &new_music, &by_old);
    if fixed > 0 {
        logs.push(format!("Playlists: {fixed} file(s) now point at /{to}"));
    }
    let emptied = remove_empty_short_dirs(root, &old_music);
    if emptied > 0 {
        logs.push(format!(
            "iPod (RockWheel): removed {emptied} empty Fnn folder(s) from /{from}"
        ));
    }
    inner_moves.len()
}

/// `/Playlists` lines naming `/<from>/<old>` become `/<to>/<new>`. Playlists
/// kept in the old music folder (Liked Songs) move to the new one, with their
/// relative lines rewritten. Returns how many playlist files changed.
fn repoint_playlists(
    root: &Path,
    from: &str,
    to: &str,
    old_music: &Path,
    new_music: &Path,
    by_old: &HashMap<String, String>,
) -> usize {
    if by_old.is_empty() {
        return 0;
    }
    let abs_prefix = format!("/{}/", from.to_ascii_lowercase());
    let mut changed = 0;
    if let Some(dir) = crate::walkman::child_named(root, super::PLAYLISTS) {
        for file in playlist_files(&dir) {
            let rewrite = |entry: &str| {
                let lower = entry.to_ascii_lowercase();
                let inner = lower
                    .starts_with(&abs_prefix)
                    .then(|| &entry[abs_prefix.len()..])?;
                by_old
                    .get(&storage::fold_rel(inner))
                    .map(|n| format!("/{to}/{n}"))
            };
            if rewrite_file(&file, &file, &rewrite) {
                changed += 1;
            }
        }
    }
    for file in playlist_files(old_music) {
        let Some(name) = file.file_name() else {
            continue;
        };
        let target = new_music.join(name);
        if target.exists() {
            continue;
        }
        let rewrite = |entry: &str| by_old.get(&storage::fold_rel(entry)).cloned();
        let _ = fs::create_dir_all(new_music);
        if rewrite_file(&file, &target, &rewrite) || fs::copy(&file, &target).is_ok() {
            let _ = fs::remove_file(&file);
            remove_sidecar(&file);
            changed += 1;
        }
    }
    changed
}

/// A playlist in the old music folder whose namesake is already in the new
/// one, and none of whose lines names a file still in the old folder, is a
/// stale copy (likes wrote the new one before the move): remove it.
fn drop_dead_playlists(old_music: &Path, new_music: &Path) -> usize {
    let mut removed = 0;
    for file in playlist_files(old_music) {
        let Some(name) = file.file_name() else {
            continue;
        };
        if !new_music.join(name).is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let alive = text.lines().any(|line| {
            let entry = line.trim().trim_start_matches('\u{feff}');
            !entry.is_empty()
                && !entry.starts_with('#')
                && !entry.starts_with('/')
                && old_music.join(entry.replace('\\', "/")).is_file()
        });
        if !alive && fs::remove_file(&file).is_ok() {
            remove_sidecar(&file);
            removed += 1;
        }
    }
    removed
}

/// Remove `Fnn` folders left empty (or holding only `._` files) in the old
/// music folder, unless Finder syncs this iPod (it has an iTunesDB).
fn remove_empty_short_dirs(root: &Path, old_music: &Path) -> usize {
    if root
        .join(super::device::ITUNES_DIR)
        .join("iTunesDB")
        .is_file()
    {
        return 0;
    }
    let mut removed = 0;
    for e in fs::read_dir(old_music).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let short = name.len() == 3
            && name.as_bytes()[0].eq_ignore_ascii_case(&b'f')
            && name[1..].bytes().all(|b| b.is_ascii_digit());
        if !short || !e.path().is_dir() {
            continue;
        }
        let Ok(items) = fs::read_dir(e.path()) else {
            continue;
        };
        let items: Vec<_> = items.flatten().map(|i| i.path()).collect();
        if items.iter().all(|p| is_apple_double(p)) {
            for p in &items {
                let _ = fs::remove_file(p);
            }
            if fs::remove_dir(e.path()).is_ok() {
                removed += 1;
                remove_sidecar(&e.path());
            }
        }
    }
    removed
}

fn playlist_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.') && storage::is_playlist(name) && p.is_file()
        })
        .collect();
    files.sort();
    files
}

/// Rewrite each entry line of `src` through `map` into `dst` (atomically).
/// Returns true when a line changed and the file was written.
fn rewrite_file(src: &Path, dst: &Path, map: &dyn Fn(&str) -> Option<String>) -> bool {
    let Ok(text) = fs::read_to_string(src) else {
        return false;
    };
    let mut dirty = false;
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let body = line.trim_end_matches('\r');
            let entry = body.trim_start_matches('\u{feff}').trim();
            if entry.is_empty() || entry.starts_with('#') {
                return line.to_string();
            }
            match map(&entry.replace('\\', "/")) {
                Some(fixed) => {
                    dirty = true;
                    let bom = if body.starts_with('\u{feff}') {
                        "\u{feff}"
                    } else {
                        ""
                    };
                    format!("{bom}{fixed}{}", &line[body.len()..])
                }
                None => line.to_string(),
            }
        })
        .collect();
    if !dirty {
        return false;
    }
    let tmp = dst.with_extension("media-ferry-new");
    if fs::write(&tmp, lines.join("\n"))
        .and_then(|_| fs::rename(&tmp, dst))
        .is_ok()
    {
        true
    } else {
        let _ = fs::remove_file(&tmp);
        false
    }
}

fn remove_sidecar(file: &Path) {
    if let (Some(dir), Some(name)) = (file.parent(), file.file_name()) {
        let side = dir.join(format!("._{}", name.to_string_lossy()));
        if is_apple_double(&side) {
            let _ = fs::remove_file(side);
        }
    }
}

/// AppleDouble magic: macOS writes these `._name` files beside every file it
/// copies to a FAT volume.
const APPLE_DOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

fn is_apple_double(path: &Path) -> bool {
    use std::io::Read;
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("._"));
    if !named || !path.is_file() {
        return false;
    }
    let mut head = [0u8; 4];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && head == APPLE_DOUBLE_MAGIC
}

/// Delete macOS's `._*` AppleDouble files below each root-relative folder
/// (and beside them). Only files that carry the AppleDouble header go; the
/// firmware skips them, but they fill the disk and its file counts.
/// Returns how many were removed.
pub fn clean_apple_double(root: &Path, folders: &[&str]) -> usize {
    fn walk(dir: &Path, removed: &mut usize, depth: usize) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 8 {
                    walk(&path, removed, depth + 1);
                }
            } else if is_apple_double(&path) && fs::remove_file(&path).is_ok() {
                *removed += 1;
            }
        }
    }
    let mut removed = 0;
    for folder in folders {
        let folder = folder.trim_matches('/');
        let dir = root.join(folder);
        if dir.is_dir() {
            walk(&dir, &mut removed, 0);
        }
        // the folder's own `._name` beside it
        if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) {
            let side = parent.join(format!("._{}", name.to_string_lossy()));
            if is_apple_double(&side) && fs::remove_file(&side).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apple_double(path: &Path) {
        let mut bytes = APPLE_DOUBLE_MAGIC.to_vec();
        bytes.extend_from_slice(&[0; 60]);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn moves_this_apps_music_out_of_ipod_control() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = root.join(CONTROL_MUSIC);
        let lib = [
            "Artist/Album/01 One.flac".to_string(),
            "Artist/Album/02 Two.m4a".to_string(),
        ];
        let s1 = super::super::short_path(&lib[0]);
        let s2 = super::super::short_path(&lib[1]);
        for s in [&s1, &s2] {
            fs::create_dir_all(old.join(s).parent().unwrap()).unwrap();
            fs::write(old.join(s), b"audio").unwrap();
        }
        apple_double(&old.join(&s1).with_file_name(format!(
            "._{}",
            old.join(&s1).file_name().unwrap().to_string_lossy()
        )));
        // a file Finder wrote: not in the manifest, never moved
        fs::create_dir_all(old.join("F00")).unwrap();
        fs::write(old.join("F00/FINDER.m4a"), b"x").unwrap();
        let mut m = Manifest::default();
        m.remember(&s1, 5, 1.0, 5, "");
        m.remember(&s2, 5, 1.0, 5, "k2");
        m.save(&old.to_string_lossy()).unwrap();
        fs::create_dir_all(root.join("Playlists")).unwrap();
        fs::write(
            root.join("Playlists/Mix.m3u8"),
            format!(
                "#EXTM3U\n/iPod_Control/Music/{s1}\r\n/iPod_Control/Music/{s2}\n/other/x.mp3\n"
            ),
        )
        .unwrap();
        fs::write(old.join("Liked Songs.m3u8"), format!("#EXTM3U\n{s2}\n")).unwrap();

        let mut logs = Vec::new();
        let n = migrate_out_of_control(root, "Music", &lib, &mut logs);
        assert_eq!(n, 2, "{logs:?}");
        assert!(root.join("Music/Artist/Album/01 One.flac").is_file());
        assert!(root.join("Music/Artist/Album/02 Two.m4a").is_file());
        assert!(!old.join(&s1).exists());
        assert!(
            !old.join(&s1).parent().unwrap().exists()
                || old.join(&s1).parent().unwrap().ends_with("F00"),
            "emptied by the move: {logs:?}"
        );
        let mix = fs::read_to_string(root.join("Playlists/Mix.m3u8")).unwrap();
        assert_eq!(mix, "#EXTM3U\n/Music/Artist/Album/01 One.flac\r\n/Music/Artist/Album/02 Two.m4a\n/other/x.mp3\n");
        let liked = fs::read_to_string(root.join("Music/Liked Songs.m3u8")).unwrap();
        assert_eq!(liked, "#EXTM3U\nArtist/Album/02 Two.m4a\n");
        assert!(!old.join("Liked Songs.m3u8").exists());
        let nm = Manifest::load(&root.join("Music").to_string_lossy());
        assert!(nm
            .lookup("Artist/Album/02 Two.m4a")
            .is_some_and(|r| r.content_key == "k2"));
        assert!(
            !Path::new(&Manifest::path_for(&old.to_string_lossy())).exists(),
            "old manifest removed once empty"
        );
        // a second run has nothing to do
        assert_eq!(
            migrate_out_of_control(root, "Music", &lib, &mut Vec::new()),
            0
        );
        // a stale copy left behind (the new folder already had its namesake)
        // goes once nothing in it is still in the old folder
        fs::write(old.join("Liked Songs.m3u8"), format!("#EXTM3U\n{s2}\n")).unwrap();
        fs::write(old.join("Keep.m3u8"), "#EXTM3U\nF00/FINDER.m4a\n").unwrap();
        fs::write(root.join("Music/Keep.m3u8"), "#EXTM3U\n").unwrap();
        let mut logs = Vec::new();
        migrate_out_of_control(root, "Music", &lib, &mut logs);
        assert!(!old.join("Liked Songs.m3u8").exists(), "{logs:?}");
        assert!(
            old.join("Keep.m3u8").exists(),
            "still names a file in the old folder"
        );
        // the Fnn folders the move emptied are gone; F00 (Finder's file) stays
        let short_dir = old.join(&s1).parent().unwrap().to_path_buf();
        assert!(
            !short_dir.exists() || short_dir.ends_with("F00"),
            "{logs:?}"
        );
        assert!(old.join("F00/FINDER.m4a").is_file());
    }

    #[test]
    fn cleans_only_real_apple_double_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Music/A")).unwrap();
        apple_double(&root.join("Music/A/._1.flac"));
        apple_double(&root.join("._Music"));
        fs::write(root.join("Music/A/._not-apple"), b"hello").unwrap();
        fs::write(root.join("Music/A/1.flac"), b"x").unwrap();
        assert_eq!(clean_apple_double(root, &["Music"]), 2);
        assert!(root.join("Music/A/._not-apple").exists());
        assert!(root.join("Music/A/1.flac").exists());
    }
}
