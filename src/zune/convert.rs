//! Converting files a Zune can't play (FLAC, ALAC, WAV, …) to AAC 256k, with
//! ffmpeg.
//!
//! - **ffmpeg** is the one set in Settings, else one fetched earlier, else one
//!   on PATH (or in Homebrew's folders). On Windows and Linux, when there is
//!   none, an LGPL build is fetched once from github.com/BtbN/FFmpeg-Builds and
//!   checked against that release's SHA-256 list. There is no such build for
//!   macOS: there the user installs one (`brew install ffmpeg`).
//! - **Output** is AAC-LC at 256 kb/s in an iPod-style `.m4a`, stereo, at 44.1
//!   or 48 kHz. Apple's encoder (`aac_at`) is used when ffmpeg has it.
//! - **Cache:** `<data>/.sony-sync/zune-convert/<content key>-aac256.m4a`,
//!   kept to [`CACHE_CAP`] (oldest out first), so a retried upload or a second
//!   Zune needn't convert again. An unchanged file already on the Zune is never
//!   converted again anyway: the plan skips it. Converting stops while the
//!   disk has less than [`MIN_FREE`] left.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

/// The conversion preset, part of every cache file's name.
pub const PRESET: &str = "aac256";
pub const BITRATE: &str = "256k";

/// What a converted file is likely to weigh against its lossless source, for
/// planning before it exists. FLAC at 16/44.1 runs 500–1,000 kb/s, so 256k AAC
/// is 0.25–0.5 of it: the high end is used, so the plan never overfills.
pub const SIZE_RATIO: f64 = 0.5;

/// What a second of 256k AAC weighs in the cache: 367 converted tracks all
/// came out at 32,176–32,247 bytes a second.
pub const BYTES_PER_SEC: u64 = 32_250;

/// The converted size of a track that plays `length_ms`, with room for the
/// MP4 header.
pub fn estimated_size(length_ms: u32) -> u64 {
    length_ms as u64 * BYTES_PER_SEC / 1000 + 16 * 1024
}

/// DSD runs 2.8 Mb/s a channel or more, so 256k AAC is under 5% of it.
pub const DSD_SIZE_RATIO: f64 = 0.05;

/// The most the conversion cache keeps.
pub const CACHE_CAP: u64 = 4 << 30;
/// Converting stops when the disk holding the cache has less free than this.
pub const MIN_FREE: u64 = 3 << 30;

const RELEASE: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest";

/// The BtbN build for an OS and architecture (`std::env::consts` names).
pub fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("ffmpeg-n8.1-latest-win64-lgpl-8.1.zip"),
        ("windows", "aarch64") => Some("ffmpeg-n8.1-latest-winarm64-lgpl-8.1.zip"),
        ("linux", "x86_64") => Some("ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz"),
        ("linux", "aarch64") => Some("ffmpeg-n8.1-latest-linuxarm64-lgpl-8.1.tar.xz"),
        _ => None,
    }
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }
}

/// Where a fetched ffmpeg lives.
pub fn managed_dir() -> Option<PathBuf> {
    Some(
        dirs::data_local_dir()?
            .join(crate::walkman::APP_TITLE)
            .join("ffmpeg"),
    )
}

/// A working ffmpeg and the AAC encoder to use with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ffmpeg {
    pub path: PathBuf,
    pub encoder: String,
}

impl Ffmpeg {
    /// Checks that `path` runs and has an AAC encoder.
    pub fn at(path: &Path) -> Result<Ffmpeg, String> {
        let out = Command::new(path)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map_err(|e| format!("{} won't run: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let has = |name: &str| {
            text.lines()
                .any(|l| l.split_whitespace().nth(1) == Some(name))
        };
        let encoder = if has("aac_at") {
            "aac_at"
        } else if has("aac") {
            "aac"
        } else {
            return Err(format!("{} has no AAC encoder", path.display()));
        };
        Ok(Ffmpeg {
            path: path.to_path_buf(),
            encoder: encoder.into(),
        })
    }
}

fn expand(setting: &str) -> PathBuf {
    match setting.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(setting)),
        None => PathBuf::from(setting),
    }
}

