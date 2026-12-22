//! Desktop / Start Menu / Applications shortcuts. The binary is the target.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::paths;
use crate::walkman::{APP_TITLE, OLD_APP_TITLE};

pub const ICON_ICO: &[u8] = include_bytes!("../assets/media-ferry.ico");
pub const ICON_PNG: &[u8] = include_bytes!("../assets/media-ferry.png");

/// Default terminal window size (columns, rows) the app opens at.
pub const WINDOW_SIZE: (u16, u16) = (140, 45);

fn wt_size_arg() -> String {
    format!("{},{}", WINDOW_SIZE.0, WINDOW_SIZE.1)
}

pub fn find_wt() -> Option<PathBuf> {
    which("wt.exe").or_else(|| which("wt"))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn exe_path() -> Result<PathBuf> {
    std::env::current_exe().context("current_exe")
}

pub fn workdir() -> PathBuf {
    paths::data_root()
}

/// Write `bytes` to `path` unless it already holds them. True when written.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool> {
    if fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    Ok(true)
}

/// The icons built into this binary, next to it, replacing older ones. Also
/// says whether they were new or changed.
pub fn ensure_icons_next_to_exe() -> Result<(PathBuf, PathBuf, bool)> {
    let exe = exe_path()?;
    let dir = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
    let ico = dir.join("media-ferry.ico");
    let png = dir.join("media-ferry.png");
    let changed = write_if_changed(&ico, ICON_ICO)? | write_if_changed(&png, ICON_PNG)?;
    Ok((ico, png, changed))
}

pub fn shortcut_spec(wt: Option<&Path>, exe: &Path, workdir: &Path) -> (String, String) {
    if let Some(wt) = wt {
        let args = format!(
            "--size {} --title \"{APP_TITLE}\" --suppressApplicationTitle -d \"{}\" -- \"{}\"",
            wt_size_arg(),
            workdir.display(),
            exe.display()
        );
        return (wt.to_string_lossy().into_owned(), args);
    }
    (exe.to_string_lossy().into_owned(), String::new())
}

pub fn window_command(wt: Option<&Path>, exe: &Path, workdir: &Path) -> Option<Vec<String>> {
    let wt = wt?;
    Some(vec![
        wt.to_string_lossy().into_owned(),
        "--size".into(),
        wt_size_arg(),
        "--title".into(),
        APP_TITLE.into(),
        "--suppressApplicationTitle".into(),
        "-d".into(),
        workdir.to_string_lossy().into_owned(),
        "--".into(),
        exe.to_string_lossy().into_owned(),
    ])
}

pub fn macos_shell_command(exe: &Path, workdir: &Path) -> String {
    format!(
        "cd {} && exec {}",
        shlex(&workdir.to_string_lossy()),
        shlex(&exe.to_string_lossy())
    )
}

fn shlex(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub fn shortcut_powershell(
    path: &Path,
    target: &str,
    arguments: &str,
    workdir: &Path,
    icon: Option<&Path>,
) -> String {
    let mut parts = vec![
        format!(
            "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({});",
            ps_quote(&path.to_string_lossy())
        ),
        format!("$s.TargetPath = {};", ps_quote(target)),
        format!("$s.Arguments = {};", ps_quote(arguments)),
        format!(
            "$s.WorkingDirectory = {};",
            ps_quote(&workdir.to_string_lossy())
        ),
        "$s.WindowStyle = 1;".into(),
        format!("$s.Description = {};", ps_quote(APP_TITLE)),
    ];
    if let Some(icon) = icon {
        parts.push(format!(
            "$s.IconLocation = {};",
            ps_quote(&format!("{},0", icon.display()))
        ));
    }
    parts.push("$s.Save()".into());
    parts.join(" ")
}

pub fn write_windows_shortcut(
    path: &Path,
    target: &str,
    arguments: &str,
    workdir: &Path,
    icon: Option<&Path>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let script = shortcut_powershell(path, target, arguments, workdir, icon);
    let completed = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &script])
        .output()
        .context("powershell")?;
    if !completed.status.success() {
        let detail = String::from_utf8_lossy(&completed.stderr);
        bail!("{}", detail.trim());
    }
    if !path.exists() {
        bail!("shortcut was not created: {}", path.display());
    }
    Ok(())
}

pub fn macos_command_script(exe: &Path, workdir: &Path) -> String {
    format!("#!/bin/bash\n{}\n", macos_shell_command(exe, workdir))
}

