//! Safely eject the active player's mounted volumes (internal + SD card).
//!
//! - macOS: `diskutil eject <mount>`, falling back to `diskutil unmount <mount>`.
//! - Linux: unmount every volume first (`udisksctl unmount -b <dev>`, else
//!   `umount <mount>`), then power the drives off (`udisksctl power-off -b <disk>`,
//!   else `eject <dev>`). Unmounting first matters: a Walkman shows its internal
//!   memory and SD card as two LUNs of one USB device, and udisks refuses to power
//!   it off while a sibling is still mounted.
//! - Windows: PowerShell drives the Explorer "Eject" verb on the drive letter
//!   (`Shell.Application` → `Namespace(17).ParseName('E:').InvokeVerb('Eject')`),
//!   then waits for the letter to disappear. That is the same path as "Eject" in
//!   Explorer, needs no admin rights and also releases the USB device; the verb
//!   returns nothing, so success is judged by the drive going away.

use crate::storage;
use crate::sync::AppConfig;
use crate::walkman;
use std::process::Command;

/// One mounted volume of the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Human label: "internal" or "SD card".
    pub label: &'static str,
    /// Volume root (`/Volumes/WALKMAN`, `/media/me/WALKMAN`, `E:\`).
    pub root: String,
}

/// The active player's volumes to eject, or why there is nothing to eject.
pub fn player_volumes(config: &AppConfig) -> Result<Vec<Volume>, String> {
    let sd = if config.settings.has_sd_slot() {
        config.sd_drive()
    } else {
        String::new()
    };
    // the library's share or drive is not the player's to take away
    let ours = |drive: String| match config.refusal_for(&drive) {
        Some(_) => String::new(),
        None => drive,
    };
    pick_volumes(&ours(config.internal_drive()), &ours(sd), storage::isdir)
}

/// Pure part of [`player_volumes`]: map the music folders to volume roots,
/// dropping empty, remote, unmounted and duplicate entries.
pub fn pick_volumes(
    internal: &str,
    sd: &str,
    mounted: impl Fn(&str) -> bool,
) -> Result<Vec<Volume>, String> {
    if storage::is_remote(internal) || storage::is_remote(sd) {
        return Err(
            "nothing to eject — this player is reached over ADB/MTP; just unplug it".into(),
        );
    }
    let mut out: Vec<Volume> = Vec::new();
    for (label, music) in [("internal", internal), ("SD card", sd)] {
        if music.trim().is_empty() {
            continue;
        }
        let root = walkman::volume_root(music);
        if root.is_empty() || !mounted(&root) {
            continue;
        }
        if out
            .iter()
            .any(|v| storage::fold_path(&v.root) == storage::fold_path(&root))
        {
            continue;
        }
        out.push(Volume { label, root });
    }
    if out.is_empty() {
        return Err("nothing to eject — the player is not connected".into());
    }
    Ok(out)
}

/// Outcome of an eject run.
pub struct EjectResult {
    pub ok: bool,
    pub logs: Vec<String>,
}

/// Eject every volume. Runs external tools; call from a background task.
pub fn eject_volumes(volumes: &[Volume], progress: &mut dyn FnMut(&str, u64, u64)) -> EjectResult {
    let total = volumes.len() as u64;
    let mut logs = Vec::new();
    let mut ok = true;
    if cfg!(target_os = "macos") {
        for (i, v) in volumes.iter().enumerate() {
            progress(&format!("Ejecting {}...", v.root), i as u64, total);
            ok &= eject_macos(v, &mut logs);
        }
    } else if cfg!(windows) {
        for (i, v) in volumes.iter().enumerate() {
            progress(&format!("Ejecting {}...", v.root), i as u64, total);
            ok &= eject_windows(v, &mut logs);
        }
    } else {
        ok = eject_linux(volumes, progress, &mut logs);
    }
    progress("Done", total, total);
    logs.push(String::new());
    logs.push(if ok {
        "Safe to unplug the player.".into()
    } else {
        "Not ejected — close any app or window using the player (Finder/Explorer, a music \
         player, a terminal in that folder) and try again."
            .into()
    });
    EjectResult { ok, logs }
}