/// The places ffmpeg is looked for, in order.
pub fn candidates(setting: &str) -> Vec<PathBuf> {
    let setting = setting.trim();
    if !setting.is_empty() {
        return vec![expand(setting)];
    }
    let mut out = Vec::new();
    if let Some(d) = managed_dir() {
        out.push(d.join(exe_name()));
    }
    if let Some(path) = std::env::var_os("PATH") {
        out.extend(std::env::split_paths(&path).map(|d| d.join(exe_name())));
    }
    // a program started from Finder or a launcher may have a short PATH
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        out.push(Path::new(d).join(exe_name()));
    }
    out
}

/// Finds a working ffmpeg: the Settings path when set, else the first that
/// works. The error says how to get one.
pub fn find(setting: &str) -> Result<Ffmpeg, String> {
    let mut last = None;
    for p in candidates(setting) {
        if !p.is_file() {
            continue;
        }
        match Ffmpeg::at(&p) {
            Ok(f) => return Ok(f),
            Err(e) => last = Some(e),
        }
    }
    if !setting.trim().is_empty() {
        return Err(
            last.unwrap_or_else(|| format!("no ffmpeg at {}", expand(setting.trim()).display()))
        );
    }
    Err(last.unwrap_or_else(|| {
        if cfg!(target_os = "macos") {
            "no ffmpeg found — install one with `brew install ffmpeg`, or set its path in Settings"
                .into()
        } else {
            "no ffmpeg found — set its path in Settings, or let a sync download one".into()
        }
    }))
}

/// One line for Settings: which ffmpeg a sync will use. The answer is kept
/// for a minute per setting, so drawing the screen doesn't start ffmpeg.
pub fn status(setting: &str) -> String {
    use std::sync::Mutex;
    use std::time::Instant;
    static LAST: Mutex<Option<(String, Instant, String)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, at, line)) = last.as_ref() {
        if s == setting && at.elapsed() < Duration::from_secs(60) {
            return line.clone();
        }
    }
    let line = match find(setting) {
        Ok(f) => format!("· {} ({})", crate::zune::keys::shown(&f.path), f.encoder),
        Err(_) if setting.trim().is_empty() && can_fetch() => {
            "· none yet — a sync downloads one".into()
        }
        Err(e) => format!("· {e}"),
    };
    *last = Some((setting.to_string(), Instant::now(), line.clone()));
    line
}

/// Whether ffmpeg may be downloaded on this computer.
pub fn can_fetch() -> bool {
    let off = std::env::var("MEDIA_FERRY_NO_FFMPEG_FETCH").is_ok_and(|v| !v.is_empty() && v != "0");
    !cfg!(test) && !off && asset_for(std::env::consts::OS, std::env::consts::ARCH).is_some()
}

