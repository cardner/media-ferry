//! What the system says of a mounted volume: its root, its name and its
//! serial number. Which player is on it is for `walkman` to tell.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha1::{Digest, Sha1};

use crate::storage;

pub(crate) const DRIVE_REMOVABLE: u32 = 2;

/// Built in, or an external hard disk or SSD: no SD card.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const DRIVE_FIXED: u32 = 3;

pub fn volume_root(music_path: &str) -> String {
    if storage::scheme(music_path) == storage::Scheme::MusicOs {
        // what is above the music folder cannot be reached
        return music_path.trim_end_matches('/').to_string();
    }
    if music_path.starts_with("adb://") || music_path.starts_with("mtp://") {
        let folded = music_path.replace('\\', "/");
        let folded = folded.trim_end_matches('/');
        if folded
            .rsplit('/')
            .next()
            .unwrap_or("")
            .eq_ignore_ascii_case("music")
        {
            return storage::parent(folded);
        }
        return folded.to_string();
    }
    let path = Path::new(music_path.trim_end_matches(['/', '\\']));
    if let Some(root) = ipod_music_volume(path) {
        return root.to_string_lossy().into_owned();
    }
    path.parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| drive_root_of(music_path))
}

/// `.../iPod_Control/Music` -> the volume root above it.
pub(crate) fn ipod_music_volume(music_path: &Path) -> Option<&Path> {
    let leaf = music_path.file_name()?.to_str()?;
    let parent = music_path.parent()?;
    let control = parent.file_name()?.to_str()?;
    (leaf.eq_ignore_ascii_case("music") && control.eq_ignore_ascii_case("ipod_control"))
        .then(|| parent.parent())
        .flatten()
}

/// Child of `dir` named `name`, ignoring case, in its on-disk spelling.
pub fn child_named(dir: &Path, name: &str) -> Option<PathBuf> {
    // read the directory even when `dir/name` exists: a case-insensitive
    // filesystem answers for any spelling
    fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let leaf = e.file_name();
        (leaf.to_str()?.eq_ignore_ascii_case(name) && e.path().is_dir()).then(|| e.path())
    })
}

pub fn drive_root_of(path: &str) -> String {
    if path.is_empty() || path.starts_with("adb://") || path.starts_with("mtp://") {
        return path.to_string();
    }
    #[cfg(windows)]
    {
        let p = PathBuf::from(path);
        p.components()
            .next()
            .map(|c| {
                let mut s = c.as_os_str().to_string_lossy().into_owned();
                if !s.ends_with('\\') {
                    s.push('\\');
                }
                s
            })
            .unwrap_or_else(|| path.to_string())
    }
    #[cfg(not(windows))]
    {
        let mut current = PathBuf::from(path);
        if current.is_file() {
            current = current.parent().unwrap_or(&current).to_path_buf();
        }
        let Ok(meta) = fs::metadata(&current) else {
            return path.to_string();
        };
        use std::os::unix::fs::MetadataExt;
        let dev = meta.dev();
        loop {
            let Some(parent) = current.parent() else {
                break;
            };
            let Ok(pm) = fs::metadata(parent) else { break };
            if pm.dev() != dev {
                break;
            }
            current = parent.to_path_buf();
        }
        current.to_string_lossy().into_owned()
    }
}

pub fn volume_label_for(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    get_volume_label(&drive_root_of(path))
}

pub fn get_volume_label(drive_root: &str) -> String {
    if drive_root.is_empty() || drive_root.starts_with("adb://") || drive_root.starts_with("mtp://")
    {
        return String::new();
    }
    let (label, _) = volume_information(drive_root);
    if !label.is_empty() {
        return label;
    }
    if cfg!(not(windows)) {
        return Path::new(&drive_root_of(drive_root))
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    String::new()
}

fn volume_information(root: &str) -> (String, u32) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
        if root.is_empty() {
            return (String::new(), 0);
        }
        let wide: Vec<u16> = std::ffi::OsStr::new(root)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut label = [0u16; 261];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut flags = 0u32;
        let mut fs = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                wide.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                &mut serial,
                &mut max_comp,
                &mut flags,
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if ok == 0 {
            return (String::new(), 0);
        }
        let len = label.iter().position(|&c| c == 0).unwrap_or(label.len());
        (
            String::from_utf16_lossy(&label[..len]).trim().to_string(),
            serial,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        (String::new(), 0)
    }
}

