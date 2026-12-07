//! Recognise a mounted iPod and read its FireWire GUID and model.
//!
//! GUID lookup follows morgenman/RepriseOS-Sync-Tool `ipodsync/sync.py`
//! (`detect_guid`) @ 477c54f (GPL-3.0), with the plist form of SysInfoExtended
//! and a macOS USB-serial fallback added.

use std::path::Path;

pub const CONTROL_DIR: &str = "iPod_Control";
pub const ITUNES_DIR: &str = "iPod_Control/iTunes";

/// A volume root that holds an Apple iPod database folder.
pub fn is_ipod_root(root: &Path) -> bool {
    root.join(CONTROL_DIR).is_dir()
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
    read_sysinfo(root).iter().find_map(|t| model_from_sysinfo(t))
}

/// The iPod's FireWire GUID (16 hex digits), or None.
pub fn detect_guid(root: &Path) -> Option<String> {
    if let Some(g) = read_sysinfo(root).iter().find_map(|t| guid_from_sysinfo(t)) {
        return Some(g);
    }
    usb_serial()
}

/// An iPod's USB serial number is its FireWire GUID.
#[cfg(target_os = "macos")]
fn usb_serial() -> Option<String> {
    let out = std::process::Command::new("system_profiler")
        .args(["SPUSBDataType", "-json"])
        .output()
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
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
    // Only trust the answer when exactly one iPod is plugged in.
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn usb_serial() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn missing_or_short_guid() {
        assert_eq!(guid_from_sysinfo("FirewireGuid: 0x1234\n"), None);
        assert_eq!(guid_from_sysinfo(""), None);
    }
}