pub fn write_macos_command(path: &Path, exe: &Path, workdir: &Path, png: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, macos_command_script(exe, workdir))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(path, perms)?;
    }
    apply_macos_file_icon(path, png);
    Ok(())
}

/// The script the Mac app opens, next to the program.
fn command_beside(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{APP_TITLE}.command"))
}

/// What the Mac app does. It opens a script in Terminal as Finder would:
/// telling Terminal to run it would need the user's leave to control Terminal.
fn macos_app_source(command: &Path) -> String {
    let open = format!("open -a Terminal {}", shlex(&command.to_string_lossy()));
    format!("do shell script {}\n", osascript_string(&open))
}

pub fn write_macos_app(path: &Path, exe: &Path, workdir: &Path, png: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let command = command_beside(exe);
    write_macos_command(&command, exe, workdir, png)?;
    let source = macos_app_source(&command);
    let completed = Command::new("osacompile")
        .args(["-o", &path.to_string_lossy()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(stdin) = child.stdin.as_mut() {
                stdin.write_all(source.as_bytes())?;
            }
            child.wait_with_output()
        });
    match completed {
        Ok(out) if out.status.success() && path.exists() => {
            apply_macos_app_icon(path, png);
            Ok(())
        }
        Ok(out) => {
            let detail = String::from_utf8_lossy(&out.stderr);
            bail!("{}", detail.trim());
        }
        Err(err) => Err(err.into()),
    }
}

fn osascript_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn apply_macos_file_icon(path: &Path, png: &Path) {
    if !cfg!(target_os = "macos") || !png.is_file() || !path.exists() {
        return;
    }
    let source = format!(
        "ObjC.import('AppKit');\nvar img = $.NSImage.alloc.initWithContentsOfFile({});\n$.NSWorkspace.sharedWorkspace.setIconForFileOptions(img, {}, 0);\n",
        serde_json::json!(path_str(png)),
        serde_json::json!(path_str(path)),
    );
    let _ = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", &source])
        .output();
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn apply_macos_app_icon(app: &Path, png: &Path) {
    if !cfg!(target_os = "macos") || !png.is_file() {
        return;
    }
    let dest = app.join("Contents").join("Resources").join("applet.icns");
    if let Some(icns) = png_to_icns(png) {
        if dest.parent().map(|p| p.is_dir()).unwrap_or(false) {
            let _ = fs::copy(&icns, &dest);
        }
        if let Some(parent) = icns.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
    apply_macos_file_icon(app, png);
}

fn png_to_icns(png: &Path) -> Option<PathBuf> {
    if which("sips").is_none() || which("iconutil").is_none() {
        return None;
    }
    let tmp = std::env::temp_dir().join(format!("media-ferry-icon-{}", std::process::id()));
    let iconset = tmp.join("icon.iconset");
    let _ = fs::create_dir_all(&iconset);
    let pairs = [
        (16, "icon_16x16.png"),
        (32, "icon_16x16@2x.png"),
        (32, "icon_32x32.png"),
        (64, "icon_32x32@2x.png"),
        (128, "icon_128x128.png"),
        (256, "icon_128x128@2x.png"),
        (256, "icon_256x256.png"),
        (512, "icon_512x512@2x.png"),
        (512, "icon_512x512.png"),
        (1024, "icon_512x512@2x.png"),
    ];
    for (px, name) in pairs {
        let out = iconset.join(name);
        let status = Command::new("sips")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .args([
                "-z",
                &px.to_string(),
                &px.to_string(),
                &png.to_string_lossy(),
                "--out",
                &out.to_string_lossy(),
            ])
            .status()
            .ok()?;
        if !status.success() {
            let _ = fs::remove_dir_all(&tmp);
            return None;
        }
    }
    let icns = tmp.join("icon.icns");
    let status = Command::new("iconutil")
        .args([
            "-c",
            "icns",
            &iconset.to_string_lossy(),
            "-o",
            &icns.to_string_lossy(),
        ])
        .status()
        .ok()?;
    if !status.success() || !icns.is_file() {
        let _ = fs::remove_dir_all(&tmp);
        return None;
    }
    Some(icns)
}

pub fn default_shortcut_paths() -> Result<Vec<PathBuf>> {
    #[cfg(windows)]
    {
        let desktop = dirs::desktop_dir().context("desktop")?;
        let programs = dirs::data_dir()
            .map(|p| {
                p.join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
            })
            .context("start menu")?;
        Ok(vec![
            desktop.join(format!("{APP_TITLE}.lnk")),
            programs.join(format!("{APP_TITLE}.lnk")),
        ])
    }
    #[cfg(not(windows))]
    {
        let home = dirs::home_dir().context("home")?;
        Ok(vec![
            home.join("Desktop").join(format!("{APP_TITLE}.command")),
            home.join("Applications").join(format!("{APP_TITLE}.app")),
        ])
    }
}

/// Install shortcuts. `dest_override` is for tests (temp dirs); production uses Desktop/Start Menu.
pub fn install_shortcut_to(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let exe = exe_path()?;
    let workdir = workdir();
    // the shortcuts start in it
    let _ = fs::create_dir_all(&workdir);
    let (ico, png, _) = ensure_icons_next_to_exe()?;
    remove_legacy_shortcuts(paths);
    let mut written = Vec::new();
    if cfg!(windows) {
        let wt = find_wt();
        let (target, arguments) = shortcut_spec(wt.as_deref(), &exe, &workdir);
        for path in paths {
            write_windows_shortcut(path, &target, &arguments, &workdir, Some(&ico))?;
            written.push(path.clone());
        }
        return Ok(written);
    }
    if let Some(command) = paths.first() {
        write_macos_command(command, &exe, &workdir, &png)?;
        written.push(command.clone());
    }
    if let Some(app) = paths.get(1) {
        if write_macos_app(app, &exe, &workdir, &png).is_ok() {
            written.push(app.clone());
        }
    }
    Ok(written)
}

pub fn install_shortcut() -> Result<Vec<PathBuf>> {
    let paths = default_shortcut_paths()?;
    install_shortcut_to(&paths)
}

/// The shortcuts the app wrote under its old name, beside `paths`
/// (`Walkman Sync.app` next to `Media Ferry.app`).
pub fn legacy_shortcut_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|p| {
            let ext = p.extension()?.to_string_lossy().into_owned();
            Some(p.with_file_name(format!("{OLD_APP_TITLE}.{ext}")))
        })
        .filter(|p| p.exists())
        .collect()
}

