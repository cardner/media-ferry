//! Updates: asks GitHub for the latest release, and puts it in place of the
//! installed program.
//!
//! Only the copy the install script made (`paths::program_dir`) updates
//! itself. The release's list of checksums must be signed by a key built into
//! this program. A new version is downloaded beside it, checked against that
//! list and run once before anything is replaced, so whatever fails leaves the
//! old one working.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{paths, signature};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "cardner/media-ferry";
const SUMS: &str = "SHA256SUMS.txt";
/// The signature of `SUMS`, by one of `KEYS`.
const SIGNED: &str = "SHA256SUMS.txt.sig";
const KEYS: &str = include_str!("release-keys.pub");
/// What the keys sign, so nothing else they signed can pass for a release.
const PURPOSE: &str = "media-ferry";
const OLD: &str = "media-ferry.old";
const WORK: &str = ".update-";
/// The install scripts copy these beside the program too.
const PAPERS: [&str; 2] = ["COPYING", "THIRD-PARTY-NOTICES.txt"];
/// Far more than a release has; a server must not fill the disk.
const MOST_BYTES: u64 = 300 << 20;
const DAY: u64 = 24 * 60 * 60;
/// What `install` says when it was asked to stop.
pub const CANCELLED: &str = "cancelled";

/// Names no person or computer.
const USER_AGENT: &str = concat!("media-ferry/", env!("CARGO_PKG_VERSION"));

/// The release file for this system; None where there is none.
fn archive() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("media-ferry-macos.tar.gz")
    } else if cfg!(windows) {
        Some("media-ferry-windows-x64.zip")
    } else {
        None
    }
}

fn exe_name() -> &'static str {
    match cfg!(windows) {
        true => "media-ferry.exe",
        false => "media-ferry",
    }
}

/// The line that installs or updates by hand.
pub fn install_line() -> String {
    let at = format!("https://github.com/{REPO}/releases/latest/download");
    match cfg!(windows) {
        true => format!("irm {at}/install.ps1 | iex"),
        false => format!("curl -fsSL {at}/install.sh | sh"),
    }
}

/// Where releases come from.
#[derive(Clone, Debug)]
pub struct Source {
    latest: String,
    downloads: String,
    https_only: bool,
    /// Public keys, as in `release-keys.pub`.
    keys: String,
}

impl Source {
    /// This app's releases. A build made with `MEDIA_FERRY_TEST_RELEASES` (a
    /// port) and `MEDIA_FERRY_TEST_KEY` set asks a server on this computer
    /// instead; nothing at run time can.
    pub fn of_this_app() -> Source {
        match option_env!("MEDIA_FERRY_TEST_RELEASES") {
            Some(port) => Source::on_this_computer(
                &format!("http://127.0.0.1:{port}"),
                option_env!("MEDIA_FERRY_TEST_KEY").unwrap_or(""),
            ),
            None => Source {
                latest: format!("https://api.github.com/repos/{REPO}/releases/latest"),
                downloads: format!("https://github.com/{REPO}/releases/download"),
                https_only: true,
                keys: KEYS.into(),
            },
        }
    }

    /// A test server: `<base>/latest`, and files in `<base>/v<version>/`.
    pub fn on_this_computer(base: &str, keys: &str) -> Source {
        Source {
            latest: format!("{base}/latest"),
            downloads: base.to_string(),
            https_only: false,
            keys: keys.into(),
        }
    }

    fn agent(&self) -> ureq::AgentBuilder {
        ureq::AgentBuilder::new()
            .https_only(self.https_only)
            .user_agent(USER_AGENT)
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// Bytes to download.
    pub size: u64,
    #[serde(default)]
    pub notes: String,
}

/// `0.3.0` as numbers. Anything else, such as a beta, is not offered.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut next = || {
        let part = parts.next()?;
        let plain = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| part.parse().ok()).flatten()
    };
    let found = [next()?, next()?, next()?];
    parts.next().is_none().then_some(found)
}