/// A command line to try: program and arguments.
pub type Cmd = (&'static str, Vec<String>);

fn run(cmd: &Cmd, logs: &mut Vec<String>) -> bool {
    let (program, args) = cmd;
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let shown = if *program == "powershell" {
        "powershell (Eject verb)".to_string()
    } else {
        format!("{program} {}", args.join(" "))
    };
    match command.output() {
        Ok(out) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let text = text.trim();
            let mark = if out.status.success() { "ok" } else { "failed" };
            if text.is_empty() {
                logs.push(format!("  $ {shown} — {mark}"));
            } else {
                logs.push(format!("  $ {shown} — {mark}: {}", text.replace('\n', " ")));
            }
            out.status.success()
        }
        Err(err) => {
            logs.push(format!("  $ {shown} — could not run: {err}"));
            false
        }
    }
}

/// Run the commands in order until one succeeds.
fn run_first(cmds: &[Cmd], logs: &mut Vec<String>) -> bool {
    cmds.iter().any(|cmd| run(cmd, logs))
}

// ---------------------------------------------------------------- macOS

/// `diskutil eject`, then `diskutil unmount` if the eject is refused.
pub fn macos_commands(mount: &str) -> Vec<Cmd> {
    vec![
        ("diskutil", vec!["eject".into(), mount.into()]),
        ("diskutil", vec!["unmount".into(), mount.into()]),
    ]
}

/// Only volumes under `/Volumes/` are external; never touch the boot disk.
pub fn macos_mount_is_safe(mount: &str) -> bool {
    let m = mount.trim_end_matches('/');
    m.starts_with("/Volumes/") && m.len() > "/Volumes/".len()
}

fn eject_macos(v: &Volume, logs: &mut Vec<String>) -> bool {
    logs.push(format!("{} — {}", v.label, v.root));
    if !macos_mount_is_safe(&v.root) {
        logs.push("  refused: not a volume under /Volumes".into());
        return false;
    }
    run_first(&macos_commands(&v.root), logs)
}

// ---------------------------------------------------------------- Linux

/// One line of `/proc/mounts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    pub device: String,
    pub mount: String,
}

/// Undo the octal escapes `/proc/mounts` uses for space, tab, newline, `\`.
fn unescape_mount(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 4 <= bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct.iter().all(|b| (b'0'..=b'7').contains(b)) {
                let n = oct
                    .iter()
                    .fold(0u32, |acc, b| acc * 8 + u32::from(b - b'0'));
                if let Ok(n) = u8::try_from(n) {
                    out.push(n);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_proc_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let device = fields.next()?;
            let mount = fields.next()?;
            Some(MountEntry {
                device: unescape_mount(device),
                mount: unescape_mount(mount),
            })
        })
        .collect()
}

/// The mount holding `path`: the longest mount point that is `path` or a parent of it.
pub fn find_mount<'a>(mounts: &'a [MountEntry], path: &str) -> Option<&'a MountEntry> {
    let path = path.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    mounts
        .iter()
        .filter(|m| {
            let mp = m.mount.trim_end_matches('/');
            mp.is_empty() || path == mp || path.starts_with(&format!("{mp}/"))
        })
        .max_by_key(|m| m.mount.len())
}

/// Never unmount the system's own file systems.
pub fn linux_mount_is_safe(entry: &MountEntry) -> bool {
    const SYSTEM: &[&str] = &[
        "/",
        "/boot",
        "/boot/efi",
        "/efi",
        "/home",
        "/usr",
        "/var",
        "/opt",
        "/srv",
        "/root",
        "/tmp",
        "/nix",
        "/snap",
    ];
    let mp = entry.mount.trim_end_matches('/');
    let mp = if mp.is_empty() { "/" } else { mp };
    entry.device.starts_with("/dev/") && !SYSTEM.contains(&mp)
}

pub fn linux_unmount_commands(entry: &MountEntry) -> Vec<Cmd> {
    vec![
        (
            "udisksctl",
            vec![
                "unmount".into(),
                "--no-user-interaction".into(),
                "-b".into(),
                entry.device.clone(),
            ],
        ),
        ("umount", vec![entry.mount.clone()]),
    ]
}

pub fn linux_power_off_commands(disk: &str) -> Vec<Cmd> {
    vec![
        (
            "udisksctl",
            vec![
                "power-off".into(),
                "--no-user-interaction".into(),
                "-b".into(),
                disk.into(),
            ],
        ),
        ("eject", vec![disk.into()]),
    ]
}