pub fn get_volume_serial(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    if matches!(
        storage::scheme(path),
        storage::Scheme::Zune | storage::Scheme::MusicOs
    ) {
        return storage::serial(path);
    }
    if let Some(marker) = serial_marker(path) {
        return marker;
    }
    if let Some(rest) = path.strip_prefix("adb://") {
        let id = rest.split('/').next().unwrap_or("");
        return format!("adb-{id}");
    }
    if let Some(rest) = path.strip_prefix("mtp://") {
        let id = rest.split('/').next().unwrap_or("");
        return format!("mtp-{id}");
    }
    let root = drive_root_of(path);
    let (_, serial) = volume_information(&root);
    if serial != 0 {
        return format!("{serial:08x}");
    }
    let disk = DiskInfo::of(&root);
    if let Some(serial) = fat_boot_serial(&disk.node) {
        return serial;
    }
    if !disk.uuid.is_empty() {
        return disk.uuid;
    }
    source_serial(path)
}

pub fn source_serial(path: &str) -> String {
    let folded = storage::fold_path(
        &std::fs::canonicalize(path)
            .unwrap_or_else(|_| PathBuf::from(path))
            .to_string_lossy(),
    );
    let mut hasher = Sha1::new();
    hasher.update(folded.as_bytes());
    hex::encode(&hasher.finalize()[..8])
}

/// Tests drop `.sony-sync-serial` in a volume so two temp dirs can be distinct serials
/// even when they share a Windows drive letter.
fn serial_marker(path: &str) -> Option<String> {
    let mut current = PathBuf::from(path);
    for _ in 0..8 {
        let marker = current.join(".sony-sync-serial");
        if let Ok(text) = fs::read_to_string(&marker) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if !current.pop() {
            break;
        }
    }
    None
}

/// Write `.sony-sync-serial` only for a real FAT id, and only when the file
/// is absent. A diskutil UUID or `adb-` / `mtp-` id is never written.
/// Asked of a [`storage::target::Target`].
pub(super) fn ensure_fat_serial_marker(music_path: &str) {
    if music_path.is_empty() || storage::is_remote(music_path) {
        return;
    }
    if serial_marker(music_path).is_some() {
        return;
    }
    let root = drive_root_of(music_path);
    if !is_removable_volume(&root) || storage::is_network_fs(&root) {
        return;
    }
    let serial = get_volume_serial(music_path);
    let _ = write_fat_serial_marker(&root, &serial);
}

fn write_fat_serial_marker(root: &str, serial: &str) -> bool {
    if root.is_empty() || !is_fat_serial(serial) {
        return false;
    }
    if serial_marker(root).is_some() {
        return false;
    }
    let path = Path::new(root).join(".sony-sync-serial");
    if path.exists() {
        return false;
    }
    fs::write(&path, serial).is_ok()
}

fn is_removable_volume(root: &str) -> bool {
    if root.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let wide: Vec<u16> = std::ffi::OsStr::new(root)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
        drive_type == DRIVE_REMOVABLE
    }
    #[cfg(not(windows))]
    {
        Path::new(root)
            .parent()
            .is_some_and(|parent| parent == Path::new("/Volumes"))
    }
}

pub fn is_fat_serial(serial: &str) -> bool {
    serial.len() == 8
        && serial
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// 32-bit volume serial from a FAT12/16/32 or exFAT boot sector, matching
/// Windows `GetVolumeInformation`.
pub fn boot_serial_from_sector(sector: &[u8]) -> Option<u32> {
    if sector.len() < 512 {
        return None;
    }
    if &sector[3..11] == b"EXFAT   " {
        return Some(u32::from_le_bytes(sector[100..104].try_into().ok()?));
    }
    if &sector[82..90] == b"FAT32   " {
        return Some(u32::from_le_bytes(sector[67..71].try_into().ok()?));
    }
    let fat16 = &sector[54..62];
    if fat16 == b"FAT12   " || fat16 == b"FAT16   " || fat16 == b"FAT     " {
        return Some(u32::from_le_bytes(sector[39..43].try_into().ok()?));
    }
    None
}

/// What `diskutil info` says of a volume. Empty for a share, for a folder that
/// is no volume, and on Windows and Linux. Asking takes about 90 ms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiskInfo {
    /// `/dev/disk5s1`
    node: String,
    uuid: String,
    /// Whether the medium comes out of its drive.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) removable: bool,
}