fn is_newer(version: &str, than: &str) -> bool {
    match (numbers(version), numbers(than)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn trouble(err: ureq::Error) -> String {
    use ureq::ErrorKind::{ConnectionFailed, Dns, Io};
    match err {
        ureq::Error::Status(403 | 429, _) => "GitHub asks to try again later".into(),
        ureq::Error::Status(404, _) => "the release's files are not there".into(),
        ureq::Error::Status(code, _) => format!("GitHub answered with an error (HTTP {code})"),
        ureq::Error::Transport(t) => match t.kind() {
            Dns | ConnectionFailed => "could not reach GitHub (are you online?)".into(),
            Io => "the connection dropped or timed out".into(),
            kind => kind.to_string(),
        },
    }
}

/// The latest release that has a file for this system; None without one.
pub fn latest(source: &Source) -> Result<Option<Release>, String> {
    let file = archive().ok_or("there are no releases for this system")?;
    let agent = source.agent().timeout(Duration::from_secs(5)).build();
    let request = agent
        .get(&source.latest)
        .set("Accept", "application/vnd.github+json");
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(err) => return Err(trouble(err)),
    };
    let mut text = String::new();
    response
        .into_reader()
        .take(1 << 20)
        .read_to_string(&mut text)
        .map_err(|_| "the connection dropped or timed out")?;
    let data: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| "GitHub's answer could not be read")?;
    Ok(release_in(&data, file))
}

fn release_in(data: &serde_json::Value, file: &str) -> Option<Release> {
    let tag = data["tag_name"].as_str()?;
    let version = tag.strip_prefix('v')?;
    // it becomes part of an address
    numbers(version)?;
    let assets = data["assets"].as_array()?;
    let named = |name: &str| assets.iter().find(|a| a["name"] == name);
    // one that is not signed yet cannot be installed
    named(SUMS)?;
    named(SIGNED)?;
    Some(Release {
        version: version.to_string(),
        size: named(file)?["size"].as_u64().unwrap_or(0),
        notes: notes(data["body"].as_str().unwrap_or("")),
    })
}

/// What a release says is new, as plain text, without how to install it, nor
/// anything a terminal would obey.
fn notes(body: &str) -> String {
    let news = body.find("## What's Changed").unwrap_or(0);
    let clean = body[news..]
        .chars()
        .filter(|c| *c == '\n' || !c.is_control());
    let clean: String = clean.take(20_000).collect();
    let lines: Vec<String> = clean.trim().lines().map(plain).collect();
    lines.join("\n")
}

/// A line of Markdown without its marks. A list's items start with `•`.
fn plain(line: &str) -> String {
    static LINK: OnceLock<Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| Regex::new(r"\[([^\]]*)\]\([^)\s]*\)").expect("valid regex"));
    let text = line.trim_start();
    let indent = &line[..line.len() - text.len()];
    let heading = text.trim_start_matches('#');
    let (mark, text) = if let Some(item) = text.strip_prefix("* ").or(text.strip_prefix("- ")) {
        ("• ", item)
    } else if heading.starts_with(' ') {
        ("", heading.trim_start())
    } else {
        ("", text)
    };
    let text = link
        .replace_all(text, "$1")
        .replace("**", "")
        .replace('`', "");
    format!("{indent}{mark}{}", text.trim_end())
}

impl Release {
    /// The first change, for one line.
    pub fn headline(&self) -> String {
        let mut lines = self.notes.lines().map(str::trim);
        let first = lines.find_map(|l| l.strip_prefix("• "));
        first.unwrap_or("read the release notes").to_string()
    }
}

// ── The check ──────────────────────────────────────────────────

/// Kept in `.sony-sync/update.json`, so a known update shows at once.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    checked_at: u64,
    release: Option<Release>,
}

type Answer = Result<Option<Release>, String>;

/// What the app knows about updates.
#[derive(Default)]
pub struct Updates {
    saved: Saved,
    check: Option<Receiver<Answer>>,
    /// The user started this check, so they hear how it went.
    asked: bool,
    /// This program is the installed one.
    pub installed: bool,
    /// The version now in place, waiting for a restart.
    pub replaced: Option<String>,
    /// Set to stop an `install`.
    pub cancel: Arc<AtomicBool>,
}