/// `/dev/sdb1` → `/dev/sdb` via sysfs; the device itself when it is a whole disk.
fn whole_disk(device: &str) -> String {
    let Ok(real) = std::fs::canonicalize(device) else {
        return device.to_string();
    };
    let Some(name) = real.file_name().and_then(|n| n.to_str()) else {
        return device.to_string();
    };
    let sys = std::path::Path::new("/sys/class/block").join(name);
    if !sys.join("partition").exists() {
        return real.to_string_lossy().into_owned();
    }
    std::fs::canonicalize(&sys)
        .ok()
        .and_then(|p| {
            p.parent()
                .and_then(|d| d.file_name())
                .map(|d| format!("/dev/{}", d.to_string_lossy()))
        })
        .unwrap_or_else(|| device.to_string())
}

fn eject_linux(
    volumes: &[Volume],
    progress: &mut dyn FnMut(&str, u64, u64),
    logs: &mut Vec<String>,
) -> bool {
    let table = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mounts = parse_proc_mounts(&table);
    let total = volumes.len() as u64;
    let mut ok = true;
    let mut disks: Vec<String> = Vec::new();
    for (i, v) in volumes.iter().enumerate() {
        progress(&format!("Unmounting {}...", v.root), i as u64, total);
        logs.push(format!("{} — {}", v.label, v.root));
        let Some(entry) = find_mount(&mounts, &v.root) else {
            logs.push("  not in /proc/mounts — already unmounted".into());
            continue;
        };
        if !linux_mount_is_safe(entry) {
            logs.push(format!(
                "  refused: {} on {} looks like a system disk",
                entry.device, entry.mount
            ));
            ok = false;
            continue;
        }
        if run_first(&linux_unmount_commands(entry), logs) {
            let disk = whole_disk(&entry.device);
            if !disks.contains(&disk) {
                disks.push(disk);
            }
        } else {
            ok = false;
        }
    }
    if ok {
        for disk in &disks {
            progress(&format!("Powering off {disk}..."), total, total);
            if !run_first(&linux_power_off_commands(disk), logs) {
                // Unmounted is already safe to unplug; power-off is a courtesy.
                logs.push(format!("  {disk} unmounted but not powered off"));
            }
        }
    }
    ok
}

// ---------------------------------------------------------------- Windows

