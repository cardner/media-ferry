//! Recognise a mounted iPod and read its FireWire GUID and model.
//!
//! GUID lookup follows morgenman/RepriseOS-Sync-Tool `ipodsync/sync.py`
//! (`detect_guid`) @ 477c54f (GPL-3.0), with the plist form of SysInfoExtended
//! and a macOS USB-serial fallback added.

use std::path::{Path, PathBuf};

use crate::storage::{self, volume};

pub const CONTROL_DIR: &str = "iPod_Control";
pub const ITUNES_DIR: &str = "iPod_Control/iTunes";

/// A volume root that holds an Apple iPod database folder.
pub fn is_ipod_root(root: &Path) -> bool {
    root.join(CONTROL_DIR).is_dir()
}

/// iPod volume root and its music folder relative to it ("iPod_Control/Music"),
/// in the on-disk spelling: the iTunesDB and the playlists store exact paths.
pub fn ipod_layout(dest: &str) -> Option<(PathBuf, String)> {
    if dest.is_empty() || storage::is_remote(dest) {
        return None;
    }
    let root = PathBuf::from(volume::volume_root(dest));
    if !is_ipod_root(&root) {
        return None;
    }
    let rel = Path::new(dest)
        .strip_prefix(&root)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|_| PathBuf::from("Music"));
    let mut on_disk = root.clone();
    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy().into_owned();
        on_disk = volume::child_named(&on_disk, &name).unwrap_or_else(|| on_disk.join(&name));
        parts.push(
            on_disk
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(name),
        );
    }
    let folder = if parts.is_empty() {
        "Music".to_string()
    } else {
        parts.join("/")
    };
    Some((root, folder))
}

fn is_guid(v: &str) -> bool {
    v.len() == 16 && v.chars().all(|c| c.is_ascii_hexdigit())
}

/// FirewireGuid from SysInfo (`FirewireGuid: 0x000A27…`) or SysInfoExtended
/// (`<key>FireWireGUID</key><string>000A27…</string>`).
pub fn guid_from_sysinfo(text: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if !line.to_ascii_lowercase().contains("firewireguid") {
            continue;
        }
        if line.contains("<key>") {
            let next = lines.peek().copied().unwrap_or("");
            let v = next
                .trim()
                .trim_start_matches("<string>")
                .trim_end_matches("</string>")
                .trim();
            let v = v.strip_prefix("0x").unwrap_or(v);
            if is_guid(v) {
                return Some(v.to_ascii_uppercase());
            }
            continue;
        }
        let v = line.split_once(':').map(|(_, v)| v).unwrap_or("").trim();
        let v = v.strip_prefix("0x").unwrap_or(v);
        if is_guid(v) {
            return Some(v.to_ascii_uppercase());
        }
    }
    None
}

/// Model string from SysInfo (`ModelNumStr: xA623`), when present.
pub fn model_from_sysinfo(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.trim_start().starts_with("ModelNumStr"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn read_sysinfo(root: &Path) -> Vec<String> {
    ["SysInfoExtended", "SysInfo"]
        .iter()
        .filter_map(|name| std::fs::read(root.join(CONTROL_DIR).join("Device").join(name)).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

pub fn detect_model(root: &Path) -> Option<String> {
    read_sysinfo(root)
        .iter()
        .find_map(|t| model_from_sysinfo(t))
}

/// Order numbers of the 1st, 2nd and 3rd generation (2001 to 2004).
const EARLY_MODELS: [&str; 14] = [
    "8513", "8541", "8697", "8709", // 1st
    "8737", "8738", "8740", "8741", // 2nd
    "8946", "8948", "8976", "9244", "9245", "9460", // 3rd
];

fn is_early_model(model: &str) -> bool {
    // the letter before the number says how it was sold ("M9460LL")
    model
        .get(1..5)
        .is_some_and(|number| EARLY_MODELS.contains(&number))
}

/// An iPod from before the click wheel. Its software checks no signature on
/// the iTunesDB, and shows no pictures.
pub fn is_early(root: &Path) -> bool {
    detect_model(root).is_some_and(|m| is_early_model(&m))
}

/// RepriseOS keeps its firmware, extensions and data in `Reprise/` at the iPod root.
pub fn has_repriseos(root: &Path) -> bool {
    std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.file_name().eq_ignore_ascii_case("Reprise") && e.path().is_dir())
        })
        .unwrap_or(false)
}

/// What `.rockbox/rockbox-info.txt` says of the Rockbox build on the iPod.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RockboxInfo {
    /// `Distribution:` (first non-empty one): "RockWheel" since RockWheel 3.0;
    /// empty for plain Rockbox.
    pub distribution: String,
    pub version: String,
    /// `ipodvideo`, `ipodcolor`, `ipod6g`, …
    pub target: String,
    /// `Features:`, colon-separated (`albumart:…:covers_inbox`).
    pub features: String,
}