fn saved_path() -> PathBuf {
    paths::data_root().join(".sony-sync").join("update.json")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_installed() -> bool {
    let real = |p: &Path| fs::canonicalize(p).ok();
    let exe = std::env::current_exe().ok();
    let beside = exe.as_deref().and_then(Path::parent).and_then(real);
    beside.is_some() && beside == real(&paths::program_dir())
}

impl Updates {
    pub fn load() -> Updates {
        let saved = fs::read(saved_path()).ok();
        Updates {
            saved: saved
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            installed: is_installed(),
            ..Updates::default()
        }
    }

    /// One that knows of a release, for the screens' tests.
    #[cfg(test)]
    pub fn knowing(version: &str, size: u64) -> Updates {
        let mut updates = Updates::default();
        updates.saved.checked_at = now();
        updates.saved.release = Some(Release {
            version: version.into(),
            size,
            notes: notes("## What's Changed\n* Something"),
        });
        updates
    }

    /// A release newer than this program, and not already in place.
    pub fn available(&self) -> Option<&Release> {
        let release = self.saved.release.as_ref()?;
        let ours = self.replaced.as_deref().unwrap_or(CURRENT);
        is_newer(&release.version, ours).then_some(release)
    }

    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// Unix time of the last answer; 0 before the first.
    pub fn checked_at(&self) -> u64 {
        self.saved.checked_at
    }

    /// Whether to look without being asked: the installed copy, once a day.
    pub fn is_due(&self) -> bool {
        let off =
            std::env::var("MEDIA_FERRY_NO_UPDATE_CHECK").is_ok_and(|v| !v.is_empty() && v != "0");
        self.installed && !off && self.is_old(now())
    }

    fn is_old(&self, now: u64) -> bool {
        // a time still to come is from a clock that was wrong
        !(self.saved.checked_at..self.saved.checked_at.saturating_add(DAY)).contains(&now)
    }

    /// Asks in the background. `asked` is whether the user did.
    pub fn start(&mut self, source: Source, asked: bool) {
        self.asked |= asked;
        if self.check.is_some() {
            return;
        }
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(latest(&source));
        });
        self.check = Some(receive);
    }

    /// Takes the answer when there is one: Some, with words for the user if
    /// they asked.
    pub fn poll(&mut self) -> Option<String> {
        let answer = match self.check.as_ref()?.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("the check stopped".into()),
        };
        self.check = None;
        let asked = std::mem::take(&mut self.asked);
        let said = match answer {
            Ok(release) => {
                self.saved = Saved {
                    checked_at: now(),
                    release,
                };
                if let Ok(bytes) = serde_json::to_vec(&self.saved) {
                    let _ = crate::private_file::write(&saved_path(), &bytes);
                }
                match self.available() {
                    Some(new) => format!("Media Ferry {} is ready", new.version),
                    None => "you have the latest version".into(),
                }
            }
            Err(why) => format!("could not check: {why}"),
        };
        Some(if asked { said } else { String::new() })
    }
}

// ── The install ────────────────────────────────────────────────

/// A folder that goes when it is dropped.
struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether `sums` is `version`'s list and one of our keys signed it. The
/// version is in it so that an older release cannot be passed off as new.
fn check_signed(sums: &str, signed: &str, version: &str, keys: &str) -> Result<(), String> {
    let keys = signature::keys(keys);
    if keys.is_empty() {
        return Err("this copy was built without the keys to check updates with".into());
    }
    if !signature::is_good(sums.as_bytes(), signed, PURPOSE, &keys) {
        return Err("it is not signed by Media Ferry's maker, so it was not opened".into());
    }
    if sums.lines().next() != Some(&*format!("# Media Ferry {version}")) {
        return Err("its signature is for another version".into());
    }
    Ok(())
}