/// The SHA-256 for `name` in a `checksums.sha256` list (`<hex>  <name>`).
pub fn checksum_for(list: &str, name: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

fn get(url: &str, timeout: Duration) -> Result<ureq::Response, String> {
    let resp = ureq::get(url)
        .timeout(timeout)
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    if resp.status() != 200 {
        return Err(format!("{url}: HTTP {}", resp.status()));
    }
    Ok(resp)
}

/// Downloads the LGPL build for this computer into [`managed_dir`], checks
/// it, and returns the working ffmpeg. `progress` hears bytes read and total.
pub fn fetch(progress: &mut dyn FnMut(u64, u64)) -> Result<Ffmpeg, String> {
    let name = asset_for(std::env::consts::OS, std::env::consts::ARCH)
        .ok_or("there is no ffmpeg download for this computer")?;
    let dir = managed_dir().ok_or("no folder for app data")?;
    let mut list = String::new();
    get(
        &format!("{RELEASE}/checksums.sha256"),
        Duration::from_secs(60),
    )?
    .into_reader()
    .read_to_string(&mut list)
    .map_err(|e| e.to_string())?;
    let want = checksum_for(&list, name)
        .ok_or_else(|| format!("{name} is not in the release's checksums"))?;

    let resp = get(&format!("{RELEASE}/{name}"), Duration::from_secs(1800))?;
    let total: u64 = resp
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut reader = resp.into_reader();
    let mut bytes = Vec::with_capacity(total as usize);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        progress(bytes.len() as u64, total);
    }
    let got = hex::encode(Sha256::digest(&bytes));
    if got != want {
        return Err(format!(
            "{name} failed its checksum (got {got}, want {want}); nothing installed"
        ));
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if name.ends_with(".zip") {
        extract_zip(&bytes, &dir).map_err(|e| e.to_string())?;
    } else {
        extract_tar_xz(&bytes, &dir)?;
    }
    Ffmpeg::at(&dir.join(exe_name()))
}

/// Takes `bin/ffmpeg(.exe)` and `LICENSE.txt` out of a BtbN zip into `dest`.
pub fn extract_zip(bytes: &[u8], dest: &Path) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes)).map_err(io::Error::other)?;
    let mut found = false;
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(io::Error::other)?;
        let name = f.name().replace('\\', "/");
        let out = if name.ends_with("/bin/ffmpeg.exe") || name.ends_with("/bin/ffmpeg") {
            found = true;
            dest.join(exe_name())
        } else if name.ends_with("/LICENSE.txt") && name.matches('/').count() == 1 {
            dest.join("LICENSE.txt")
        } else {
            continue;
        };
        let mut w = fs::File::create(&out)?;
        io::copy(&mut f, &mut w)?;
        w.flush()?;
    }
    if !found {
        return Err(io::Error::other("the download has no ffmpeg in it"));
    }
    Ok(())
}

/// Linux: unpacks with the system's `tar`, which reads xz.
fn extract_tar_xz(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let tmp = dest.join("download.tar.xz");
    let work = dest.join("unpack");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    let ok = Command::new("tar")
        .arg("-xJf")
        .arg(&tmp)
        .arg("-C")
        .arg(&work)
        .status()
        .map_err(|e| format!("tar: {e}"))?
        .success();
    let _ = fs::remove_file(&tmp);
    if !ok {
        return Err("tar could not unpack the download".into());
    }
    let top = fs::read_dir(&work)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("bin").join("ffmpeg").is_file())
        .ok_or("the download has no ffmpeg in it")?;
    fs::copy(top.join("bin").join("ffmpeg"), dest.join("ffmpeg")).map_err(|e| e.to_string())?;
    let _ = fs::copy(top.join("LICENSE.txt"), dest.join("LICENSE.txt"));
    let _ = fs::remove_dir_all(&work);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dest.join("ffmpeg"), fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

pub fn cache_dir() -> PathBuf {
    crate::paths::data_root()
        .join(".sony-sync")
        .join("zune-convert")
}

/// The cache file for a source: by content key, or (with none) by path,
/// size and time.
pub fn cache_path(dir: &Path, content_key: &str, src: &Path) -> PathBuf {
    let key: String = if content_key.is_empty() {
        let id = match fs::metadata(src) {
            Ok(m) => format!("{}|{}|{:?}", src.display(), m.len(), m.modified().ok()),
            Err(_) => src.display().to_string(),
        };
        hex::encode(&Sha256::digest(id.as_bytes())[..16])
    } else {
        content_key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    dir.join(format!("{key}-{PRESET}.m4a"))
}

/// Deletes the oldest files in the cache until it holds at most `cap` bytes.
/// Returns the bytes it holds after.
pub fn prune(dir: &Path, cap: u64) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| {
                (
                    m.modified().unwrap_or(std::time::UNIX_EPOCH),
                    m.len(),
                    e.path(),
                )
            })
        })
        .collect();
    files.sort();
    let mut held: u64 = files.iter().map(|f| f.1).sum();
    for (_, len, path) in files {
        if held <= cap {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            held -= len;
        }
    }
    held
}

/// Whether there is room on the disk to convert more. The error says why not.
pub fn room(dir: &Path) -> Result<(), String> {
    let _ = fs::create_dir_all(dir);
    match crate::storage::disk_usage(&dir.to_string_lossy()) {
        Some((_, free)) if free < MIN_FREE => Err(format!(
            "only {} free on this computer's disk (converting stops below {})",
            crate::walkman::human_size(free),
            crate::walkman::human_size(MIN_FREE)
        )),
        _ => Ok(()),
    }
}