impl RockboxInfo {
    pub fn parse(text: &str) -> Self {
        let mut info = RockboxInfo::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim().to_string();
            let slot = match key.trim().to_ascii_lowercase().as_str() {
                "distribution" => &mut info.distribution,
                "version" => &mut info.version,
                "target" => &mut info.target,
                "features" => &mut info.features,
                _ => continue,
            };
            if slot.is_empty() {
                *slot = value;
            }
        }
        info
    }
    pub fn is_rockwheel(&self) -> bool {
        self.distribution.eq_ignore_ascii_case("rockwheel")
    }
}

/// The Rockbox build installed on the iPod, if any (`.rockbox/rockbox-info.txt`).
pub fn rockbox_info(root: &Path) -> Option<RockboxInfo> {
    let dir = crate::storage::volume::child_named(root, ".rockbox")?;
    std::fs::read_to_string(dir.join("rockbox-info.txt"))
        .ok()
        .map(|t| RockboxInfo::parse(&t))
}

/// RockWheel's own files, for a build older than 3.0 whose rockbox-info.txt
/// has no `Distribution:` line (named in RockWheel's install.sh).
fn has_rockwheel_state(root: &Path) -> bool {
    let Some(dir) = crate::storage::volume::child_named(root, ".rockbox") else {
        return false;
    };
    ["itunesdb_ids.dat", "health.log"]
        .iter()
        .any(|n| dir.join(n).is_file())
        || dir.join("wps/iClassic-Square/About Backdrop.bmp").is_file()
}

/// The iPod's firmware from its files, newest first: RockWheel, RepriseOS
/// (its `Reprise/` folder), Rockbox (`.rockbox/`), else Apple's.
pub fn detect_firmware_uncached(root: &Path) -> crate::ipod::Firmware {
    use crate::ipod::Firmware;
    let info = rockbox_info(root);
    if info.as_ref().is_some_and(RockboxInfo::is_rockwheel)
        || (info.as_ref().is_some_and(|i| i.distribution.is_empty()) && has_rockwheel_state(root))
    {
        Firmware::RockWheel
    } else if has_repriseos(root) {
        Firmware::RepriseOs
    } else if info.is_some()
        || crate::storage::volume::child_named(root, ".rockbox").is_some_and(|d| d.is_dir())
    {
        Firmware::Rockbox
    } else {
        Firmware::Stock
    }
}

/// `detect_firmware_uncached`, remembered for a few seconds per volume: the
/// music path is asked for many times during one sync.
pub fn detect_firmware(root: &Path) -> crate::ipod::Firmware {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static SEEN: OnceLock<Mutex<HashMap<std::path::PathBuf, (crate::ipod::Firmware, Instant)>>> =
        OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some((fw, at)) = seen.lock().ok().and_then(|m| m.get(root).copied()) {
        if at.elapsed() < Duration::from_secs(5) {
            return fw;
        }
    }
    let fw = detect_firmware_uncached(root);
    if let Ok(mut m) = seen.lock() {
        m.insert(root.to_path_buf(), (fw, Instant::now()));
    }
    fw
}