/// Downloads `release`, checks it, and puts it in `program` in place of the
/// one there, which stays as `media-ferry.old`. An error leaves that as it was.
pub fn install(
    source: &Source,
    release: &Release,
    program: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<(), String> {
    let file = archive().ok_or("there are no releases for this system")?;
    numbers(&release.version).ok_or("that is not a version")?;
    // beside the program, so that moving the new one into place is one step
    let work = Work(program.join(format!("{WORK}{}-{}", std::process::id(), now())));
    fs::create_dir(&work.0)
        .map_err(|e| format!("could not write to {}: {e}", program.display()))?;

    let from = format!("{}/v{}", source.downloads, release.version);
    let agent = source.agent().build();
    let get = |name: &str| agent.get(&format!("{from}/{name}")).call().map_err(trouble);
    progress("Downloading Media Ferry (esc cancels)...", 0, 0);
    let text = |name: &str| -> Result<String, String> {
        let mut text = String::new();
        let mut from = get(name)?.into_reader().take(1 << 16);
        from.read_to_string(&mut text)
            .map_err(|_| "the connection dropped or timed out")?;
        Ok(text)
    };
    let sums = text(SUMS)?;
    check_signed(&sums, &text(SIGNED)?, &release.version, &source.keys)?;
    let want = crate::zune::convert::checksum_for(&sums, file)
        .ok_or_else(|| format!("{SUMS} does not list {file}"))?;

    let packed = work.0.join(file);
    let response = get(file)?;
    let total = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok());
    let total = total.unwrap_or(release.size);
    let got = download(response.into_reader(), &packed, cancel, &mut |done| {
        progress("Downloading Media Ferry (esc cancels)...", done, total)
    })?;
    if got != want {
        return Err("the download is damaged (its checksum differs). Try again".into());
    }

    progress("Checking the new version...", 0, 0);
    let new = work.0.join("new");
    unpack(&packed, &new).map_err(|e| format!("the download could not be unpacked: {e}"))?;
    let says = version_of(&new.join(exe_name()))?;
    if says != format!("media-ferry {}", release.version) {
        return Err(format!("the download is another version ({says})"));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    swap(&new, program)
}

/// Saves what `from` sends and returns its SHA-256.
fn download(
    mut from: impl Read,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<String, String> {
    let disk = |e: io::Error| format!("could not save the download: {e}");
    let mut file = fs::File::create(to).map_err(disk)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut done = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let n = from
            .read(&mut buf)
            .map_err(|_| "the connection dropped or timed out")?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > MOST_BYTES {
            return Err("the download is far too large".into());
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(disk)?;
        progress(done);
    }
    file.sync_all().map_err(disk)?;
    Ok(hex::encode(hash.finalize()))
}

/// Takes the program and its papers out of the release file, nothing else.
fn unpack(packed: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    if cfg!(windows) {
        let mut zip = zip::ZipArchive::new(fs::File::open(packed)?).map_err(io::Error::other)?;
        for name in [exe_name()].into_iter().chain(PAPERS) {
            let entry = zip.by_name(name).map_err(io::Error::other)?;
            let mut out = fs::File::create(to.join(name))?;
            io::copy(&mut entry.take(MOST_BYTES), &mut out)?;
            out.sync_all()?;
        }
        return Ok(());
    }
    let done = Command::new("/usr/bin/tar")
        .arg("-xzf")
        .arg(packed)
        .arg("-C")
        .arg(to)
        .arg(exe_name())
        .args(PAPERS)
        .stdin(Stdio::null())
        .output()?;
    if !done.status.success() || !fs::symlink_metadata(to.join(exe_name()))?.is_file() {
        return Err(io::Error::other("it is not what a release holds"));
    }
    Ok(())
}

/// What `exe --version` prints; an error when it does not run here.
fn version_of(exe: &Path) -> Result<String, String> {
    let failed = |e: io::Error| format!("the new version does not run on this computer: {e}");
    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(failed)?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(failed)? {
            Some(status) => break status,
            // the system may look a new program over before its first run
            None if started.elapsed() > Duration::from_secs(60) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the new version does not answer".into());
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut said = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(1000).read_to_string(&mut said);
    }
    match status.success() {
        true => Ok(said.trim().to_string()),
        false => Err("the new version does not run on this computer".into()),
    }
}

/// Puts the program in `new` where the one in `program` is, which becomes
/// `media-ferry.old`.
fn swap(new: &Path, program: &Path) -> Result<(), String> {
    let (exe, old, fresh) = (
        program.join(exe_name()),
        program.join(OLD),
        new.join(exe_name()),
    );
    match fs::remove_file(&old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(format!(
                "an older version is still open: quit every Media Ferry window, then try again ({e})"
            ));
        }
        _ => {}
    }
    let failed = |e: io::Error| format!("could not put the new version in place: {e}");
    if cfg!(windows) {
        // a running program can be renamed there, but not replaced
        fs::rename(&exe, &old).map_err(failed)?;
        if let Err(e) = fs::rename(&fresh, &exe) {
            let _ = fs::rename(&old, &exe);
            return Err(failed(e));
        }
    } else {
        // a rename: writing over a signed program can make macOS stop it
        fs::hard_link(&exe, &old)
            .or_else(|_| fs::copy(&exe, &old).map(|_| ()))
            .map_err(failed)?;
        fs::rename(&fresh, &exe).map_err(failed)?;
    }
    for name in PAPERS {
        let _ = fs::copy(new.join(name), program.join(name));
    }
    Ok(())
}

/// Once this version has opened: the one before it goes, and what an install
/// that was cut short left.
pub fn tidy(program: &Path) {
    let _ = fs::remove_file(program.join(OLD));
    for item in fs::read_dir(program).into_iter().flatten().flatten() {
        let left = item.file_name().to_string_lossy().starts_with(WORK);
        // a young one may be another window's
        let old = item
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() > DAY));
        if left && old {
            let _ = fs::remove_dir_all(item.path());
        }
    }
}