/// `E:\MUSIC` / `e:` / `E:\` → `E:`.
pub fn windows_drive_letter(root: &str) -> Option<String> {
    let mut chars = root.chars();
    let letter = chars.next()?;
    (letter.is_ascii_alphabetic() && chars.next() == Some(':'))
        .then(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// The drive Windows boots from (never ejected).
fn windows_system_drive() -> String {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|d| windows_drive_letter(&d))
        .unwrap_or_else(|| "C:".into())
}

/// PowerShell that invokes Explorer's Eject verb and waits up to ~10 s for the
/// drive to vanish; exit code 0 means it is gone.
pub fn windows_eject_script(drive: &str) -> String {
    format!(
        "$d = '{drive}'; \
         $item = (New-Object -ComObject Shell.Application).Namespace(17).ParseName($d); \
         if (-not $item) {{ Write-Output 'drive not found'; exit 2 }}; \
         $item.InvokeVerb('Eject'); \
         for ($i = 0; $i -lt 40; $i++) {{ \
           if (-not (Test-Path ($d + '\\'))) {{ exit 0 }}; Start-Sleep -Milliseconds 250 \
         }}; \
         Write-Output 'drive is still mounted (in use?)'; exit 1"
    )
}

pub fn windows_commands(drive: &str) -> Vec<Cmd> {
    vec![(
        "powershell",
        vec![
            "-NoProfile".into(),
            "-STA".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            windows_eject_script(drive),
        ],
    )]
}

fn eject_windows(v: &Volume, logs: &mut Vec<String>) -> bool {
    logs.push(format!("{} — {}", v.label, v.root));
    let Some(drive) = windows_drive_letter(&v.root) else {
        logs.push("  refused: no drive letter".into());
        return false;
    };
    if drive == windows_system_drive() {
        logs.push(format!("  refused: {drive} is the system drive"));
        return false;
    }
    run_first(&windows_commands(&drive), logs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_internal_and_sd_roots() {
        let got = pick_volumes("/Volumes/WALKMAN/MUSIC", "/Volumes/SD/MUSIC", |_| true).unwrap();
        assert_eq!(
            got,
            vec![
                Volume {
                    label: "internal",
                    root: "/Volumes/WALKMAN".into()
                },
                Volume {
                    label: "SD card",
                    root: "/Volumes/SD".into()
                },
            ]
        );
    }

    #[test]
    fn ipod_music_path_maps_to_volume_root() {
        let got = pick_volumes("/Volumes/IPOD/iPod_Control/Music", "", |_| true).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].root, "/Volumes/IPOD");
    }

    #[test]
    fn skips_unmounted_sd_and_duplicates() {
        let got = pick_volumes("/Volumes/WALKMAN/MUSIC", "/Volumes/SD/MUSIC", |p| {
            p == "/Volumes/WALKMAN"
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        let got =
            pick_volumes("/Volumes/WALKMAN/MUSIC", "/Volumes/WALKMAN/MUSIC", |_| true).unwrap();
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn remote_or_missing_players_have_nothing_to_eject() {
        let err = pick_volumes("adb://serial/sdcard/Music", "", |_| true).unwrap_err();
        assert!(err.contains("ADB/MTP"));
        let err = pick_volumes("/Volumes/WALKMAN/MUSIC", "", |_| false).unwrap_err();
        assert!(err.contains("not connected"));
        assert!(pick_volumes("", "", |_| true).is_err());
    }

    #[test]
    fn parses_proc_mounts_with_escapes() {
        let text = "/dev/nvme0n1p2 / ext4 rw,relatime 0 0\n\
                    proc /proc proc rw 0 0\n\
                    /dev/sdb1 /media/me/WALKMAN vfat rw,nosuid 0 0\n\
                    /dev/sdc1 /media/me/SD\\040CARD vfat rw 0 0\n";
        let mounts = parse_proc_mounts(text);
        assert_eq!(mounts.len(), 4);
        assert_eq!(mounts[3].mount, "/media/me/SD CARD");
        let hit = find_mount(&mounts, "/media/me/WALKMAN").unwrap();
        assert_eq!(hit.device, "/dev/sdb1");
        let hit = find_mount(&mounts, "/media/me/SD CARD/MUSIC").unwrap();
        assert_eq!(hit.device, "/dev/sdc1");
        // a folder on the root disk resolves to `/`, which is refused
        let hit = find_mount(&mounts, "/home/me/Music").unwrap();
        assert_eq!(hit.mount, "/");
        assert!(!linux_mount_is_safe(hit));
        assert!(linux_mount_is_safe(&mounts[2]));
        // a prefix that is not a path component does not match
        assert_eq!(
            find_mount(&mounts, "/media/me/WALKMAN2").unwrap().mount,
            "/"
        );
    }

    #[test]
    fn linux_commands_unmount_then_power_off() {
        let entry = MountEntry {
            device: "/dev/sdb1".into(),
            mount: "/media/me/WALKMAN".into(),
        };
        let un = linux_unmount_commands(&entry);
        assert_eq!(un[0].0, "udisksctl");
        assert_eq!(un[0].1.last().unwrap(), "/dev/sdb1");
        assert_eq!(un[1], ("umount", vec!["/media/me/WALKMAN".to_string()]));
        let off = linux_power_off_commands("/dev/sdb");
        assert_eq!(off[0].1[0], "power-off");
        assert_eq!(off[1], ("eject", vec!["/dev/sdb".to_string()]));
    }

    #[test]
    fn macos_commands_eject_then_unmount() {
        let cmds = macos_commands("/Volumes/WALKMAN");
        assert_eq!(
            cmds[0],
            ("diskutil", vec!["eject".into(), "/Volumes/WALKMAN".into()])
        );
        assert_eq!(cmds[1].1[0], "unmount");
        assert!(macos_mount_is_safe("/Volumes/WALKMAN"));
        assert!(!macos_mount_is_safe("/"));
        assert!(!macos_mount_is_safe("/Volumes/"));
        assert!(!macos_mount_is_safe("/Users/me/Music"));
    }

    #[test]
    fn windows_drive_letters_and_script() {
        assert_eq!(windows_drive_letter("e:\\MUSIC").as_deref(), Some("E:"));
        assert_eq!(windows_drive_letter("F:\\").as_deref(), Some("F:"));
        assert_eq!(windows_drive_letter("/Volumes/X"), None);
        let script = windows_eject_script("E:");
        assert!(script.contains("$d = 'E:'"));
        assert!(script.contains("Namespace(17)"));
        assert!(script.contains("InvokeVerb('Eject')"));
        assert_eq!(windows_commands("E:")[0].0, "powershell");
    }
}