/// Remove the old-name shortcuts: they launch the binary from before the
/// rename, with its old icon.
pub fn remove_legacy_shortcuts(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for old in legacy_shortcut_paths(paths) {
        let gone = if old.is_dir() {
            fs::remove_dir_all(&old)
        } else {
            fs::remove_file(&old)
        };
        if gone.is_ok() {
            removed.push(old);
        }
    }
    removed
}

/// On launch of a release build: when shortcuts are installed and this
/// binary's icon is new or changed, or old-name shortcuts are still there,
/// write them again so they open this binary with its icon. A rebuild with a
/// new icon then shows it after one launch. Returns the shortcuts written.
pub fn refresh_shortcuts() -> Vec<PathBuf> {
    if cfg!(debug_assertions) || std::env::var_os("MEDIA_FERRY_NO_SHORTCUT_REFRESH").is_some() {
        return Vec::new();
    }
    let Ok(paths) = default_shortcut_paths() else {
        return Vec::new();
    };
    let legacy = !legacy_shortcut_paths(&paths).is_empty();
    if !legacy && !paths.iter().any(|p| p.exists()) {
        return Vec::new(); // never installed: leave the desktop alone
    }
    let changed = ensure_icons_next_to_exe()
        .map(|(_, _, c)| c)
        .unwrap_or(false)
        // an app from before it had a script beside the program
        || (cfg!(target_os = "macos") && exe_path().is_ok_and(|e| !command_beside(&e).exists()));
    if !legacy && !changed {
        return Vec::new();
    }
    install_shortcut_to(&paths).unwrap_or_default()
}

