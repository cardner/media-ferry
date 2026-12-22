//! The first-run screen's folder: where music usually is, and the system's
//! own folder picker. The screen itself is in `tui`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the system or its music app keeps music, when there is such a folder.
/// Apple's apps keep the artists some way below `Music`.
pub fn usual_folder() -> Option<PathBuf> {
    usual_folder_in(&dirs::audio_dir()?)
}

fn usual_folder_in(music: &Path) -> Option<PathBuf> {
    [
        "Music/Media.localized/Music",
        "Music/Media/Music",
        "iTunes/iTunes Media/Music",
        "",
    ]
    .iter()
    .map(|below| match *below {
        "" => music.to_path_buf(),
        below => below.split('/').fold(music.to_path_buf(), |p, n| p.join(n)),
    })
    .find(|p| p.is_dir())
}

/// Whether [`pick_folder`] has a picker to open here.
pub fn has_picker() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

const TITLE: &str = "Choose your music folder";

/// Opens the system's folder picker and waits for it. `None`: cancelled.
pub fn pick_folder() -> Result<Option<String>, String> {
    let mut command = if cfg!(windows) {
        // the owner window puts the picker in front of the terminal
        let script = format!(
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $top = New-Object System.Windows.Forms.Form -Property @{{TopMost = $true}}; \
             $pick = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $pick.Description = '{TITLE}'; \
             if ($pick.ShowDialog($top) -eq 'OK') {{ [Console]::Write($pick.SelectedPath) }}"
        );
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-STA", "-Command", &script]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/osascript");
        c.args(["-e", "activate", "-e"]);
        c.arg(format!(
            "POSIX path of (choose folder with prompt \"{TITLE}\")"
        ));
        c
    } else {
        return Err("no folder picker here: type the folder".into());
    };
    let out = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("the folder picker did not open: {e}"))?;
    picked(
        out.status.success(),
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

fn picked(ok: bool, out: &str, err: &str) -> Result<Option<String>, String> {
    let path = out.trim_end_matches(['\r', '\n']);
    match (ok, path) {
        // AppleScript's "User canceled."
        (false, _) if err.contains("-128") => Ok(None),
        (false, _) => Err("the folder picker did not open: type the folder".into()),
        (true, "") => Ok(None),
        (true, path) => Ok(Some(path.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_folder_that_holds_the_artists() {
        let tmp = tempfile::tempdir().unwrap();
        let music = tmp.path().join("Music");
        assert_eq!(usual_folder_in(&music), None);
        std::fs::create_dir(&music).unwrap();
        assert_eq!(usual_folder_in(&music), Some(music.clone()));
        let media = music.join("Music").join("Media.localized").join("Music");
        std::fs::create_dir_all(&media).unwrap();
        assert_eq!(usual_folder_in(&music), Some(media));
    }

    #[test]
    fn reads_what_the_picker_said() {
        assert_eq!(
            picked(true, "/Users/a/My Music/\n", ""),
            Ok(Some("/Users/a/My Music/".into()))
        );
        assert_eq!(picked(true, "", ""), Ok(None));
        let cancelled = "execution error: User canceled. (-128)";
        assert_eq!(picked(false, "", cancelled), Ok(None));
        assert!(picked(false, "", "no such thing").is_err());
    }
}