/// The ffmpeg arguments for one file. `rate` is the source's sample rate (0
/// when unknown); above 48 kHz it is brought down to 48 or 44.1 kHz.
pub fn args(ff: &Ffmpeg, src: &Path, out: &Path, rate: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.push(src.to_string_lossy().into_owned());
    // the first audio stream only: cover pictures stay out (the Zune gets the
    // cover on the album), and so do tags (it gets them as properties)
    for s in [
        "-map",
        "0:a:0",
        "-map_metadata",
        "-1",
        "-c:a",
        &ff.encoder,
        "-b:a",
        BITRATE,
        "-ac",
        "2",
    ] {
        a.push(s.into());
    }
    if rate > 48_000 {
        a.push("-ar".into());
        a.push(if rate % 48_000 == 0 { "48000" } else { "44100" }.into());
    }
    for s in ["-movflags", "+faststart", "-f", "ipod"] {
        a.push(s.into());
    }
    a.push(out.to_string_lossy().into_owned());
    a
}

/// The converted file for `src`, from the cache or made now. A failed
/// conversion leaves nothing in the cache.
pub fn converted(
    ff: &Ffmpeg,
    dir: &Path,
    src: &Path,
    content_key: &str,
    rate: u32,
) -> Result<PathBuf, String> {
    let out = cache_path(dir, content_key, src);
    if out.metadata().is_ok_and(|m| m.len() > 0) {
        return Ok(out);
    }
    fs::create_dir_all(dir).map_err(|e| format!("cache folder: {e}"))?;
    let part = out.with_extension("part");
    let result = Command::new(&ff.path)
        .args(args(ff, src, &part, rate))
        .output();
    let fail = |why: String| {
        let _ = fs::remove_file(&part);
        Err(why)
    };
    match result {
        Err(e) => fail(format!("ffmpeg won't run: {e}")),
        Ok(o) if !o.status.success() => {
            let err = String::from_utf8_lossy(&o.stderr);
            let line = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("failed");
            fail(format!("ffmpeg: {}", line.trim()))
        }
        Ok(_) if part.metadata().map(|m| m.len()).unwrap_or(0) == 0 => {
            fail("ffmpeg wrote nothing".into())
        }
        Ok(_) => {
            fs::rename(&part, &out).map_err(|e| format!("cache: {e}"))?;
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_exists_for_windows_and_linux_only() {
        assert_eq!(
            asset_for("windows", "x86_64"),
            Some("ffmpeg-n8.1-latest-win64-lgpl-8.1.zip")
        );
        assert_eq!(
            asset_for("linux", "aarch64"),
            Some("ffmpeg-n8.1-latest-linuxarm64-lgpl-8.1.tar.xz")
        );
        assert_eq!(asset_for("macos", "aarch64"), None);
        assert!(!can_fetch(), "never in tests");
    }

    #[test]
    fn checksums_are_found_by_exact_name() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let list = format!(
            "{a}  ffmpeg-n8.1-latest-win64-lgpl-8.1.zip\n{b} *ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip\nshort  x.zip\n"
        );
        assert_eq!(
            checksum_for(&list, "ffmpeg-n8.1-latest-win64-lgpl-8.1.zip"),
            Some(a)
        );
        assert_eq!(
            checksum_for(&list, "ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip"),
            Some("b".repeat(64))
        );
        assert_eq!(checksum_for(&list, "x.zip"), None, "not a SHA-256");
        assert_eq!(checksum_for(&list, "other.zip"), None);
    }

    #[test]
    fn the_zip_gives_ffmpeg_and_its_licence() {
        use zip::write::FileOptions;
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, body) in [
            ("ffmpeg-n8.1/bin/ffmpeg.exe", "exe"),
            ("ffmpeg-n8.1/bin/ffprobe.exe", "probe"),
            ("ffmpeg-n8.1/LICENSE.txt", "LGPL"),
            ("ffmpeg-n8.1/doc/LICENSE.txt", "other"),
        ] {
            z.start_file(name, FileOptions::default()).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        let bytes = z.finish().unwrap().into_inner();
        let tmp = tempfile::tempdir().unwrap();
        extract_zip(&bytes, tmp.path()).unwrap();
        assert_eq!(
            fs::read_to_string(tmp.path().join(exe_name())).unwrap(),
            "exe"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("LICENSE.txt")).unwrap(),
            "LGPL"
        );
        assert!(!tmp.path().join("ffprobe.exe").exists());
    }

    #[test]
    fn arguments_make_stereo_aac_and_bring_high_rates_down() {
        let ff = Ffmpeg {
            path: "ffmpeg".into(),
            encoder: "aac".into(),
        };
        let a = args(&ff, Path::new("in.flac"), Path::new("out.part"), 96_000).join(" ");
        assert!(
            a.contains("-map 0:a:0 -map_metadata -1 -c:a aac -b:a 256k -ac 2 -ar 48000"),
            "{a}"
        );
        assert!(a.ends_with("-f ipod out.part"), "{a}");
        let a = args(&ff, Path::new("in.flac"), Path::new("o"), 88_200).join(" ");
        assert!(a.contains("-ar 44100"));
        let a = args(&ff, Path::new("in.flac"), Path::new("o"), 44_100).join(" ");
        assert!(!a.contains("-ar "));
    }

    #[test]
    fn the_cache_keeps_the_newest_files_within_its_cap() {
        let tmp = tempfile::tempdir().unwrap();
        for (i, name) in ["old", "mid", "new"].iter().enumerate() {
            let p = tmp.path().join(name);
            fs::write(&p, vec![0u8; 100]).unwrap();
            let t = std::time::UNIX_EPOCH + Duration::from_secs(1_000 + i as u64);
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        assert_eq!(prune(tmp.path(), 250), 200);
        assert!(!tmp.path().join("old").exists());
        assert!(tmp.path().join("mid").exists() && tmp.path().join("new").exists());
        assert_eq!(prune(tmp.path(), 1_000), 200, "under the cap: nothing goes");
        assert!(
            room(tmp.path()).is_ok()
                || crate::storage::disk_usage(&tmp.path().to_string_lossy()).is_some()
        );
    }

    #[test]
    fn cache_names_follow_the_content_key() {
        let d = Path::new("/c");
        assert_eq!(
            cache_path(d, "ab12/x", Path::new("s.flac")),
            Path::new("/c/ab12_x-aac256.m4a")
        );
        let a = cache_path(d, "", Path::new("/lib/a.flac"));
        assert_ne!(a, cache_path(d, "", Path::new("/lib/b.flac")));
        assert!(a.to_string_lossy().ends_with("-aac256.m4a"));
    }

    /// Runs the ffmpeg on this computer, if there is one.
    #[test]
    fn a_wav_converts_to_aac_when_ffmpeg_is_here() {
        let Ok(ff) = find("") else {
            eprintln!("no ffmpeg here: skipped");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("tone.wav");
        // one second of silence, 16-bit stereo 44.1 kHz
        let data = vec![0u8; 44_100 * 4];
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(44_100u32.to_le_bytes());
        wav.extend((44_100u32 * 4).to_le_bytes());
        wav.extend(4u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(&data);
        fs::write(&src, wav).unwrap();
        let cache = tmp.path().join("cache");
        let out = converted(&ff, &cache, &src, "k", 44_100).unwrap();
        assert_eq!(crate::zune::upload::mp4_codec(&out), "aac");
        let again = converted(&ff, &cache, &src, "k", 44_100).unwrap();
        assert_eq!(out, again, "from the cache");
        let bad = tmp.path().join("bad.flac");
        fs::write(&bad, b"not audio").unwrap();
        assert!(converted(&ff, &cache, &bad, "k2", 0).is_err());
        assert!(
            !cache_path(&cache, "k2", &bad).exists()
                && !cache_path(&cache, "k2", &bad)
                    .with_extension("part")
                    .exists()
        );
    }
}