/// Removes `shortcuts` and, when `exe` is in `program` (the folder the install
/// script uses), the program. Returns what was removed and what could not be.
/// A program elsewhere, such as a build in the repo, stays.
fn uninstall_from(
    shortcuts: &[PathBuf],
    exe: &Path,
    program: &Path,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut removed = remove_legacy_shortcuts(shortcuts);
    let mut kept = Vec::new();
    let mut note = |path: PathBuf, done: std::io::Result<()>| match done {
        Ok(()) => removed.push(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => kept.push(format!("{}: {e}", path.display())),
    };
    for path in shortcuts {
        let done = match path.is_dir() {
            true => fs::remove_dir_all(path),
            false => fs::remove_file(path),
        };
        note(path.clone(), done);
    }
    let real = |p: &Path| fs::canonicalize(p).ok();
    let installed = exe.parent().and_then(real);
    if installed.is_none() || installed != real(program) {
        return (removed, kept);
    }
    // what the install script and `ensure_icons_next_to_exe` put there
    for name in [
        "media-ferry.ico",
        "media-ferry.png",
        "media-ferry.old",
        "COPYING",
        "THIRD-PARTY-NOTICES.txt",
    ] {
        let _ = fs::remove_file(program.join(name));
    }
    let _ = fs::remove_file(command_beside(exe));
    let done = if cfg!(windows) {
        // a running program cannot be deleted there, only moved
        let away = format!("media-ferry-removed-{}.exe", std::process::id());
        fs::rename(exe, std::env::temp_dir().join(away))
    } else {
        fs::remove_file(exe)
    };
    note(exe.to_path_buf(), done);
    // only goes when nothing else is in it
    let _ = fs::remove_dir(program);
    (removed, kept)
}

pub fn uninstall() -> Result<(Vec<PathBuf>, Vec<String>)> {
    Ok(uninstall_from(
        &default_shortcut_paths()?,
        &exe_path()?,
        &paths::program_dir(),
    ))
}

/// Keeps a window that opened just for the app until ⏎, so an error in it can
/// be read. macOS's Terminal keeps its window by itself.
pub fn hold_window() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::GetConsoleProcessList;
        let mut ids = [0u32; 2];
        // SAFETY: the buffer holds as many ids as it is said to
        let others = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), 2) } > 1;
        if !others {
            eprintln!("\nPress Enter to close this window.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_takes_the_installed_program_and_leaves_data() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("Media Ferry");
        let program = data.join("app");
        let app = tmp.path().join("Media Ferry.app");
        let link = tmp.path().join("Media Ferry.command");
        let fill = || {
            fs::create_dir_all(&program).unwrap();
            fs::create_dir_all(app.join("Contents")).unwrap();
            for name in [
                "media-ferry",
                "media-ferry.png",
                "Media Ferry.command",
                "COPYING",
                "THIRD-PARTY-NOTICES.txt",
            ] {
                fs::write(program.join(name), "x").unwrap();
            }
            fs::write(&link, "x").unwrap();
            fs::write(data.join("sync.json"), "{}").unwrap();
        };
        let shortcuts = [link.clone(), app.clone(), tmp.path().join("never.lnk")];

        // a build elsewhere: only the shortcuts go
        fill();
        let built = data.join("media-ferry");
        fs::write(&built, "x").unwrap();
        let (removed, kept) = uninstall_from(&shortcuts, &built, &program);
        assert_eq!(removed, [link.clone(), app.clone()]);
        assert!(kept.is_empty() && built.exists() && program.join("media-ferry").exists());

        fill();
        let exe = program.join("media-ferry");
        let (removed, kept) = uninstall_from(&shortcuts, &exe, &program);
        assert_eq!(removed, [link.clone(), app.clone(), exe]);
        assert!(kept.is_empty() && !program.exists());
        assert!(data.join("sync.json").is_file());
    }

    #[test]
    fn the_mac_app_opens_its_script_without_controlling_terminal() {
        let source = macos_app_source(Path::new("/a b/it's.command"));
        assert_eq!(
            source,
            "do shell script \"open -a Terminal '/a b/it'\\\\''s.command'\"\n"
        );
        assert!(!source.contains("tell"));
    }

    #[test]
    fn icons_are_replaced_when_they_change() {
        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("media-ferry.png");
        assert!(write_if_changed(&png, b"old").unwrap(), "missing: written");
        assert!(
            !write_if_changed(&png, b"old").unwrap(),
            "same bytes: left alone"
        );
        assert!(write_if_changed(&png, b"new").unwrap(), "changed: replaced");
        assert_eq!(fs::read(&png).unwrap(), b"new");
    }

    #[test]
    fn old_name_shortcuts_are_found_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let desktop = tmp.path().join("Desktop");
        let apps = tmp.path().join("Applications");
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(apps.join(format!("{OLD_APP_TITLE}.app")).join("Contents")).unwrap();
        fs::write(
            desktop.join(format!("{OLD_APP_TITLE}.command")),
            "#!/bin/bash\n",
        )
        .unwrap();
        fs::write(desktop.join("Other.command"), "#!/bin/bash\n").unwrap();
        let paths = vec![
            desktop.join(format!("{APP_TITLE}.command")),
            apps.join(format!("{APP_TITLE}.app")),
        ];
        assert_eq!(legacy_shortcut_paths(&paths).len(), 2);
        assert_eq!(remove_legacy_shortcuts(&paths).len(), 2);
        assert!(legacy_shortcut_paths(&paths).is_empty());
        assert!(desktop.join("Other.command").exists(), "other files stay");
    }
}