/// The iPod's FireWire GUID (16 hex digits), or None.
pub fn detect_guid(root: &Path) -> Option<String> {
    if let Some(g) = read_sysinfo(root).iter().find_map(|t| guid_from_sysinfo(t)) {
        return Some(g);
    }
    usb_serial()
}

/// An iPod's USB serial number is its FireWire GUID. Only trusted when exactly
/// one iPod is plugged in.
fn usb_serial() -> Option<String> {
    let mut found = usb_serials();
    found.sort();
    found.dedup();
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn usb_serials() -> Vec<String> {
    // ioreg works on every macOS version; system_profiler's USB section was renamed.
    let ioreg = std::process::Command::new("ioreg")
        .args(["-p", "IOUSB", "-l", "-w0"])
        .output()
        .map(|o| serials_from_ioreg(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    if !ioreg.is_empty() {
        return ioreg;
    }
    let Ok(out) = std::process::Command::new("system_profiler")
        .args(["SPUSBDataType", "-json"])
        .output()
    else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    fn walk(v: &serde_json::Value, found: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(map) => {
                let name = map.get("_name").and_then(|n| n.as_str()).unwrap_or("");
                if name.to_ascii_lowercase().contains("ipod") {
                    if let Some(s) = map.get("serial_num").and_then(|s| s.as_str()) {
                        let s = s.trim();
                        if is_guid(s) {
                            found.push(s.to_ascii_uppercase());
                        }
                    }
                }
                map.values().for_each(|c| walk(c, found));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|c| walk(c, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(&json, &mut found);
    found
}

/// Linux: /sys/bus/usb/devices/*/{product,serial}.
#[cfg(target_os = "linux")]
fn usb_serials() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let dir = e.path();
            let product = std::fs::read_to_string(dir.join("product")).ok()?;
            let serial = std::fs::read_to_string(dir.join("serial")).ok()?;
            let serial = serial.trim();
            (product.to_ascii_lowercase().contains("ipod") && is_guid(serial))
                .then(|| serial.to_ascii_uppercase())
        })
        .collect()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn usb_serials() -> Vec<String> {
    Vec::new()
}

/// Serial numbers of the iPods in `ioreg -p IOUSB -l` output: each device starts
/// with a `+-o Name@location` line, followed by its properties.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn serials_from_ioreg(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut in_ipod = false;
    let mut product_is_ipod = false;
    let mut serial: Option<String> = None;
    let mut flush = |is_ipod: bool, serial: &mut Option<String>| {
        if let Some(s) = serial.take() {
            if is_ipod && is_guid(&s) {
                found.push(s.to_ascii_uppercase());
            }
        }
    };
    for line in text.lines() {
        if let Some(pos) = line.find("+-o ") {
            flush(in_ipod || product_is_ipod, &mut serial);
            let name = &line[pos + 4..];
            in_ipod = name.to_ascii_lowercase().starts_with("ipod");
            product_is_ipod = false;
            continue;
        }
        let quoted = |key: &str| -> Option<String> {
            let rest = line.split_once(&format!("\"{key}\" = \""))?.1;
            Some(rest.split('"').next()?.trim().to_string())
        };
        if let Some(p) = quoted("USB Product Name") {
            product_is_ipod = p.to_ascii_lowercase().contains("ipod");
        }
        if let Some(s) = quoted("USB Serial Number").or_else(|| quoted("kUSBSerialNumberString")) {
            serial = Some(s);
        }
    }
    flush(in_ipod || product_is_ipod, &mut serial);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioreg_serials() {
        let text = r#"+-o Root  <class IORegistryEntry>
  +-o AppleT8112USBXHCI@00000000  <class AppleT8112USBXHCI>
  | +-o iPod@00100000  <class IOUSBHostDevice, id 0x100008fa3>
  |   {
  |     "USB Product Name" = "iPod"
  |     "kUSBSerialNumberString" = "000A270021037278"
  |     "USB Serial Number" = "000A270021037278"
  |   }
  | +-o USB Keyboard@00200000  <class IOUSBHostDevice>
  |   {
  |     "USB Product Name" = "USB Keyboard"
  |     "USB Serial Number" = "0123456789ABCDEF"
  |   }
"#;
        assert_eq!(serials_from_ioreg(text), ["000A270021037278"]);
        assert!(serials_from_ioreg(
            "+-o Keyboard@1\n  \"USB Serial Number\" = \"0123456789ABCDEF\"\n"
        )
        .is_empty());
    }

    #[test]
    fn sysinfo_plain() {
        let t = "BoardHwName: iPod Q98\nFirewireGuid: 0x000a27001234abcd\nModelNumStr: xA623\n";
        assert_eq!(guid_from_sysinfo(t).as_deref(), Some("000A27001234ABCD"));
        assert_eq!(model_from_sysinfo(t).as_deref(), Some("xA623"));
    }

    #[test]
    fn sysinfo_extended_plist() {
        let t = "<dict>\n\t<key>FireWireGUID</key>\n\t<string>000A27001234ABCD</string>\n</dict>";
        assert_eq!(guid_from_sysinfo(t).as_deref(), Some("000A27001234ABCD"));
    }

    #[test]
    fn firmware_from_files() {
        use crate::ipod::Firmware;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("iPod_Control/Music")).unwrap();
        assert_eq!(detect_firmware_uncached(root), Firmware::Stock);
        std::fs::create_dir_all(root.join("Reprise")).unwrap();
        assert_eq!(detect_firmware_uncached(root), Firmware::RepriseOs);
        std::fs::create_dir_all(root.join(".rockbox")).unwrap();
        std::fs::write(
            root.join(".rockbox/rockbox-info.txt"),
            "Target: ipod6g\nVersion: 4.0\n",
        )
        .unwrap();
        assert_eq!(
            detect_firmware_uncached(root),
            Firmware::RepriseOs,
            "Reprise's Apple side wins over plain Rockbox"
        );
        std::fs::remove_dir_all(root.join("Reprise")).unwrap();
        assert_eq!(detect_firmware_uncached(root), Firmware::Rockbox);
        std::fs::write(
            root.join(".rockbox/rockbox-info.txt"),
            "Target: ipodvideo\nVersion: 3.0.0\nDistribution: RockWheel\nDistribution: other\n",
        )
        .unwrap();
        assert_eq!(detect_firmware_uncached(root), Firmware::RockWheel);
        let info = rockbox_info(root).unwrap();
        assert_eq!(
            (info.version.as_str(), info.target.as_str()),
            ("3.0.0", "ipodvideo")
        );
        // pre-3.0 RockWheel: no Distribution line, but its health log
        std::fs::write(
            root.join(".rockbox/rockbox-info.txt"),
            "Target: ipodvideo\n",
        )
        .unwrap();
        std::fs::write(root.join(".rockbox/health.log"), "").unwrap();
        assert_eq!(detect_firmware_uncached(root), Firmware::RockWheel);
    }

    #[test]
    fn early_models() {
        for m in ["M9460", "M9460LL/A", "P8513", "M8741"] {
            assert!(is_early_model(m), "{m}");
        }
        // 4th generation, mini, 5th generation, classic
        for m in [
            "M9282", "M9160", "MA002", "xA623", "MB029", "9460", "", "é9460",
        ] {
            assert!(!is_early_model(m), "{m}");
        }
    }

    #[test]
    fn missing_or_short_guid() {
        assert_eq!(guid_from_sysinfo("FirewireGuid: 0x1234\n"), None);
        assert_eq!(guid_from_sysinfo(""), None);
    }
}