/// Starts the installed program in this window. Returns the exit code for
/// this one, once that has closed or could not start.
pub fn restart() -> i32 {
    let mut next = Command::new(paths::program_dir().join(exe_name()));
    #[cfg(unix)]
    let failed = {
        use std::os::unix::process::CommandExt;
        next.exec()
    };
    #[cfg(not(unix))]
    let failed = match next.status() {
        Ok(status) => return status.code().unwrap_or(1),
        Err(e) => e,
    };
    eprintln!("could not start the new version: {failed}. Open Media Ferry from its icon.");
    crate::launch::hold_window();
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::podcast::testserver::{response, serve};

    #[test]
    fn only_a_newer_plain_version_counts() {
        for (new, old) in [("0.2.1", "0.2.0"), ("0.10.0", "0.9.9"), ("1.0.0", "0.99.0")] {
            assert!(is_newer(new, old) && !is_newer(old, new), "{new}");
        }
        assert!(!is_newer("0.2.0", "0.2.0"));
        for odd in [
            "0.3",
            "0.3.0-beta",
            "0.3.0.1",
            "",
            "0.+3.0",
            "../0.3.0",
            "9999999999.0.0",
        ] {
            assert!(!is_newer(odd, "0.2.0"), "{odd}");
        }
        assert!(numbers(CURRENT).is_some());
    }

    fn github(tag: &str, files: &[&str]) -> serde_json::Value {
        let assets: Vec<_> = files
            .iter()
            .map(|n| serde_json::json!({"name": n, "size": 6_400_000}))
            .collect();
        serde_json::json!({
            "tag_name": tag,
            "body": "Install:\r\n```\r\ncurl x | sh\r\n```\r\n## What's Changed\r\n* A \u{1b}[31mnew thing\r\n* More",
            "assets": assets,
        })
    }

    #[test]
    fn a_release_needs_its_files_and_loses_its_install_text() {
        let release = release_in(&github("v0.3.0", &["a.zip", SUMS, SIGNED]), "a.zip").unwrap();
        assert_eq!((&*release.version, release.size), ("0.3.0", 6_400_000));
        assert_eq!(release.headline(), "A [31mnew thing");
        assert!(!release.notes.contains("curl") && !release.notes.contains('\u{1b}'));
        for (tag, files) in [
            ("v0.3.0", vec!["a.zip", SIGNED]),
            ("v0.3.0", vec![SUMS, SIGNED]),
            ("v0.3.0", vec!["a.zip", SUMS]),
            ("v0.3.0-beta", vec!["a.zip", SUMS, SIGNED]),
            ("v../../x", vec!["a.zip", SUMS, SIGNED]),
        ] {
            assert_eq!(release_in(&github(tag, &files), "a.zip"), None, "{tag}");
        }
        assert_eq!(Release::default().headline(), "read the release notes");
    }

    #[test]
    fn notes_are_plain_text() {
        let body = "Hello.\n## What's Changed\n\n- **Sync your library** to a player\n  * `u` updates, see [the guide](https://x.example/a#b)\n\n### Not tried\n#1 stays, 2 * 3 too\n";
        let release = Release {
            notes: notes(body),
            ..Release::default()
        };
        assert_eq!(
            release.notes,
            "What's Changed\n\n• Sync your library to a player\n  • u updates, see the guide\n\nNot tried\n#1 stays, 2 * 3 too"
        );
        assert_eq!(release.headline(), "Sync your library to a player");
    }

    #[test]
    fn it_looks_once_a_day() {
        let mut updates = Updates::default();
        assert!(updates.is_old(1_000_000), "never looked");
        updates.saved.checked_at = 1_000_000;
        assert!(!updates.is_old(1_000_000) && !updates.is_old(1_000_000 + DAY - 1));
        assert!(updates.is_old(1_000_000 + DAY));
        assert!(updates.is_old(5), "the clock was wrong");
        updates.saved.checked_at = 0;
        assert!(
            !updates.is_due(),
            "a build in the repo never looks by itself"
        );
    }

    #[test]
    fn a_known_update_goes_once_it_is_in_place() {
        let mut updates = Updates::default();
        updates.saved.release = Some(Release {
            version: "999.0.0".into(),
            ..Release::default()
        });
        assert!(updates.available().is_some());
        updates.replaced = Some("999.0.0".into());
        assert!(updates.available().is_none());
    }

    #[test]
    fn only_https_is_asked_for_real_releases() {
        let mut source = Source::of_this_app();
        assert!(source.latest.starts_with("https://") && source.https_only);
        let (base, seen) = serve(|_, _| response("200 OK", &[], b"{}"));
        source.latest = base;
        assert!(latest(&source).is_err());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_check_says_how_it_went_only_when_asked() {
        let wait = |updates: &mut Updates| loop {
            if let Some(said) = updates.poll() {
                return said;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let (base, seen) = serve(|_, _| {
            let body = github("v999.0.0", &[archive().unwrap(), SUMS, SIGNED]).to_string();
            response("200 OK", &[], body.as_bytes())
        });
        let mut updates = Updates::default();
        updates.start(Source::on_this_computer(&base, ""), false);
        assert_eq!(wait(&mut updates), "");
        assert!(updates.available().is_some() && updates.checked_at() > 0);
        // it is remembered
        assert!(Updates::load().available().is_some());
        updates.start(Source::on_this_computer(&base, ""), true);
        assert_eq!(wait(&mut updates), "Media Ferry 999.0.0 is ready");
        let asked = seen.lock().unwrap().join("");
        assert!(
            asked.contains(&format!("user-agent: {USER_AGENT}\r\n")),
            "{asked}"
        );

        // nothing published yet; and a failure keeps what was known
        let (none, _) = serve(|_, _| response("404 Not Found", &[], b""));
        assert_eq!(latest(&Source::on_this_computer(&none, "")), Ok(None));
        let (down, _) = serve(|_, _| response("500 Oops", &[], b""));
        updates.start(Source::on_this_computer(&down, ""), true);
        assert!(wait(&mut updates).starts_with("could not check: "));
        assert!(updates.available().is_some());
        let _ = fs::remove_file(saved_path());
    }

    #[test]
    fn a_swap_that_fails_leaves_the_old_program() {
        let tmp = tempfile::tempdir().unwrap();
        let (program, new) = (tmp.path().join("app"), tmp.path().join("new"));
        fs::create_dir(&program).unwrap();
        fs::create_dir(&new).unwrap();
        let exe = program.join(exe_name());
        fs::write(&exe, "one").unwrap();
        // nothing to put in place
        assert!(swap(&new, &program).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"one");
        for version in ["two", "three"] {
            let before = fs::read(&exe).unwrap();
            fs::write(new.join(exe_name()), version).unwrap();
            swap(&new, &program).unwrap();
            assert_eq!(fs::read(&exe).unwrap(), version.as_bytes());
            assert_eq!(fs::read(program.join(OLD)).unwrap(), before);
        }
        fs::create_dir(program.join(format!("{WORK}1"))).unwrap();
        tidy(&program);
        assert!(exe.exists() && !program.join(OLD).exists());
        assert!(
            program.join(format!("{WORK}1")).exists(),
            "it may be in use"
        );
    }
}