thread_local! {
    /// What this thread asked since its `OneLook` began.
    static ASKED: RefCell<Option<HashMap<String, DiskInfo>>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Test seam: how often this thread wanted to know about a volume, each of
    /// which can mean starting `diskutil`.
    pub static DISK_QUESTIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While it is kept, this thread asks about each volume only once. For one look
/// at the volumes, no longer: another player can be plugged in under the same
/// name, and would be taken for the first.
pub struct OneLook {
    /// Begun inside another look, which goes on after this one.
    inner: bool,
}

impl OneLook {
    pub fn start() -> Self {
        let inner = ASKED.with_borrow(Option::is_some);
        if !inner {
            ASKED.set(Some(HashMap::new()));
        }
        Self { inner }
    }
}

impl Drop for OneLook {
    fn drop(&mut self) {
        if !self.inner {
            ASKED.set(None);
        }
    }
}

impl DiskInfo {
    pub(crate) fn of(root: &str) -> Self {
        #[cfg(test)]
        DISK_QUESTIONS.set(DISK_QUESTIONS.get() + 1);
        // a player that was unplugged, or a folder it does not have
        let gone = || matches!(Path::new(root).try_exists(), Ok(false));
        if !cfg!(target_os = "macos") || root.is_empty() || gone() {
            return Self::default();
        }
        Self::once(root, || {
            Command::new("diskutil")
                .args(["info", root])
                .output()
                .map(|out| Self::parse(&String::from_utf8_lossy(&out.stdout)))
                .unwrap_or_default()
        })
    }

    fn once(root: &str, ask: impl FnOnce() -> Self) -> Self {
        let known = ASKED.with_borrow(|asked| asked.as_ref()?.get(root).cloned());
        known.unwrap_or_else(|| {
            let info = ask();
            ASKED.with_borrow_mut(|asked| {
                // no answer may be a passing trouble: ask again
                if let Some(asked) = asked.as_mut().filter(|_| info != Self::default()) {
                    asked.insert(root.to_string(), info.clone());
                }
            });
            info
        })
    }

    fn parse(text: &str) -> Self {
        let value = |name: &str| {
            text.lines()
                .find_map(|l| l.trim().strip_prefix(name))
                .map_or("", str::trim)
        };
        let protocol = value("Protocol:");
        let node = value("Device Node:");
        Self {
            node: match node.starts_with("/dev/") {
                true => node.to_string(),
                false => String::new(),
            },
            uuid: value("Volume UUID:").to_string(),
            // a disk image says it is removable too
            removable: protocol == "Secure Digital"
                || (protocol != "Disk Image"
                    && ["Removable", "Yes"].contains(&value("Removable Media:"))),
        }
    }
}

/// The serial in the boot sector of the FAT volume on `node`.
fn fat_boot_serial(node: &str) -> Option<String> {
    use std::io::Read;
    if node.is_empty() {
        return None;
    }
    let raw = node.replacen("/dev/disk", "/dev/rdisk", 1);
    let mut file = fs::File::open(raw).or_else(|_| fs::File::open(node)).ok()?;
    let mut sector = [0u8; 512];
    file.read_exact(&mut sector).ok()?;
    boot_serial_from_sector(&sector).map(|serial| format!("{serial:08x}"))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_that_comes_out_is_told_from_disks_and_images() {
        let info = |protocol: &str, media: &str| {
            format!("   Volume Name:   X\n   Protocol:                  {protocol}\n   Removable Media:           {media}\n")
        };
        let removable = |text: &str| DiskInfo::parse(text).removable;
        assert!(removable(&info("Secure Digital", "Removable")));
        assert!(removable(&info("USB", "Removable")));
        assert!(!removable(&info("USB", "Fixed")));
        assert!(!removable(&info("Disk Image", "Removable")));
        assert_eq!(
            DiskInfo::parse("Could not find disk: /Volumes/Music"),
            DiskInfo::default()
        );
    }

    #[test]
    fn one_answer_names_the_disk_and_the_volume() {
        let info = DiskInfo::parse(
            "   Device Identifier:         disk5s1\n   \
             Device Node:               /dev/disk5s1\n   \
             Part of Whole:             disk5\n\n   \
             Protocol:                  USB\n   \
             Volume UUID:               5CBC4CDF-CFE6-4B1A-9F4A-232CEB0F9061\n   \
             Disk / Partition UUID:     DA392026-752B-43A6-8450-0611E20CB882\n\n   \
             Removable Media:           Removable\n",
        );
        assert_eq!(info.node, "/dev/disk5s1");
        assert_eq!(info.uuid, "5CBC4CDF-CFE6-4B1A-9F4A-232CEB0F9061");
        assert!(info.removable);
    }

    #[test]
    fn a_volume_is_asked_about_once_in_a_look_and_anew_in_the_next() {
        let asked = std::cell::Cell::new(0);
        let ask = |root: &str| {
            DiskInfo::once(root, || {
                asked.set(asked.get() + 1);
                DiskInfo {
                    uuid: format!("{root} {}", asked.get()),
                    ..DiskInfo::default()
                }
            })
            .uuid
        };
        {
            let _look = OneLook::start();
            assert_eq!(ask("/Volumes/A"), "/Volumes/A 1");
            assert_eq!(ask("/Volumes/B"), "/Volumes/B 2");
            // a look inside this one does not end it
            drop(OneLook::start());
            assert_eq!(ask("/Volumes/A"), "/Volumes/A 1");
        }
        // another player may be there by now
        assert_eq!(ask("/Volumes/A"), "/Volumes/A 3");
        assert_eq!(ask("/Volumes/A"), "/Volumes/A 4");
        let _look = OneLook::start();
        assert_eq!(ask("/Volumes/A"), "/Volumes/A 5");
    }

    #[test]
    fn fat_boot_sector_serial_matches_windows_layout() {
        let mut fat32 = vec![0u8; 512];
        fat32[82..90].copy_from_slice(b"FAT32   ");
        fat32[67..71].copy_from_slice(&0x78881bfau32.to_le_bytes());
        assert_eq!(boot_serial_from_sector(&fat32), Some(0x78881bfa));
        let mut exfat = vec![0u8; 512];
        exfat[3..11].copy_from_slice(b"EXFAT   ");
        exfat[100..104].copy_from_slice(&0xf85cdf3bu32.to_le_bytes());
        assert_eq!(boot_serial_from_sector(&exfat), Some(0xf85cdf3b));
    }

    #[test]
    fn marker_writes_only_a_lowercase_fat_serial() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_string_lossy().into_owned();
        assert!(!write_fat_serial_marker(&root, "adb-001045c585006296"));
        assert!(!write_fat_serial_marker(
            &root,
            "DAF707E5-0000-0000-0000-000000000000"
        ));
        assert!(!tmp.path().join(".sony-sync-serial").exists());
        assert!(write_fat_serial_marker(&root, "78881bfa"));
        assert_eq!(
            fs::read_to_string(tmp.path().join(".sony-sync-serial")).unwrap(),
            "78881bfa"
        );
        assert!(!write_fat_serial_marker(&root, "f85cdf3b"));
        assert_eq!(get_volume_serial(&root), "78881bfa");
        assert_eq!(
            get_volume_serial("adb://001045c585006296/sdcard/Music"),
            "adb-001045c585006296"
        );
        assert_eq!(
            get_volume_serial("mtp://WALKMAN/Internal shared storage/Music"),
            "mtp-WALKMAN"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_volume_serial_stays_eight_hex_without_a_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let serial = get_volume_serial(&tmp.path().to_string_lossy());
        assert!(is_fat_serial(&serial), "{serial}");
    }
}
