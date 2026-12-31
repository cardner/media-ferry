//! iPod playlists from every source, planned in one place.
//!
//! Library playlists, AudioMuse mixes and Navidrome playlists each hand over
//! their playlists as library files ([`Source`]). [`plan_ipod`] decides which
//! go on the iPod so the same playlist is never written twice, names them,
//! and lists what to write and remove; [`apply`] does it. Every file is
//! `/Playlists/<name>.m3u8` with absolute short paths
//! (`/iPod_Control/Music/F12/K7Q2ZP.flac`), which Rockbox opens and the
//! iTunesDB build lists.
//!
//! * Duplicates: the same name (ignoring case, punctuation, dashes and
//!   AudioMuse's `_automatic` / `_instant` / `_radio` suffixes), or mostly the
//!   same tracks under another name from another source (one source's
//!   differently named playlists are all kept). The first source wins: library
//!   playlists, then AudioMuse mixes, then Navidrome; within a source, the
//!   playlist with more tracks found.
//! * Ownership: `.walkman-sync/playlists.json` on the iPod records which
//!   source wrote each file. A playlist its source no longer has is removed —
//!   only when that source was read this time; a source not read (Navidrome
//!   unreachable, AudioMuse not pulled) keeps its files as they are.
//! * Other files: playlists nothing here wrote (another tool's, Liked Songs
//!   from the likes sync) are never changed and block a duplicate. The one
//!   exception is a `/Playlists` file named like a library playlist or
//!   AudioMuse mix: this app wrote those before it kept a record, so it is
//!   taken over (rewritten, or removed when the new file is named
//!   differently, e.g. `Mix.m3u` -> `Mix.m3u8`).
//! * Selection: each player's `selection` can leave playlists out or (on a
//!   Walkman, for Navidrome) choose them. A playlist left out is removed from
//!   the player even when its source was not read this time.
//! * Cache: every read of AudioMuse or Navidrome is kept on the computer
//!   ([`RemoteCache`]), so the Choose music screen lists those playlists
//!   offline and a Walkman sync can write the chosen ones.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::library::Library;
use crate::likes::LibraryIndex;
use crate::storage::{self, target::Target};
use crate::sync::config::AppConfig;
use crate::sync::plan::LibraryPlan;

/// Which source wrote each `/Playlists` file (relative to the iPod root).
pub const STATE: &str = ".walkman-sync/playlists.json";
/// The Navidrome-only record this replaces.
const OLD_NAVIDROME_STATE: &str = ".walkman-sync/navidrome.json";
/// Names other parts of the app own on the iPod.
const RESERVED: &[&str] = &["liked songs"];
/// The files of the library's playlist folder that the likes sync manages.
pub(crate) const MANAGED_PLAYLISTS: &[&str] = &["liked songs.m3u8", "liked songs.m3u"];
/// Same playlist under another name: most tracks shared (one side may lack
/// songs it could not find in the library).
const SAME_TRACKS: f64 = 0.8;
const SAME_TRACKS_MIN: usize = 5;

/// Where a playlist comes from, in priority order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    #[default]
    Library,
    AudioMuse,
    Navidrome,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Library => "library",
            Origin::AudioMuse => "audiomuse",
            Origin::Navidrome => "navidrome",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "library" => Some(Origin::Library),
            "audiomuse" => Some(Origin::AudioMuse),
            "navidrome" => Some(Origin::Navidrome),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Origin::Library => "library playlist",
            Origin::AudioMuse => "AudioMuse mix",
            Origin::Navidrome => "Navidrome playlist",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SourcePlaylist {
    pub name: String,
    /// The source's own id (Navidrome, AudioMuse), when it has one.
    pub id: String,
    /// Library files, relative to the library root.
    pub tracks: Vec<String>,
    /// Entries not found in the library ("artist – title" or a path).
    pub missing: Vec<String>,
}

/// One source's playlists. A source left out of [`plan_ipod`] was not read:
/// its files stay as they are.
#[derive(Clone, Debug)]
pub struct Source {
    pub origin: Origin,
    pub playlists: Vec<SourcePlaylist>,
}

#[derive(Clone, Debug, Default)]
pub struct PlannedFile {
    pub file_name: String,
    pub origin: Origin,
    pub name: String,
    pub body: String,
    pub matched: usize,
    pub missing: Vec<String>,
}

/// A playlist the iPod will hold from this app, written now or kept as it is.
#[derive(Clone, Debug, Default)]
pub struct Listed {
    pub file_name: String,
    pub origin: Origin,
    pub tracks: usize,
}

/// Where a player keeps the playlists this app writes, and how they look.
#[derive(Clone, Debug)]
pub struct Device {
    /// Volume root; the ownership record lives under it ([`STATE`]).
    pub root: PathBuf,
    /// Folder (under `root`) the playlists are written to.
    pub dir: String,
    /// Folders (under `root`) whose playlists are looked at; `dir` first.
    pub scan: Vec<String>,
    /// `.m3u8` (iPod) or `.m3u` (stock Walkman).
    pub ext: &'static str,
    /// iPod: the music folder (`iPod_Control/Music`), so a line is
    /// `/iPod_Control/Music/Fnn/XXXX.ext`. Walkman: none, a line is the
    /// track's path relative to the music folder.
    pub ipod_folder: Option<String>,
    /// "iPod" or "Walkman", for the log.
    pub label: &'static str,
}

impl Device {
    pub fn ipod(root: &Path, folder: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            dir: crate::ipod::PLAYLISTS.into(),
            scan: vec![crate::ipod::PLAYLISTS.into(), folder.into()],
            ext: ".m3u8",
            ipod_folder: Some(folder.into()),
            label: "iPod",
        }
    }

    /// A stock Walkman: `.m3u` files beside the music, in its music folder.
    pub fn stock(music: &Path) -> Self {
        let root = music.parent().unwrap_or(music).to_path_buf();
        let dir = music
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            root,
            scan: vec![dir.clone()],
            dir,
            ext: ".m3u",
            ipod_folder: None,
            label: "Walkman",
        }
    }

    fn line(&self, rel: &str) -> String {
        match &self.ipod_folder {
            Some(folder) => ipod_line(folder, rel),
            None => rel.replace('\\', "/"),
        }
    }

    fn shown(&self, base: &str, name: &str) -> String {
        if base.is_empty() {
            format!("/{name}")
        } else {
            format!("/{base}/{name}")
        }
    }
}

/// The playlists a player should hold. (Named for the iPod, where it began;
/// a stock Walkman uses it too.)
#[derive(Clone, Debug, Default)]
pub struct IpodPlan {
    pub root: PathBuf,
    /// The folder under `root` the files are written to.
    pub dir: String,
    /// Every playlist this app keeps on the iPod, by source then name.
    pub listing: Vec<Listed>,
    /// Playlist files other tools wrote ("/Playlists/x.m3u8", tracks), left alone.
    pub others: Vec<(String, usize)>,
    pub write: Vec<PlannedFile>,
    /// `/Playlists` files to delete.
    pub remove: Vec<String>,
    /// The record after [`apply`]: file name -> source.
    pub owned: BTreeMap<String, Origin>,
    pub logs: Vec<String>,
}

impl IpodPlan {
    /// The folder the files are written to.
    pub fn folder(&self) -> PathBuf {
        self.root.join(&self.dir)
    }

    /// Those that are not on the player as planned.
    pub fn changed(&self) -> impl Iterator<Item = &PlannedFile> {
        let dir = self.folder();
        self.write.iter().filter(move |f| {
            fs::read_to_string(dir.join(&f.file_name)).ok().as_deref() != Some(f.body.as_str())
        })
    }

    /// The playlists in `/Playlists` once this is written, by name, with what
    /// is in them. Those of other tools too.
    pub(crate) fn files_after(&self) -> Vec<(PathBuf, String)> {
        let dir = self.folder();
        let lower = |f: &str| f.to_lowercase();
        let replaced: HashSet<String> = (self.write.iter().map(|f| lower(&f.file_name)))
            .chain(self.remove.iter().map(|f| lower(f)))
            .collect();
        let mut files: Vec<(PathBuf, String)> = storage::playlist_files(&dir)
            .into_iter()
            .filter(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                !replaced.contains(&lower(&name))
            })
            .map(|p| {
                let raw = fs::read(&p).unwrap_or_default();
                (p, String::from_utf8_lossy(&raw).into_owned())
            })
            .collect();
        let new = self.write.iter();
        files.extend(new.map(|f| (dir.join(&f.file_name), f.body.clone())));
        files.sort();
        files
    }
}

// ── names and tracks ───────────────────────────────────────────

pub(crate) fn file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').trim();
    if cleaned.is_empty() {
        "Playlist".into()
    } else {
        cleaned.to_string()
    }
}

pub(crate) fn strip_playlist_ext(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".m3u8", ".m3u"] {
        if lower.ends_with(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// A playlist name for comparing: AudioMuse suffixes dropped (Navidrome's
/// `Late_automatic` is the AudioMuse pull's `Late`), then case, dashes,
/// underscores and other punctuation folded and spaces collapsed.
pub fn name_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let display = crate::audiomuse::classify(strip_playlist_ext(name)).1;
    let folded = display.nfc().collect::<String>().to_lowercase();
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A playlist line as a comparable track key ("ipod_control/music/f12/x.flac").
fn line_key(line: &str) -> Option<String> {
    let l = line.trim().trim_start_matches('\u{feff}').trim_matches('"');
    if l.is_empty() || l.starts_with('#') {
        return None;
    }
    Some(l.replace('\\', "/").trim_start_matches('/').to_lowercase())
}

fn same_tracks(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    if a.len() < SAME_TRACKS_MIN || b.len() < SAME_TRACKS_MIN {
        return false;
    }
    let shared = a.intersection(b).count() as f64;
    shared / (a.len() + b.len()) as f64 * 2.0 >= SAME_TRACKS
}

/// A playlist line for a library file on the iPod.
fn ipod_line(folder: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    if crate::ipod::uses_short_names(folder) {
        format!("/{folder}/{}", crate::ipod::short_path(&rel))
    } else {
        format!("/{folder}/{rel}")
    }
}

// ── state ──────────────────────────────────────────────────────

fn read_state(root: &Path) -> BTreeMap<String, Origin> {
    let read = |rel: &str| {
        fs::read_to_string(root.join(rel))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    };
    if let Some(v) = read(STATE) {
        return owned_in(&v);
    }
    // the Navidrome pull's own record, before this module
    read(OLD_NAVIDROME_STATE)
        .and_then(|v| v.get("files").cloned())
        .and_then(|f| serde_json::from_value::<Vec<String>>(f).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|name| (name, Origin::Navidrome))
        .collect()
}

fn owned_in(record: &Value) -> BTreeMap<String, Origin> {
    let files = record.get("files").and_then(|f| f.as_object());
    files
        .into_iter()
        .flatten()
        .filter_map(|(name, o)| Some((name.clone(), Origin::parse(o.as_str()?)?)))
        .collect()
}

/// The record of the playlists this app wrote that a sync over Wi-Fi can reach.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct WifiRecord {
    pub owned: BTreeMap<String, Origin>,
    /// Those it wrote and dropped over Wi-Fi since the last sync by cable, whose
    /// own record ([`STATE`]) still has them. A file of that name is the user's.
    pub dropped: BTreeSet<String>,
}

impl WifiRecord {
    /// Empty when the text is no record.
    pub fn from_text(text: &str) -> Self {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let dropped = v.get("dropped").and_then(|d| d.as_array());
        let dropped = dropped.into_iter().flatten().filter_map(|n| n.as_str());
        Self {
            owned: owned_in(&v),
            dropped: dropped.map(str::to_string).collect(),
        }
    }

    pub fn text(&self) -> String {
        let mut body = owned_json(&self.owned);
        if !self.dropped.is_empty() {
            body["dropped"] = serde_json::json!(self.dropped);
        }
        serde_json::to_string_pretty(&body).unwrap_or_default() + "\n"
    }
}

fn owned_json(owned: &BTreeMap<String, Origin>) -> Value {
    let files: serde_json::Map<String, Value> = owned
        .iter()
        .map(|(n, o)| (n.clone(), Value::String(o.as_str().into())))
        .collect();
    serde_json::json!({ "files": files })
}

/// Whether another part of the app writes the playlist of this name.
pub(crate) fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name_key(name).as_str())
}

fn write_state(root: &Path, owned: &BTreeMap<String, Origin>) -> std::io::Result<()> {
    let path = root.join(STATE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(&owned_json(owned)).unwrap_or_default() + "\n";
    fs::write(path, body)?;
    let _ = fs::remove_file(root.join(OLD_NAVIDROME_STATE));
    Ok(())
}

// ── planning ───────────────────────────────────────────────────

/// A playlist file already on the iPod.
struct DeviceFile {
    base: String,
    name: String,
    key: String,
    tracks: HashSet<String>,
}

struct Candidate {
    origin: Origin,
    name: String,
    key: String,
    tracks: HashSet<String>,
    /// None: an existing file kept as it is (its source was not read).
    body: Option<String>,
    /// The file it is kept in, for one kept as it is.
    file: Option<String>,
    matched: usize,
    missing: Vec<String>,
}

fn read_tracks(path: &Path) -> HashSet<String> {
    let raw = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(line_key)
        .collect()
}

/// Decide every playlist file under `<root>/Playlists`. `folder` is the
/// music folder relative to the root (`iPod_Control/Music`). Nothing is written.
pub fn plan_ipod(root: &Path, folder: &str, sources: Vec<Source>) -> IpodPlan {
    plan_device(&Device::ipod(root, folder), sources)
}

/// One plan for a player's playlists from every source read now; a source
/// not read keeps its files as they are.
pub fn plan_device(dev: &Device, sources: Vec<Source>) -> IpodPlan {
    plan_device_with(dev, sources, &|_, _| false)
}

/// [`plan_device`], where `left_out(origin, name)` names playlists the
/// player's selection leaves out: a copy this app wrote is removed even when
/// its source was not read this time.
pub fn plan_device_with(
    dev: &Device,
    sources: Vec<Source>,
    left_out: &dyn Fn(Origin, &str) -> bool,
) -> IpodPlan {
    let _span = crate::trace::span("playlists.plan_device");
    let root = dev.root.as_path();
    let mut plan = IpodPlan {
        root: root.to_path_buf(),
        dir: dev.dir.clone(),
        ..IpodPlan::default()
    };
    let state = read_state(root);
    let owner = |file: &str| {
        state
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(file))
            .map(|(_, o)| *o)
    };
    let read: HashSet<Origin> = sources.iter().map(|s| s.origin).collect();

    // what is on the iPod now
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut others: Vec<DeviceFile> = Vec::new();
    let mut owned_files: Vec<String> = Vec::new();
    for base in &dev.scan {
        let base = base.as_str();
        for file in storage::playlist_files(&root.join(base)) {
            let Some(name) = file.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let tracks = read_tracks(&file);
            let key = name_key(&name);
            match owner(&name).filter(|_| base == dev.dir) {
                Some(origin) => {
                    owned_files.push(name.clone());
                    if !read.contains(&origin) && !left_out(origin, strip_playlist_ext(&name)) {
                        let matched = tracks.len();
                        candidates.push(Candidate {
                            origin,
                            name: strip_playlist_ext(&name).to_string(),
                            key,
                            tracks,
                            body: None,
                            file: Some(name),
                            matched,
                            missing: Vec::new(),
                        });
                    }
                }
                None => others.push(DeviceFile {
                    base: base.to_string(),
                    name,
                    key,
                    tracks,
                }),
            }
        }
    }

    // what the sources have
    for source in sources {
        let label = source.origin.label();
        for p in source.playlists {
            let key = name_key(&p.name);
            if RESERVED.contains(&key.as_str()) {
                plan.logs.push(format!(
                    "{label} {:?}: skipped (the likes sync writes Liked Songs)",
                    p.name
                ));
                continue;
            }
            if p.tracks.is_empty() {
                plan.logs.push(if p.missing.is_empty() {
                    format!("{label} {:?}: skipped, empty", p.name)
                } else {
                    format!(
                        "{label} {:?}: skipped, none of its {} track(s) are in the library",
                        p.name,
                        p.missing.len()
                    )
                });
                continue;
            }
            let lines: Vec<String> = p.tracks.iter().map(|t| dev.line(t)).collect();
            let mut body = String::from("#EXTM3U\n");
            for l in &lines {
                body.push_str(l);
                body.push('\n');
            }
            candidates.push(Candidate {
                origin: source.origin,
                name: p.name,
                key,
                tracks: lines.iter().filter_map(|l| line_key(l)).collect(),
                body: Some(body),
                file: None,
                matched: p.tracks.len(),
                missing: p.missing,
            });
        }
    }

    // files this app wrote before it kept a record are taken over
    let takeover: HashSet<String> = candidates
        .iter()
        .filter(|c| c.body.is_some() && matches!(c.origin, Origin::Library | Origin::AudioMuse))
        .map(|c| c.key.clone())
        .collect();
    let (adopted, others): (Vec<DeviceFile>, Vec<DeviceFile>) = others
        .into_iter()
        .partition(|f| f.base == dev.dir && takeover.contains(&f.key));
    owned_files.extend(adopted.into_iter().map(|f| f.name));

    // one playlist per name or track list: the first source wins, then the fuller one
    candidates.sort_by(|a, b| a.origin.cmp(&b.origin).then(b.matched.cmp(&a.matched)));
    let mut kept: Vec<Candidate> = Vec::new();
    for c in candidates {
        let label = c.origin.label();
        if let Some(f) = others
            .iter()
            .find(|f| f.key == c.key || same_tracks(&c.tracks, &f.tracks))
        {
            plan.logs.push(format!(
                "{label} {:?}: skipped, already on the {} as {} ({} track(s) there, {} here)",
                c.name,
                dev.label,
                dev.shown(&f.base, &f.name),
                f.tracks.len(),
                c.matched
            ));
            continue;
        }
        // within one source, different names are different playlists, however alike
        if let Some(k) = kept
            .iter()
            .find(|k| k.key == c.key || (k.origin != c.origin && same_tracks(&c.tracks, &k.tracks)))
        {
            plan.logs.push(format!(
                "{label} {:?}: skipped, same as {} {:?} ({} track(s) there, {} here)",
                c.name,
                k.origin.label(),
                k.name,
                k.matched,
                c.matched
            ));
            continue;
        }
        kept.push(c);
    }

    // file names: kept files keep theirs; new ones avoid every name in use
    let mut used: HashSet<String> = others
        .iter()
        .filter(|f| f.base == dev.dir)
        .map(|f| f.name.to_lowercase())
        .collect();
    used.extend(
        kept.iter()
            .filter_map(|k| k.file.as_ref())
            .map(|f| f.to_lowercase()),
    );
    for k in kept {
        let file_name = match k.file {
            Some(file) => file,
            None => {
                let stem = file_stem(&k.name);
                let ext = dev.ext;
                let mut file = format!("{stem}{ext}");
                let mut n = 2;
                while used.contains(&file.to_lowercase()) {
                    file = format!("{stem} ({n}){ext}");
                    n += 1;
                }
                file
            }
        };
        used.insert(file_name.to_lowercase());
        plan.owned.insert(file_name.clone(), k.origin);
        plan.listing.push(Listed {
            file_name: file_name.clone(),
            origin: k.origin,
            tracks: k.matched,
        });
        if let Some(body) = k.body {
            plan.write.push(PlannedFile {
                file_name,
                origin: k.origin,
                name: k.name,
                body,
                matched: k.matched,
                missing: k.missing,
            });
        }
    }
    plan.listing.sort_by(|a, b| {
        a.origin
            .cmp(&b.origin)
            .then(a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
    });
    plan.others = others
        .iter()
        .map(|f| (dev.shown(&f.base, &f.name), f.tracks.len()))
        .collect();
    let keep: HashSet<String> = plan.owned.keys().map(|f| f.to_lowercase()).collect();
    plan.remove = owned_files
        .into_iter()
        .filter(|f| !keep.contains(&f.to_lowercase()))
        .collect();
    plan.remove.sort();
    plan.remove.dedup();
    plan
}

/// Rows for a preview or a log: what is written and removed, then why
/// playlists were skipped.
pub fn summary(plan: &IpodPlan) -> Vec<String> {
    let mut rows = Vec::new();
    for f in &plan.write {
        let mut line = format!(
            "{} — {} track(s) ({})",
            f.file_name,
            f.matched,
            f.origin.label()
        );
        if !f.missing.is_empty() {
            line.push_str(&format!(", {} not in the library", f.missing.len()));
        }
        rows.push(line);
        for m in f.missing.iter().take(3) {
            rows.push(format!("    not found: {m}"));
        }
    }
    for f in &plan.remove {
        rows.push(format!("{f} — removed"));
    }
    rows.extend(plan.logs.iter().cloned());
    rows
}

/// [`summary`] after [`apply_changes`]: only the playlists it wrote, then
/// those it removed and why others were skipped; one written as it already
/// was is not listed.
pub fn changed_summary(plan: &IpodPlan, written: &[String]) -> Vec<String> {
    let changed: HashSet<&str> = written.iter().map(String::as_str).collect();
    let only = IpodPlan {
        write: plan
            .write
            .iter()
            .filter(|f| changed.contains(f.file_name.as_str()))
            .cloned()
            .collect(),
        remove: plan.remove.clone(),
        logs: plan.logs.clone(),
        ..IpodPlan::default()
    };
    summary(&only)
}

/// The Playlists screen: what the iPod holds by source, what the next sync
/// changes, and what it skips.
pub fn listing_rows(plan: &IpodPlan) -> Vec<String> {
    let mut rows = vec![format!(
        "On the iPod: {} playlist(s) from Media Ferry, {} from other tools",
        plan.listing.len(),
        plan.others.len()
    )];
    for origin in [Origin::Library, Origin::AudioMuse, Origin::Navidrome] {
        let lists: Vec<&Listed> = plan.listing.iter().filter(|l| l.origin == origin).collect();
        if lists.is_empty() {
            continue;
        }
        let heading = match origin {
            Origin::Library => "Library playlists",
            Origin::AudioMuse => "AudioMuse mixes (as last pulled)",
            Origin::Navidrome => "Navidrome playlists (as last pulled)",
        };
        rows.push(String::new());
        rows.push(format!("{heading} — {}", lists.len()));
        for l in lists {
            rows.push(format!(
                "  {}  {} track(s)",
                strip_playlist_ext(&l.file_name),
                l.tracks
            ));
        }
    }
    if !plan.others.is_empty() {
        rows.push(String::new());
        rows.push(format!(
            "Other tools (left as they are) — {}",
            plan.others.len()
        ));
        for (path, n) in &plan.others {
            rows.push(format!("  {path}  {n} track(s)"));
        }
    }
    let changed: Vec<&PlannedFile> = plan.changed().collect();
    if !changed.is_empty() || !plan.remove.is_empty() {
        rows.push(String::new());
        rows.push("Next sync changes".into());
        for f in changed {
            rows.push(format!("  {} — written", f.file_name));
        }
        for f in &plan.remove {
            rows.push(format!("  {f} — removed"));
        }
    }
    if !plan.logs.is_empty() {
        rows.push(String::new());
        rows.push(format!("Skipped — {}", plan.logs.len()));
        rows.extend(plan.logs.iter().map(|l| format!("  {l}")));
    }
    rows
}

/// The Playlists screen for an iPod: library playlists read now, AudioMuse
/// and Navidrome as they are on the iPod (no network). None when the active
/// player is not a connected iPod.
pub fn ipod_listing(config: &AppConfig) -> Option<Vec<String>> {
    let _span = crate::trace::span("playlists.ipod_listing");
    let (root, folder) = ipod_target(config)?;
    let index = LibraryIndex::from_catalog(&config.library());
    let mut notes = Vec::new();
    let sources = if index.entries.is_empty() {
        notes.push("The library is not indexed yet (Index library first): library playlists shown as on the iPod".to_string());
        Vec::new()
    } else {
        match chosen_library_source(config, &index) {
            Some(s) => vec![s],
            None => {
                notes.push(
                    "Playlist folder not reachable: library playlists shown as on the iPod"
                        .to_string(),
                );
                Vec::new()
            }
        }
    };
    let plan = plan_ipod(&root, &folder, sources);
    let mut rows = listing_rows(&plan);
    if !notes.is_empty() {
        rows.splice(1..1, notes);
    }
    Some(rows)
}

/// Write the planned files (only those that changed), remove the others and
/// save the record. Returns (written, removed).
pub fn apply(on: &Target, plan: &IpodPlan) -> Result<(usize, usize), String> {
    apply_changes(on, plan).map(|(written, removed)| (written.len(), removed))
}

/// [`apply`], returning the file names it wrote (those that changed).
pub fn apply_changes(on: &Target, plan: &IpodPlan) -> Result<(Vec<String>, usize), String> {
    let dir = plan.folder();
    if !on.holds(&dir.to_string_lossy()) {
        return Err(format!("{} is not on the player", dir.display()));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut written = Vec::new();
    for f in &plan.write {
        let path = dir.join(&f.file_name);
        if fs::read_to_string(&path).ok().as_deref() == Some(f.body.as_str()) {
            continue;
        }
        on.write_text(&path.to_string_lossy(), &f.body)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        written.push(f.file_name.clone());
    }
    let mut removed = 0usize;
    for f in &plan.remove {
        if fs::remove_file(dir.join(f)).is_ok() {
            removed += 1;
        }
        let _ = fs::remove_file(dir.join(format!("._{f}")));
    }
    write_state(&plan.root, &plan.owned).map_err(|e| format!("could not save {STATE}: {e}"))?;
    Ok((written, removed))
}

/// iPod, after the copy: drop the lines of the playlists this app owns whose
/// file is not on the iPod (cut by the budget, or the copy failed), so no
/// playlist names a song it cannot play. The next sync writes the full list
/// again and trims it to what is there then. Other tools' playlists are left
/// alone. Returns (files changed, lines dropped).
pub fn trim_to_device(on: &Target) -> (usize, usize) {
    let root = &on.root();
    let dir = root.join(crate::ipod::PLAYLISTS);
    let (mut files, mut dropped) = (0usize, 0usize);
    for name in read_state(root).into_keys() {
        let path = dir.join(&name);
        let Ok(raw) = fs::read(&path) else { continue };
        let text = String::from_utf8_lossy(&raw);
        let mut kept: Vec<&str> = Vec::new();
        let mut gone = 0usize;
        for line in text.lines() {
            let entry = line.trim().trim_start_matches('\u{feff}').trim_matches('"');
            if entry.starts_with('/') && !root.join(entry.trim_start_matches('/')).is_file() {
                gone += 1;
                // its #EXTINF goes with it
                if kept
                    .last()
                    .is_some_and(|l| l.trim_start().starts_with("#EXTINF"))
                {
                    kept.pop();
                }
                continue;
            }
            kept.push(line);
        }
        if gone == 0 {
            continue;
        }
        let mut body = kept.join("\n");
        body.push('\n');
        if on.write_text(&path.to_string_lossy(), &body).is_ok() {
            files += 1;
            dropped += gone;
        }
    }
    (files, dropped)
}

// ── which playlists are worth having ───────────────────────────

/// Why a playlist is left out (Choose music hides it; a sync skips it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hidden {
    #[default]
    No,
    /// Another playlist with the same name has more of its tracks in the library.
    Duplicate,
    /// None, or fewer than half, of its tracks are in the library.
    Missing,
}

/// For playlists `(origin, name, tracks in the library, tracks missing)`:
/// of those with the same [`name_key`] (the key [`plan_device_with`] uses, so
/// "Mix" and "mix" are one name) only the one with the most tracks in the
/// library counts (then the fewest missing, then the earlier source); one
/// with fewer than half its tracks in the library does not count.
pub fn hidden(lists: &[(Origin, &str, usize, usize)]) -> Vec<Hidden> {
    let mut best: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let rank = |&(o, _, found, missing): &(Origin, &str, usize, usize)| {
        (found, std::cmp::Reverse(missing), std::cmp::Reverse(o))
    };
    for (i, l) in lists.iter().enumerate() {
        let key = name_key(l.1);
        match best.get(&key) {
            Some(&b) if rank(l) <= rank(&lists[b]) => {}
            _ => {
                best.insert(key, i);
            }
        }
    }
    let keep: HashSet<usize> = best.into_values().collect();
    lists
        .iter()
        .enumerate()
        .map(|(i, &(_, _, found, missing))| {
            if !keep.contains(&i) {
                Hidden::Duplicate
            } else if found == 0 || found * 2 < found + missing {
                Hidden::Missing
            } else {
                Hidden::No
            }
        })
        .collect()
}

/// Drop the duplicates and mostly-missing playlists [`hidden`] finds across
/// `sources`; a mostly-missing one `named` (by an include rule) stays.
/// Returns (duplicates, mostly missing) dropped.
pub fn drop_hidden(
    sources: &mut [Source],
    named: &dyn Fn(Origin, &SourcePlaylist) -> bool,
) -> (usize, usize) {
    let verdicts = {
        let lists: Vec<(Origin, &str, usize, usize)> = sources
            .iter()
            .flat_map(|s| {
                s.playlists
                    .iter()
                    .map(move |p| (s.origin, p.name.as_str(), p.tracks.len(), p.missing.len()))
            })
            .collect();
        hidden(&lists)
    };
    let mut verdicts = verdicts.into_iter();
    let (mut dupes, mut thin) = (0, 0);
    for source in sources.iter_mut() {
        let origin = source.origin;
        source
            .playlists
            .retain(|p| match verdicts.next().unwrap_or_default() {
                Hidden::No => true,
                Hidden::Duplicate => {
                    dupes += 1;
                    false
                }
                Hidden::Missing if named(origin, p) => true,
                Hidden::Missing => {
                    thin += 1;
                    false
                }
            });
    }
    (dupes, thin)
}

/// The notes for what [`drop_hidden`] dropped.
pub fn hidden_notes((dupes, thin): (usize, usize), notes: &mut Vec<String>) {
    if dupes > 0 {
        notes.push(format!("{dupes} playlist(s) skipped: another with the same name has more tracks in the library"));
    }
    if thin > 0 {
        notes.push(format!(
            "{thin} playlist(s) skipped: fewer than half their tracks are in the library"
        ));
    }
}

// ── sources ────────────────────────────────────────────────────

/// Library playlists (`playlist_dir`), excluding the ones the likes sync manages.
pub(crate) fn library_playlist_files(playlist_dir: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(playlist_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            storage::is_playlist(&lower) && !MANAGED_PLAYLISTS.contains(&lower.as_str())
        })
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

/// Map a playlist line onto a source-relative path without touching the network.
/// Prefer paths that already look catalog-relative; otherwise strip the source prefix
/// as a string. Never `canonicalize` (UNC round-trips hang planning).
pub(crate) fn playlist_tracks(path: &Path, library: &Library) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    let src = PathBuf::from(library.main());
    let playlist_dir = path.parent().unwrap_or(&src);
    for raw in text.lines() {
        let line = raw.trim().trim_matches('"');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let normalized = line.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR);
        let candidate = PathBuf::from(&normalized);
        if let Some(rel) = library.strip(&candidate) {
            tracks.push(rel);
            continue;
        }
        if !candidate.is_absolute() {
            if let Some(rel) = library.strip(&src.join(&candidate)) {
                tracks.push(rel);
                continue;
            }
            let joined = playlist_dir.join(&candidate);
            if let Some(rel) = library.strip(&joined) {
                tracks.push(rel);
                continue;
            }
        }
        tracks.push(normalized);
    }
    tracks
}

/// Library playlists (`playlist_dir`, Liked Songs excluded). None when the
/// folder cannot be read or has none (a drive that is not mounted can leave an
/// empty one), so their files on the iPod are kept.
pub fn library_source(
    playlist_dir: &str,
    library: &Library,
    index: &LibraryIndex,
) -> Option<Source> {
    if playlist_dir.is_empty() || !Path::new(playlist_dir).is_dir() {
        return None;
    }
    let files = library_playlist_files(playlist_dir);
    if files.is_empty() {
        return None;
    }
    let playlists = files
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .map(|n| strip_playlist_ext(&n.to_string_lossy()).to_string())
                .unwrap_or_default();
            let mut p = SourcePlaylist {
                name,
                ..SourcePlaylist::default()
            };
            for rel in playlist_tracks(&path, library) {
                let found = index
                    .by_rel_path(&rel)
                    .map(|e| e.rel_path.clone())
                    .or_else(|| {
                        storage::on_disk(&library.locate(&rel))
                            .is_file()
                            .then(|| rel.clone())
                    });
                match found {
                    Some(r) => p.tracks.push(r.replace('\\', "/")),
                    None => p.missing.push(rel),
                }
            }
            p
        })
        .collect();
    Some(Source {
        origin: Origin::Library,
        playlists,
    })
}

/// The library playlists chosen for the active player (all of them unless its
/// selection leaves some out). A playlist left out is not offered, so the plan
/// removes the copy this app wrote earlier.
pub fn chosen_library_source(config: &AppConfig, index: &LibraryIndex) -> Option<Source> {
    let mut source = library_source(&config.playlist_dir(), &config.library(), index)?;
    let sel = config.selection();
    source
        .playlists
        .retain(|p| sel.wants_library_playlist(&p.name));
    Some(source)
}

/// AudioMuse mixes, matched to library files by artist and title.
pub fn audiomuse_source(mixes: &[crate::audiomuse::Playlist], index: &LibraryIndex) -> Source {
    let playlists = mixes
        .iter()
        .map(|mix| {
            let mut p = SourcePlaylist {
                name: mix.name.clone(),
                id: mix.id.clone(),
                ..SourcePlaylist::default()
            };
            for t in &mix.tracks {
                match index.resolve(&t.artist, &t.title) {
                    Some(e) => p.tracks.push(e.rel_path.replace('\\', "/")),
                    None => p.missing.push(format!("{} – {}", t.artist, t.title)),
                }
            }
            p
        })
        .collect();
    Source {
        origin: Origin::AudioMuse,
        playlists,
    }
}

/// Navidrome playlists. With AudioMuse set up, AudioMuse's own mixes stored in
/// Navidrome are left to the AudioMuse pull.
pub fn navidrome_source(
    playlists: &[crate::navidrome::Playlist],
    index: &LibraryIndex,
    skip_audiomuse: bool,
    logs: &mut Vec<String>,
) -> Source {
    let mut out = Vec::new();
    for list in playlists {
        if skip_audiomuse && crate::audiomuse::classify(&list.name).0 != "playlist" {
            logs.push(format!(
                "Navidrome playlist {:?}: skipped (an AudioMuse mix; the AudioMuse pull writes it)",
                list.name
            ));
            continue;
        }
        let mut p = SourcePlaylist {
            name: list.name.clone(),
            id: list.id.clone(),
            ..SourcePlaylist::default()
        };
        for song in &list.songs {
            match crate::navidrome::match_song(index, song) {
                Some(e) => p.tracks.push(e.rel_path.replace('\\', "/")),
                None => p.missing.push(format!("{} – {}", song.artist, song.title)),
            }
        }
        out.push(p);
    }
    Source {
        origin: Origin::Navidrome,
        playlists: out,
    }
}

// ── sync step ──────────────────────────────────────────────────

/// The iPod and its music folder, when the active player is a connected iPod.
pub fn ipod_target(config: &AppConfig) -> Option<(PathBuf, String)> {
    if !config.is_ipod() {
        return None;
    }
    let dest = if config.dest_is_connected() {
        config.dest_drive()
    } else {
        config.internal_drive()
    };
    crate::ipod::device::ipod_layout(&dest)
}

/// The playlists a sync puts on an iPod. Its preview reads them, and the sync
/// writes those same ones: a playlist that changes in between waits for the
/// next sync, as its songs were not shown.
#[derive(Clone, Debug)]
pub struct SyncPlaylists {
    pub plan: IpodPlan,
    /// The iPod's music folder.
    target: String,
    notes: Vec<String>,
}

/// Sync library, before the music is planned: library playlists and (when set
/// up) Navidrome playlists, so their tracks join the copy. AudioMuse mixes
/// already on the iPod are kept as they are. Err: why its playlists stay as
/// they are, for the log. That is nothing for a player that is no iPod.
pub fn plan_sync(
    config: &AppConfig,
    progress: &mut dyn FnMut(&str),
) -> Result<SyncPlaylists, Vec<String>> {
    let _span = crate::trace::span("playlists.plan_sync");
    let (root, folder) = ipod_target(config).ok_or_else(Vec::new)?;
    let kept = |why: &str| vec!["Playlists:".to_string(), format!("  {why}")];
    let index = LibraryIndex::from_catalog(&config.library());
    if index.entries.is_empty() {
        return Err(kept(
            "the library is not indexed yet (Index library first); playlists on the iPod kept",
        ));
    }
    let target = root.join(&folder).to_string_lossy().into_owned();
    if let Some(why) = config.refusal_for(&target) {
        return Err(kept(&why));
    }
    let mut notes = Vec::new();
    let mut sources = Vec::new();
    match chosen_library_source(config, &index) {
        Some(s) => sources.push(s),
        None => notes.push(
            "playlist folder empty or not reachable; library playlists on the iPod kept"
                .to_string(),
        ),
    }
    let steps = &config.settings.sync_steps;
    if steps.audiomuse && crate::audiomuse::configured(config) {
        progress("Fetching AudioMuse mixes…");
        match crate::audiomuse::fetch_mixes(config) {
            Ok(mixes) => sources.push(audiomuse_source(&mixes, &index)),
            Err(e) => notes.push(format!("{e}; AudioMuse mixes on the iPod kept")),
        }
    }
    if steps.navidrome && crate::navidrome::configured(config) {
        // only the chosen playlists' songs are downloaded (and any not cached
        // yet, so Choose music can offer them); the rest keep their cached
        // tracks, so the cache still holds every playlist on the server
        let mut cache = RemoteCache::load(config.library().main());
        cache.rematch(&index);
        let cached = cache.get(Origin::Navidrome);
        let sel = config.selection();
        let wanted = |name: &str, id: &str| {
            sel.includes_playlist(Origin::Navidrome.as_str(), name, id)
                || cached_playlist(cached, name, id).is_none()
        };
        match crate::navidrome::fetch_where(&config.credentials, progress, &wanted) {
            Ok((fetched, listed)) => {
                let skip_audiomuse = config.credentials.audiomuse_ready();
                let mut source = navidrome_source(&fetched, &index, skip_audiomuse, &mut notes);
                source
                    .playlists
                    .extend(reuse_cached(&listed, &fetched, cached, skip_audiomuse));
                sources.push(source)
            }
            Err(e) => notes.push(format!("{e}; Navidrome playlists on the iPod kept")),
        }
    }
    remember(config, &sources, &mut notes);
    let plan = plan_chosen(config, &Device::ipod(&root, &folder), sources, &mut notes);
    Ok(SyncPlaylists {
        plan,
        target,
        notes,
    })
}

impl SyncPlaylists {
    /// Whether they are for the iPod plugged in now.
    pub fn are_for(&self, config: &AppConfig) -> bool {
        ipod_target(config).is_some_and(|(root, folder)| {
            root == self.plan.root && root.join(folder).to_string_lossy() == self.target
        })
    }

    /// Writes them, and says what changed.
    pub fn write(&self, config: &AppConfig) -> Vec<String> {
        let done = config
            .checked(&self.target)
            .and_then(|on| apply_changes(&on, &self.plan));
        match done {
            Ok((written, removed)) => {
                self.log(&written, format!("{} written", written.len()), removed)
            }
            Err(e) => {
                let notes = self.notes.iter();
                let lines = std::iter::once(&e).chain(notes).map(|l| format!("  {l}"));
                std::iter::once("Playlists:".into()).chain(lines).collect()
            }
        }
    }

    /// What [`Self::write`] would do.
    pub fn preview(&self) -> Vec<String> {
        let changed: Vec<String> = self.plan.changed().map(|f| f.file_name.clone()).collect();
        let written = format!("{} to be written", changed.len());
        self.log(&changed, written, self.plan.remove.len())
    }

    fn log(&self, changed: &[String], written: String, removed: usize) -> Vec<String> {
        let owned = self.plan.owned.len();
        let mut logs = vec![
            "Playlists:".to_string(),
            format!(
                "  {owned} playlist(s): {written}, {} unchanged, {removed} removed",
                owned - changed.len()
            ),
        ];
        let changes = changed_summary(&self.plan, changed);
        logs.extend(self.notes.iter().chain(&changes).map(|l| format!("  {l}")));
        logs
    }
}

/// A cached playlist of `cached`, by id, else by name.
fn cached_playlist<'a>(
    cached: Option<&'a CachedSource>,
    name: &str,
    id: &str,
) -> Option<&'a CachedPlaylist> {
    let lists = &cached?.playlists;
    lists
        .iter()
        .find(|c| !id.is_empty() && c.id == id)
        .or_else(|| lists.iter().find(|c| c.name == name))
}

/// The playlists the server listed but whose songs were not downloaded, with
/// the tracks the cache has for them (named as the server names them now).
fn reuse_cached(
    listed: &[(String, String)],
    fetched: &[crate::navidrome::Playlist],
    cached: Option<&CachedSource>,
    skip_audiomuse: bool,
) -> Vec<SourcePlaylist> {
    let got: HashSet<&str> = fetched.iter().map(|p| p.id.as_str()).collect();
    listed
        .iter()
        .filter(|(id, _)| !got.contains(id.as_str()))
        .filter(|(_, name)| !(skip_audiomuse && crate::audiomuse::classify(name).0 != "playlist"))
        .filter_map(|(id, name)| {
            let c = cached_playlist(cached, name, id)?;
            Some(SourcePlaylist {
                name: name.clone(),
                id: id.clone(),
                tracks: c.tracks.clone(),
                missing: c.missing.clone(),
            })
        })
        .collect()
}

/// The player's selection applied to what was read: playlists it leaves out
/// are dropped from their source (so the plan removes this app's copy) and
/// removed even when their source was not read.
pub fn plan_chosen(
    config: &AppConfig,
    dev: &Device,
    mut sources: Vec<Source>,
    notes: &mut Vec<String>,
) -> IpodPlan {
    let sel = config.selection();
    // only the playlists chosen in Choose music go on the player
    for source in &mut sources {
        let before = source.playlists.len();
        let origin = source.origin;
        source
            .playlists
            .retain(|p| sel.wants_playlist(origin.as_str(), &p.name, &p.id));
        let gone = before - source.playlists.len();
        if gone > 0 && origin != Origin::Library {
            notes.push(format!(
                "{gone} {}(s) not chosen for this player",
                origin.label()
            ));
        }
    }
    // as Choose music shows them: one per name, none mostly missing
    let dropped = drop_hidden(&mut sources, &|origin, p| {
        sel.includes_playlist(origin.as_str(), &p.name, &p.id)
    });
    hidden_notes(dropped, notes);
    let left_out = |origin: Origin, name: &str| !sel.wants_playlist(origin.as_str(), name, "");
    plan_device_with(dev, sources, &left_out)
}

// ── remote playlist cache ──────────────────────────────────────

/// AudioMuse and Navidrome playlists as last read, matched to the library, so
/// the Choose music screen and a Walkman sync work without the server.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteCache {
    /// The library the tracks are relative to; a cache for another library is ignored.
    #[serde(default)]
    pub library: String,
    #[serde(default)]
    pub sources: Vec<CachedSource>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CachedSource {
    /// `audiomuse` or `navidrome`.
    pub origin: String,
    /// Unix seconds.
    pub fetched_at: u64,
    pub playlists: Vec<CachedPlaylist>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CachedPlaylist {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// Library files, relative to the library root.
    #[serde(default)]
    pub tracks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

impl RemoteCache {
    pub fn path() -> PathBuf {
        #[cfg(test)]
        {
            // tests never read or write the real cache
            return TEST_CACHE
                .with(|c| c.borrow().clone())
                .unwrap_or_else(|| std::env::temp_dir().join("media-ferry-no-cache.json"));
        }
        #[allow(unreachable_code)]
        crate::paths::data_root()
            .join(".sony-sync")
            .join("remote_playlists.json")
    }

    /// The cache for `library` (empty when there is none or it is for another library).
    pub fn load(library: &str) -> Self {
        Self::load_from(&Self::path(), library)
    }

    pub fn load_from(path: &Path, library: &str) -> Self {
        let cache: RemoteCache = fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if storage::fold_path(&cache.library) == storage::fold_path(library) {
            cache
        } else {
            RemoteCache {
                library: library.to_string(),
                sources: Vec::new(),
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let body = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::private_file::write(path, body.as_bytes())
    }

    /// [`Self::load`], with the songs kept as missing matched again against
    /// the library as it is now (indexed or tagged since the last pull), so
    /// what counts as in the library never depends on when it was pulled.
    pub fn load_matched(library: &Library) -> Self {
        let _span = crate::trace::span("playlists.remote_cache_load_matched");
        let mut cache = Self::load(library.main());
        if cache
            .sources
            .iter()
            .any(|s| s.playlists.iter().any(|p| !p.missing.is_empty()))
        {
            cache.rematch(&LibraryIndex::from_catalog(library));
        }
        cache
    }

    /// Move each missing "artist – title" the library now has into the
    /// playlist's tracks, in place. Returns how many were found. Not saved.
    pub fn rematch(&mut self, index: &LibraryIndex) -> usize {
        let mut found = 0;
        for p in self.sources.iter_mut().flat_map(|s| s.playlists.iter_mut()) {
            let mut still = Vec::new();
            for m in std::mem::take(&mut p.missing) {
                let hit = m
                    .split_once(" – ")
                    .and_then(|(artist, title)| index.resolve(artist, title));
                match hit {
                    Some(e) => {
                        let rel = e.rel_path.replace('\\', "/");
                        if !p.tracks.contains(&rel) {
                            p.tracks.push(rel);
                        }
                        found += 1;
                    }
                    None => still.push(m),
                }
            }
            p.missing = still;
        }
        found
    }

    /// Replace what is kept for one source with what was just read.
    pub fn put(&mut self, source: &Source) {
        let origin = source.origin.as_str().to_string();
        self.sources.retain(|s| s.origin != origin);
        self.sources.push(CachedSource {
            origin,
            fetched_at: crate::util::clock::now().as_secs(),
            playlists: source
                .playlists
                .iter()
                .map(|p| CachedPlaylist {
                    name: p.name.clone(),
                    id: p.id.clone(),
                    tracks: p.tracks.clone(),
                    missing: p.missing.clone(),
                })
                .collect(),
        });
        self.sources.sort_by(|a, b| a.origin.cmp(&b.origin));
    }

    pub fn get(&self, origin: Origin) -> Option<&CachedSource> {
        self.sources.iter().find(|s| s.origin == origin.as_str())
    }

    /// One source as the planner takes it.
    pub fn source(&self, origin: Origin) -> Option<Source> {
        self.get(origin).map(|c| Source {
            origin,
            playlists: c
                .playlists
                .iter()
                .map(|p| SourcePlaylist {
                    name: p.name.clone(),
                    id: p.id.clone(),
                    tracks: p.tracks.clone(),
                    missing: p.missing.clone(),
                })
                .collect(),
        })
    }

    /// Every cached playlist, for the selection resolver.
    pub fn resolver_lists(&self) -> Vec<crate::selection::LibraryPlaylist> {
        self.sources
            .iter()
            .flat_map(|s| {
                s.playlists
                    .iter()
                    .map(|p| crate::selection::LibraryPlaylist {
                        origin: s.origin.clone(),
                        name: p.name.clone(),
                        id: p.id.clone(),
                        tracks: p.tracks.clone(),
                    })
            })
            .collect()
    }
}

#[cfg(test)]
thread_local! {
    /// This test thread's cache file ([`RemoteCache::path`]).
    pub static TEST_CACHE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Keep what was read from AudioMuse and Navidrome (before the selection
/// trims it) for the Choose music screen and Walkman syncs.
pub fn remember(config: &AppConfig, sources: &[Source], notes: &mut Vec<String>) {
    let remote: Vec<&Source> = sources
        .iter()
        .filter(|s| s.origin != Origin::Library)
        .collect();
    if remote.is_empty() {
        return;
    }
    let path = RemoteCache::path();
    let mut cache = RemoteCache::load_from(&path, config.library().main());
    for s in remote {
        cache.put(s);
    }
    if let Err(e) = cache.save_to(&path) {
        notes.push(format!(
            "could not save the playlist cache {}: {e}",
            path.display()
        ));
    }
}

/// Read AudioMuse and Navidrome now (each that is set up) and keep their
/// playlists in the cache. For the Choose music screen's `p`. Returns notes.
pub fn refresh_remote(config: &AppConfig, progress: &mut dyn FnMut(&str)) -> Vec<String> {
    let _span = crate::trace::span("playlists.refresh_remote");
    let mut notes = Vec::new();
    let index = LibraryIndex::from_catalog(&config.library());
    if index.entries.is_empty() {
        return vec!["The library is not indexed yet (Index library first)".into()];
    }
    let mut sources = Vec::new();
    if crate::audiomuse::configured(config) {
        progress("Fetching AudioMuse mixes…");
        match crate::audiomuse::fetch_mixes(config) {
            Ok(mixes) => {
                notes.push(format!("AudioMuse: {} mix(es)", mixes.len()));
                sources.push(audiomuse_source(&mixes, &index));
            }
            Err(e) => notes.push(e),
        }
    }
    if crate::navidrome::configured(config) {
        match crate::navidrome::fetch(&config.credentials, progress) {
            Ok(lists) => {
                notes.push(format!("Navidrome: {} playlist(s)", lists.len()));
                sources.push(navidrome_source(
                    &lists,
                    &index,
                    config.credentials.audiomuse_ready(),
                    &mut Vec::new(),
                ));
            }
            Err(e) => notes.push(e),
        }
    }
    if sources.is_empty() && notes.is_empty() {
        notes.push("Neither AudioMuse nor Navidrome is set up (Settings)".into());
    }
    remember(config, &sources, &mut notes);
    notes
}

/// A stock Walkman's playlists (its music folder), when one is connected.
pub fn stock_device(config: &AppConfig) -> Option<Device> {
    if !config.is_stock() {
        return None;
    }
    let dest = if config.dest_is_connected() {
        config.dest_drive()
    } else {
        config.internal_drive()
    };
    if dest.is_empty() || storage::is_remote(&dest) || !Path::new(&dest).is_dir() {
        return None;
    }
    Some(Device::stock(Path::new(&dest)))
}

/// The library playlists as the sync planned them: only tracks being
/// synced, as paths under the music folder. None when their folder could not be
/// read, so the ones on the Walkman are kept.
pub fn synced_library_source(plan: &LibraryPlan) -> Option<Source> {
    if !plan.library_playlists_read {
        return None;
    }
    let playlists = plan
        .playlist
        .iter()
        .map(|(name, tracks)| SourcePlaylist {
            name: strip_playlist_ext(name).to_string(),
            tracks: tracks.iter().map(|t| t.replace('\\', "/")).collect(),
            ..SourcePlaylist::default()
        })
        .collect();
    Some(Source {
        origin: Origin::Library,
        playlists,
    })
}

/// Sync on a stock Walkman, after the copy: the library playlists by the
/// shared plan. AudioMuse's mixes are kept as they are.
///
/// `beside` is the record a sync over Wi-Fi keeps of the same files, for a
/// Walkman that is synced that way too: it cannot reach [`STATE`].
pub fn stock_sync_step(
    on: &Target,
    dev: &Device,
    plan: &LibraryPlan,
    beside: Option<&str>,
) -> Vec<String> {
    let over_wifi = beside.and_then(|p| storage::read_text(p).ok());
    if let Some(text) = &over_wifi {
        let record = WifiRecord::from_text(text);
        let gone = |file: &str| {
            let mut dropped = record.dropped.iter();
            dropped.any(|d| d.eq_ignore_ascii_case(file))
        };
        let mut owned = read_state(&dev.root);
        owned.retain(|file, _| !gone(file));
        owned.extend(record.owned);
        // what cannot be saved is somebody else's file, which stays
        let _ = write_state(&dev.root, &owned);
    }
    let library = synced_library_source(plan);
    let unread = library.is_none();
    let mut sources: Vec<Source> = library.into_iter().collect();
    // Navidrome playlists chosen for this Walkman (from the cache): a source
    // read every sync, so one no longer chosen is removed
    if let Some(remote) = &plan.remote_playlists {
        sources.push(Source {
            origin: Origin::Navidrome,
            playlists: remote
                .iter()
                .map(|r| SourcePlaylist {
                    name: r.name.clone(),
                    id: r.id.clone(),
                    tracks: r.tracks.clone(),
                    ..SourcePlaylist::default()
                })
                .collect(),
        });
    }
    let plan = plan_device(dev, sources);
    let mut logs = vec!["Playlists:".to_string()];
    match apply(on, &plan) {
        Ok((written, removed)) => logs.push(format!(
            "  {} playlist(s): {written} written, {} unchanged, {removed} removed",
            plan.owned.len(),
            plan.write.len() - written
        )),
        Err(e) => logs.push(format!("  {e}")),
    }
    if unread && plan.owned.values().any(|o| *o == Origin::Library) {
        logs.push(
            "  playlist folder empty or not reachable; library playlists on the Walkman kept"
                .to_string(),
        );
    }
    if let Some(path) = beside {
        let owned = read_state(&dev.root);
        let owned = WifiRecord {
            owned,
            ..WifiRecord::default()
        };
        let owned = owned.text();
        if over_wifi.as_ref() != Some(&owned) {
            if let Err(e) = on.write_text(path, &owned) {
                logs.push(format!("  the record for Wi-Fi could not be saved: {e}"));
            }
        }
    }
    logs.extend(plan.logs.iter().map(|l| format!("  {l}")));
    logs
}

/// A fresh pull for the iPod, ready to preview and apply.
#[derive(Clone, Debug, Default)]
pub struct Pulled {
    pub plan: IpodPlan,
    /// What was read, then the plan.
    pub rows: Vec<String>,
    /// Set when nothing can be planned (no iPod, library not indexed).
    pub error: String,
}

/// Can the Playlists screen pull anything for the active player?
pub fn pull_sources(config: &AppConfig) -> Vec<&'static str> {
    let mut out = Vec::new();
    // AudioMuse writes its mixes as files on the player, and a Zune has none; on
    // a Walkman they go beside its music folder, out of reach over Wi-Fi
    if config.is_zune() || config.settings.wifi_route().is_some() {
        return out;
    }
    if crate::audiomuse::configured(config) && !crate::audiomuse::android_blocks_audiomuse(config) {
        out.push("AudioMuse");
    }
    if config.is_ipod() && crate::navidrome::configured(config) {
        out.push("Navidrome");
    }
    out
}

/// The Playlists screen's pull on an iPod: library playlists, AudioMuse mixes
/// and Navidrome playlists read now (each that is set up and answers), planned
/// together. A service that fails keeps its playlists on the iPod. Nothing is
/// written.
pub fn pull_ipod(config: &AppConfig, progress: &mut dyn FnMut(&str)) -> Pulled {
    let mut pulled = Pulled::default();
    let Some((root, folder)) = ipod_target(config) else {
        pulled.error = "iPod not connected (no iPod_Control folder)".into();
        return pulled;
    };
    let index = LibraryIndex::from_catalog(&config.library());
    if index.entries.is_empty() {
        pulled.error =
            "The library is not indexed yet (Index library first); playlists on the iPod kept"
                .into();
        return pulled;
    }
    let mut sources = Vec::new();
    let mut notes = Vec::new();
    match chosen_library_source(config, &index) {
        Some(s) => {
            pulled
                .rows
                .push(format!("Library: {} playlist(s)", s.playlists.len()));
            sources.push(s);
        }
        None => pulled
            .rows
            .push("Library: playlist folder not reachable; its playlists on the iPod kept".into()),
    }
    if crate::audiomuse::configured(config) {
        progress("Fetching AudioMuse mixes…");
        match crate::audiomuse::fetch_mixes(config) {
            Ok(mixes) => {
                pulled
                    .rows
                    .push(format!("AudioMuse: {} mix(es)", mixes.len()));
                sources.push(audiomuse_source(&mixes, &index));
            }
            Err(e) => pulled.rows.push(format!("{e}; its mixes on the iPod kept")),
        }
    }
    if crate::navidrome::configured(config) {
        match crate::navidrome::fetch(&config.credentials, progress) {
            Ok(lists) => {
                pulled
                    .rows
                    .push(format!("Navidrome: {} playlist(s)", lists.len()));
                sources.push(navidrome_source(
                    &lists,
                    &index,
                    config.credentials.audiomuse_ready(),
                    &mut notes,
                ));
            }
            Err(e) => pulled
                .rows
                .push(format!("{e}; its playlists on the iPod kept")),
        }
    }
    remember(config, &sources, &mut notes);
    pulled.plan = plan_chosen(config, &Device::ipod(&root, &folder), sources, &mut notes);
    pulled.rows.push(String::new());
    pulled.rows.extend(notes);
    pulled.rows.extend(summary(&pulled.plan));
    pulled
}

#[cfg(test)]
mod tests {
    /// The player a plan was made for.
    fn on(plan: &IpodPlan) -> Target {
        Target::at(&plan.folder())
    }

    fn sep(parts: &[&str]) -> String {
        parts.join(std::path::MAIN_SEPARATOR_STR)
    }

    #[test]
    fn playlist_line_strips_source_prefix_without_canonicalize() {
        let src = if cfg!(windows) {
            r"\\server\Music"
        } else {
            "/Volumes/Music"
        };
        let abs = storage::join(src, &["Artist", "Album", "01.flac"]);
        let rel = Library::one(src).strip(Path::new(&abs)).expect("prefix");
        assert_eq!(
            storage::fold_rel(&rel),
            storage::fold_rel(&sep(&["Artist", "Album", "01.flac"]))
        );
        assert_eq!(
            Library::one(src).strip(Path::new(&sep(&["Artist", "Album", "01.flac"]))),
            None,
            "relative catalog paths are not a source prefix"
        );
    }

    #[test]
    fn playlist_tracks_prefers_catalog_relative_and_string_strip() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("Music");
        let lists = tmp.path().join("Playlists");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&lists).unwrap();
        let m3u = lists.join("mix.m3u8");
        let src_s = src.to_string_lossy().into_owned();
        let abs = storage::join(&src_s, &["Kept", "a.flac"]);
        let body = format!(
            "#EXTM3U\nKept{sep}a.flac\n{abs}\n# comment\n",
            sep = std::path::MAIN_SEPARATOR
        );
        fs::write(&m3u, body).unwrap();
        let tracks = playlist_tracks(&m3u, &Library::one(&src_s));
        assert_eq!(tracks.len(), 2, "{tracks:?}");
        let folded: Vec<String> = tracks.iter().map(|t| storage::fold_rel(t)).collect();
        let want = storage::fold_rel(&sep(&["Kept", "a.flac"]));
        assert!(folded.iter().all(|t| t == &want), "{folded:?}");
    }

    #[test]
    fn sync_skips_duplicate_names_and_mostly_missing_playlists() {
        let pl = |name: &str, id: &str, found: usize, missing: usize| SourcePlaylist {
            name: name.into(),
            id: id.into(),
            tracks: (0..found).map(|i| format!("A/B/{i}.flac")).collect(),
            missing: (0..missing).map(|i| format!("gone {i}")).collect(),
        };
        let mut sources = vec![
            Source {
                origin: Origin::Library,
                playlists: vec![pl("Road Trip", "", 2, 0), pl("Old", "", 1, 3)],
            },
            Source {
                origin: Origin::Navidrome,
                playlists: vec![
                    pl("1990s", "a", 3, 0),
                    pl("1990s", "b", 5, 0),
                    pl("1990s", "c", 5, 1),
                    pl("Road Trip", "d", 2, 0),
                    pl("Thin", "e", 1, 2),
                ],
            },
        ];
        let dropped = drop_hidden(&mut sources, &|_, p| p.id == "e");
        assert_eq!(dropped, (3, 1));
        let left: Vec<(Origin, String)> = sources
            .iter()
            .flat_map(|s| {
                s.playlists
                    .iter()
                    .map(move |p| (s.origin, format!("{}{}", p.name, p.id)))
            })
            .collect();
        assert_eq!(
            left,
            [(Origin::Library, "Road Trip".into()), (Origin::Navidrome, "1990sb".into()), (Origin::Navidrome, "Thine".into())],
            "the fullest copy wins, then the fewest missing, then the library; a chosen thin one stays"
        );
        let mut notes = Vec::new();
        hidden_notes(dropped, &mut notes);
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn playlists_not_downloaded_keep_their_cached_tracks() {
        let cp = |name: &str, id: &str, track: &str| CachedPlaylist {
            name: name.into(),
            id: id.into(),
            tracks: vec![track.into()],
            missing: vec![],
        };
        let cached = CachedSource {
            origin: "navidrome".into(),
            fetched_at: 0,
            playlists: vec![
                cp("Gym", "nd-2", "C/3.flac"),
                cp("Old Name", "nd-3", "D/4.flac"),
                cp("Late", "nd-1", "B/2.flac"),
            ],
        };
        let listed: Vec<(String, String)> = [
            ("nd-1", "Late"),
            ("nd-2", "Gym"),
            ("nd-3", "New Name"),
            ("nd-4", "Late_instant"),
        ]
        .iter()
        .map(|(i, n)| (i.to_string(), n.to_string()))
        .collect();
        let fetched = vec![crate::navidrome::Playlist {
            id: "nd-1".into(),
            name: "Late".into(),
            songs: vec![],
        }];
        let reused = reuse_cached(&listed, &fetched, Some(&cached), true);
        let got: Vec<(&str, &str, &str)> = reused
            .iter()
            .map(|p| (p.name.as_str(), p.id.as_str(), p.tracks[0].as_str()))
            .collect();
        assert_eq!(
            got,
            [("Gym", "nd-2", "C/3.flac"), ("New Name", "nd-3", "D/4.flac")],
            "the fetched one is not repeated, a renamed one is found by id, an AudioMuse mix is left out"
        );
        assert!(
            cached_playlist(Some(&cached), "Brand New", "nd-9").is_none(),
            "an uncached one is downloaded"
        );
    }

    #[test]
    fn untagged_library_files_are_found_by_folder_and_bare_title() {
        assert_eq!(
            crate::song_key::strip_leading_track_no("01 Ecruteak City"),
            Some("Ecruteak City")
        );
        assert_eq!(
            crate::song_key::strip_leading_track_no("2-03 Song"),
            Some("Song")
        );
        assert_eq!(
            crate::song_key::strip_leading_track_no("06_Passenger Seat".replace('_', " ").as_str()),
            Some("Passenger Seat")
        );
        assert_eq!(
            crate::song_key::strip_leading_track_no("Ecruteak City"),
            None
        );
        let untagged = |rel: &str, title: &str| Entry {
            folder: 0,
            rel_path: rel.into(),
            artist: String::new(),
            title: title.into(),
            album: String::new(),
            track_no: 0,
        };
        let index = LibraryIndex::from_entries(vec![
            untagged(
                "Super Lofi 64/Poké Lofi/01 Ecruteak City.flac",
                "01 Ecruteak City",
            ),
            untagged("Jay-Z/Album/99 Problems.flac", "99 Problems"),
        ]);
        assert_eq!(
            index
                .resolve("Super Lofi 64", "Ecruteak City")
                .map(|e| e.rel_path.as_str()),
            Some("Super Lofi 64/Poké Lofi/01 Ecruteak City.flac")
        );
        assert!(
            index.resolve("Jay-Z", "99 Problems").is_some(),
            "a title that starts with a number is still found whole"
        );
    }

    #[test]
    fn a_leading_the_on_either_side_does_not_stop_a_match() {
        let entry = |rel: &str, artist: &str, title: &str| Entry {
            folder: 0,
            rel_path: rel.into(),
            artist: artist.into(),
            title: title.into(),
            album: String::new(),
            track_no: 0,
        };
        let index = LibraryIndex::from_entries(vec![
            entry(
                "The Smashing Pumpkins/Mellon Collie/1-Cupid de Locke.m4a",
                "",
                "1-Cupid de Locke",
            ),
            entry(
                "Flaming Lips/Yoshimi/Fight Test.flac",
                "Flaming Lips",
                "Fight Test",
            ),
            entry(
                "The The/Soul Mining/Uncertain Smile.flac",
                "The The",
                "Uncertain Smile",
            ),
        ]);
        let found = |a: &str, t: &str| index.resolve(a, t).map(|e| e.rel_path.clone());
        assert_eq!(
            found("Smashing Pumpkins", "Cupid de Locke").as_deref(),
            Some("The Smashing Pumpkins/Mellon Collie/1-Cupid de Locke.m4a"),
            "the folder has The, the playlist does not"
        );
        assert!(
            found("The Flaming Lips", "Fight Test").is_some(),
            "the playlist has The"
        );
        assert!(
            found("The The", "Uncertain Smile").is_some(),
            "The The is still The The"
        );
        assert!(
            found("Smashing Pumpkins", "Fight Test").is_none(),
            "the title must still match"
        );
    }

    #[test]
    fn missing_songs_the_library_now_has_are_matched_on_load() {
        let untagged = |rel: &str, title: &str| Entry {
            folder: 0,
            rel_path: rel.into(),
            artist: String::new(),
            title: title.into(),
            album: String::new(),
            track_no: 0,
        };
        let index = LibraryIndex::from_entries(vec![untagged(
            "Joe Webb/Neath Beat/11 Uncle Paul.flac",
            "11 Uncle Paul",
        )]);
        let mut cache = RemoteCache::default();
        cache.put(&Source {
            origin: Origin::Navidrome,
            playlists: vec![SourcePlaylist {
                name: "Morning".into(),
                tracks: vec!["A/B/1.flac".into()],
                missing: vec!["Joe Webb – Uncle Paul".into(), "Nobody – Nothing".into()],
                ..SourcePlaylist::default()
            }],
        });
        assert_eq!(cache.rematch(&index), 1);
        let p = &cache.get(Origin::Navidrome).unwrap().playlists[0];
        assert_eq!(
            p.tracks,
            ["A/B/1.flac", "Joe Webb/Neath Beat/11 Uncle Paul.flac"]
        );
        assert_eq!(p.missing, ["Nobody – Nothing"]);
    }

    #[test]
    fn the_sync_log_lists_only_playlists_that_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let pl = |name: &str, t: &str| SourcePlaylist {
            name: name.into(),
            tracks: vec![t.into()],
            ..SourcePlaylist::default()
        };
        let sources = || {
            vec![Source {
                origin: Origin::Library,
                playlists: vec![pl("Mix", "A/1.flac"), pl("Gym", "A/2.flac")],
            }]
        };
        let plan = plan_ipod(root, FOLDER, sources());
        let (written, _) = apply_changes(&on(&plan), &plan).unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!(changed_summary(&plan, &written).len(), 2);
        // nothing changed: nothing listed
        let plan = plan_ipod(root, FOLDER, sources());
        let (written, _) = apply_changes(&on(&plan), &plan).unwrap();
        assert!(written.is_empty());
        assert!(
            changed_summary(&plan, &written).is_empty(),
            "{:?}",
            changed_summary(&plan, &written)
        );
        assert_eq!(summary(&plan).len(), 2, "the preview still lists them all");
    }

    #[test]
    fn owned_ipod_playlists_lose_lines_for_songs_not_on_the_ipod() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let music = root.join(FOLDER).join("A/B");
        fs::create_dir_all(&music).unwrap();
        fs::write(music.join("1.flac"), "x").unwrap();
        let lists = root.join(crate::ipod::PLAYLISTS);
        fs::create_dir_all(&lists).unwrap();
        let body = format!("#EXTM3U\n/{FOLDER}/A/B/1.flac\n#EXTINF:1,Two\n/{FOLDER}/A/B/2.flac\n");
        fs::write(lists.join("Mix.m3u8"), &body).unwrap();
        fs::write(lists.join("Theirs.m3u8"), &body).unwrap();
        write_state(
            root,
            &BTreeMap::from([("Mix.m3u8".to_string(), Origin::Library)]),
        )
        .unwrap();
        assert_eq!(trim_to_device(&Target::ipod(root)), (1, 1));
        assert_eq!(
            fs::read_to_string(lists.join("Mix.m3u8")).unwrap(),
            format!("#EXTM3U\n/{FOLDER}/A/B/1.flac\n")
        );
        assert_eq!(
            fs::read_to_string(lists.join("Theirs.m3u8")).unwrap(),
            body,
            "another tool's playlist is left alone"
        );
        assert_eq!(trim_to_device(&Target::ipod(root)), (0, 0));
    }

    #[test]
    fn names_differing_only_in_case_or_punctuation_are_one_playlist() {
        let lists = [
            (Origin::Library, "Mix", 2, 0),
            (Origin::Navidrome, "mix", 5, 0),
            (Origin::Library, "Road-Trip", 4, 0),
            (Origin::Navidrome, "road trip", 4, 0),
        ];
        assert_eq!(
            hidden(&lists),
            [Hidden::Duplicate, Hidden::No, Hidden::No, Hidden::Duplicate],
            "the fullest copy wins whatever its case; on a tie, the library"
        );
    }

    #[test]
    fn sync_keeps_the_fuller_copy_of_a_name_whatever_its_case() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(crate::ipod::PLAYLISTS)).unwrap();
        let pl = |name: &str, n: usize| SourcePlaylist {
            name: name.into(),
            tracks: (0..n).map(|i| format!("A/B/{i}.flac")).collect(),
            ..SourcePlaylist::default()
        };
        let mut sources = vec![
            Source {
                origin: Origin::Library,
                playlists: vec![pl("Mix", 2)],
            },
            Source {
                origin: Origin::Navidrome,
                playlists: vec![pl("mix", 5)],
            },
        ];
        drop_hidden(&mut sources, &|_, _| true);
        let plan = plan_ipod(root, FOLDER, sources);
        assert_eq!(plan.write.len(), 1);
        assert_eq!(plan.write[0].origin, Origin::Navidrome);
        assert_eq!(plan.write[0].matched, 5);
    }

    use super::*;
    use crate::likes::Entry;

    const FOLDER: &str = "iPod_Control/Music";

    fn pl(name: &str, tracks: &[&str]) -> SourcePlaylist {
        SourcePlaylist {
            name: name.into(),
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
            ..SourcePlaylist::default()
        }
    }

    fn src(origin: Origin, lists: Vec<SourcePlaylist>) -> Source {
        Source {
            origin,
            playlists: lists,
        }
    }

    fn ipod() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir_all(root.join("Playlists")).unwrap();
        fs::create_dir_all(root.join(FOLDER)).unwrap();
        (tmp, root)
    }

    fn file(root: &Path, base: &str, name: &str, tracks: &[&str]) {
        let mut body = String::from("#EXTM3U\n");
        for t in tracks {
            body.push_str(&ipod_line(FOLDER, t));
            body.push('\n');
        }
        fs::write(root.join(base).join(name), body).unwrap();
    }

    fn written(plan: &IpodPlan) -> Vec<(&str, Origin)> {
        plan.write
            .iter()
            .map(|f| (f.file_name.as_str(), f.origin))
            .collect()
    }

    fn ten(prefix: &str) -> Vec<String> {
        (1..=10).map(|n| format!("{prefix}/{n:02}.flac")).collect()
    }

    #[test]
    fn a_playlist_left_out_is_removed_even_when_its_source_was_not_read() {
        let (_tmp, root) = ipod();
        let dev = Device::ipod(&root, FOLDER);
        let plan = plan_device(
            &dev,
            vec![src(
                Origin::Navidrome,
                vec![pl("Gym", &["A/1.flac"]), pl("Late", &["A/2.flac"])],
            )],
        );
        apply(&on(&plan), &plan).unwrap();
        // Navidrome unreachable this time, but the selection now leaves Gym out
        let left_out =
            |o: Origin, name: &str| o == Origin::Navidrome && name.eq_ignore_ascii_case("gym");
        let plan = plan_device_with(&dev, vec![], &left_out);
        assert_eq!(plan.remove, vec!["Gym.m3u8"]);
        assert!(
            plan.owned.contains_key("Late.m3u8"),
            "the rest of the unread source is kept"
        );
    }

    #[test]
    fn remote_cache_round_trips_and_ignores_another_library() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cache.json");
        let mut cache = RemoteCache {
            library: "/music".into(),
            ..RemoteCache::default()
        };
        let mut list = pl("Late", &["A/1.flac"]);
        list.id = "nd-1".into();
        cache.put(&src(Origin::Navidrome, vec![list]));
        cache.put(&src(Origin::AudioMuse, vec![pl("Mix", &["A/2.flac"])]));
        cache.put(&src(Origin::Navidrome, vec![pl("Gym", &["A/3.flac"])]));
        cache.save_to(&path).unwrap();
        let back = RemoteCache::load_from(&path, "/music");
        assert_eq!(back.sources.len(), 2, "a second read replaces the first");
        assert_eq!(
            back.source(Origin::Navidrome).unwrap().playlists[0].name,
            "Gym"
        );
        assert_eq!(back.resolver_lists().len(), 2);
        assert!(RemoteCache::load_from(&path, "/other").sources.is_empty());
    }

    /// Previewed for one iPod, then said yes to with another plugged in.
    #[test]
    fn a_plan_for_another_player_is_not_carried_out() {
        let (_one, root) = ipod();
        let (_two, other) = ipod();
        file(&root, "Playlists", "Old.m3u8", &["A/1.flac"]);
        let mut plan = plan_ipod(&root, FOLDER, vec![]);
        plan.write.push(PlannedFile::default());
        plan.remove.push("Old.m3u8".into());
        let why = apply(&Target::ipod(&other), &plan).unwrap_err();
        assert!(why.contains("not on the player"), "{why}");
        assert!(root.join("Playlists/Old.m3u8").exists());
        assert!(!root.join(STATE).exists());
        apply(
            &Target::ipod(&root),
            &IpodPlan {
                write: vec![],
                ..plan
            },
        )
        .unwrap();
        assert!(!root.join("Playlists/Old.m3u8").exists());
    }

    #[test]
    fn stock_walkman_plans_relative_m3u_beside_its_music() {
        let tmp = tempfile::tempdir().unwrap();
        let music = tmp.path().join("MUSIC");
        fs::create_dir_all(&music).unwrap();
        // written by an older version (no record), and another tool's playlist
        fs::write(music.join("Mix.m3u8"), "#EXTM3U\nA/1.flac\n").unwrap();
        fs::write(music.join("Mine.m3u"), "#EXTM3U\nB/1.flac\n").unwrap();
        let five = ten("R")[..5].to_vec();
        fs::write(
            music.join("Other.m3u"),
            format!("#EXTM3U\n{}\n", five.join("\n")),
        )
        .unwrap();
        let five: Vec<&str> = five.iter().map(|t| t.as_str()).collect();
        let dev = Device::stock(&music);
        assert_eq!(dev.dir, "MUSIC");

        let lists = || {
            vec![
                pl("Mix", &["A\\1.flac", "A/2.flac"]),
                pl("Mine", &["C/1.flac"]),
                pl("Road", &five),
            ]
        };
        let plan = plan_device(&dev, vec![src(Origin::Library, lists())]);
        // Mine.m3u is named like a library playlist: an older copy, taken over
        assert_eq!(
            written(&plan),
            vec![("Mix.m3u", Origin::Library), ("Mine.m3u", Origin::Library)]
        );
        assert_eq!(plan.write[0].body, "#EXTM3U\nA/1.flac\nA/2.flac\n");
        assert_eq!(plan.remove, vec!["Mix.m3u8"]);
        // another tool's playlist with the same tracks blocks a duplicate
        assert!(
            plan.logs
                .iter()
                .any(|l| l.contains("already on the Walkman as /MUSIC/Other.m3u")),
            "{:?}",
            plan.logs
        );
        apply(&on(&plan), &plan).unwrap();
        assert!(music.join("Mix.m3u").is_file() && !music.join("Mix.m3u8").exists());
        assert!(music.join("Other.m3u").is_file() && !music.join("Road.m3u").exists());
        // the record sits at the volume root, outside the music folder
        assert!(tmp.path().join(STATE).is_file() && !music.join(".walkman-sync").exists());

        // an AudioMuse pull: the mix named like the library playlist is skipped,
        // and the library's files are kept though the library was not read
        let plan = plan_device(
            &dev,
            vec![src(
                Origin::AudioMuse,
                vec![pl("Mix", &["Z/1.flac"]), pl("Late", &["A/2.flac"])],
            )],
        );
        assert_eq!(written(&plan), vec![("Late.m3u", Origin::AudioMuse)]);
        assert!(plan.remove.is_empty(), "{:?}", plan.remove);
        apply(&on(&plan), &plan).unwrap();

        // the next sync keeps the mix it did not read; a playlist gone from
        // the library goes from the Walkman
        let mut next = lists();
        next.retain(|p| p.name != "Mine");
        let plan = plan_device(&dev, vec![src(Origin::Library, next)]);
        assert_eq!(plan.remove, vec!["Mine.m3u"]);
        assert!(plan.owned.contains_key("Late.m3u"));
    }

    #[test]
    fn names_fold_case_punctuation_and_audiomuse_suffixes() {
        assert_eq!(name_key("Gym – MIX.m3u8"), "gym mix");
        assert_eq!(name_key("gym_mix"), "gym mix");
        assert_eq!(name_key("Late_automatic"), name_key("Late.m3u8"));
        assert_eq!(name_key("🟠 1990s"), "1990s");
    }

    #[test]
    fn one_playlist_per_name_library_first() {
        let (_tmp, root) = ipod();
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![
                src(
                    Origin::Navidrome,
                    vec![
                        pl("Road Trip", &["A/1.flac"]),
                        pl("GYM", &["A/1.flac", "A/2.flac"]),
                        pl("Gym", &["A/1.flac"]),
                    ],
                ),
                src(
                    Origin::Library,
                    vec![pl("road trip", &["A/1.flac", "A/3.flac"])],
                ),
                src(Origin::AudioMuse, vec![pl("Late", &["A/4.flac"])]),
            ],
        );
        assert_eq!(
            written(&plan),
            vec![
                ("road trip.m3u8", Origin::Library),
                ("Late.m3u8", Origin::AudioMuse),
                ("GYM.m3u8", Origin::Navidrome)
            ],
            "{:?}",
            plan.logs
        );
        assert!(
            plan.logs
                .iter()
                .any(|l| l.contains("\"Road Trip\": skipped, same as library playlist")),
            "{:?}",
            plan.logs
        );
        let short = crate::ipod::short_path("A/1.flac");
        assert!(plan.write[0]
            .body
            .starts_with(&format!("#EXTM3U\n/iPod_Control/Music/{short}\n")));
    }

    #[test]
    fn same_tracks_under_another_name_and_empty_and_reserved() {
        let (_tmp, root) = ipod();
        let tracks = ten("A");
        let nine: Vec<&str> = tracks.iter().take(9).map(|s| s.as_str()).collect();
        let all: Vec<&str> = tracks.iter().map(|s| s.as_str()).collect();
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![
                src(Origin::Library, vec![pl("Saturday", &all)]),
                src(
                    Origin::Navidrome,
                    vec![
                        pl("Weekend", &nine),
                        pl("Two", &all[..2]),
                        pl("Empty", &[]),
                        SourcePlaylist {
                            name: "Elsewhere".into(),
                            missing: vec!["Q – gone".into()],
                            ..Default::default()
                        },
                        pl("Liked Songs", &all),
                    ],
                ),
            ],
        );
        let names: Vec<&str> = plan.write.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(names, vec!["Saturday.m3u8", "Two.m3u8"], "{:?}", plan.logs);
        // two alike playlists from one source are both kept
        let alike = plan_ipod(
            &root,
            FOLDER,
            vec![src(
                Origin::Navidrome,
                vec![pl("Daily Mix 3", &all), pl("Artist Radio 3", &all)],
            )],
        );
        assert_eq!(alike.write.len(), 2, "{:?}", alike.logs);
        let logs = plan.logs.join("\n");
        assert!(logs.contains("\"Weekend\": skipped, same as library playlist \"Saturday\" (10 track(s) there, 9 here)"), "{logs}");
        assert!(
            logs.contains("\"Empty\": skipped, empty")
                && logs.contains("\"Elsewhere\": skipped, none"),
            "{logs}"
        );
        assert!(logs.contains("Liked Songs"), "{logs}");
    }

    #[test]
    fn other_tools_files_are_kept_and_block_duplicates() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Gym.m3u8", &["A/1.flac"]);
        file(&root, FOLDER, "Liked Songs.m3u8", &["A/1.flac"]);
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![src(
                Origin::Navidrome,
                vec![pl("gym", &["A/2.flac"]), pl("Liked songs", &["A/2.flac"])],
            )],
        );
        assert!(
            plan.write.is_empty() && plan.remove.is_empty(),
            "{:?}",
            plan.logs
        );
        assert!(
            plan.logs[1].contains("already on the iPod as /Playlists/Gym.m3u8"),
            "{:?}",
            plan.logs
        );
        // reserved name, whatever the case
        assert!(plan.logs[0].contains("Liked songs"), "{:?}", plan.logs);
    }

    #[test]
    fn library_and_audiomuse_files_from_before_the_record_are_taken_over() {
        let (_tmp, root) = ipod();
        // an older sync wrote Mix.m3u; another tool wrote Mix.m3u8 (same name)
        file(&root, "Playlists", "Mix.m3u", &["A/1.flac"]);
        file(&root, "Playlists", "Mix.m3u8", &["A/2.flac"]);
        file(&root, "Playlists", "Late.m3u8", &["A/3.flac"]);
        file(&root, "Playlists", "Foreign.m3u8", &["A/9.flac"]);
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![
                src(Origin::Library, vec![pl("Mix", &["A/1.flac"])]),
                src(Origin::AudioMuse, vec![pl("Late", &["A/3.flac"])]),
            ],
        );
        assert_eq!(
            written(&plan),
            vec![
                ("Mix.m3u8", Origin::Library),
                ("Late.m3u8", Origin::AudioMuse)
            ],
            "{:?}",
            plan.logs
        );
        assert_eq!(plan.remove, vec!["Mix.m3u".to_string()]);
        let (w, r) = apply(&on(&plan), &plan).unwrap();
        assert_eq!((w, r), (1, 1)); // Late.m3u8 was already right
        assert!(root.join("Playlists/Foreign.m3u8").exists());
        assert_eq!(read_state(&root).len(), 2);
    }

    #[test]
    fn a_source_not_read_keeps_its_files_and_still_blocks() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Late.m3u8", &["A/3.flac"]);
        file(&root, "Playlists", "Gone.m3u8", &["A/4.flac"]);
        file(&root, "Playlists", "Old Nav.m3u8", &["A/5.flac"]);
        let mut owned = BTreeMap::new();
        owned.insert("Late.m3u8".to_string(), Origin::AudioMuse);
        owned.insert("Gone.m3u8".to_string(), Origin::Library);
        owned.insert("Old Nav.m3u8".to_string(), Origin::Navidrome);
        write_state(&root, &owned).unwrap();
        // library read (Gone is no longer there), AudioMuse and Navidrome not read
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![
                src(Origin::Library, vec![pl("Fresh", &["A/1.flac"])]),
                src(Origin::Navidrome, vec![pl("late_automatic", &["A/8.flac"])]),
            ],
        );
        assert_eq!(
            written(&plan),
            vec![("Fresh.m3u8", Origin::Library)],
            "{:?}",
            plan.logs
        );
        assert_eq!(
            plan.remove,
            vec!["Gone.m3u8".to_string(), "Old Nav.m3u8".to_string()]
        );
        assert_eq!(plan.owned.get("Late.m3u8"), Some(&Origin::AudioMuse));
        assert!(
            plan.logs
                .iter()
                .any(|l| l.contains("same as AudioMuse mix \"Late\"")),
            "{:?}",
            plan.logs
        );
    }

    #[test]
    fn a_library_playlist_replaces_a_navidrome_one_with_its_name() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Road Trip.m3u8", &["A/1.flac"]);
        let mut owned = BTreeMap::new();
        owned.insert("Road Trip.m3u8".to_string(), Origin::Navidrome);
        write_state(&root, &owned).unwrap();
        // Navidrome not read this time, but the library wins the name and the file
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![src(Origin::Library, vec![pl("Road Trip", &["A/2.flac"])])],
        );
        assert_eq!(
            written(&plan),
            vec![("Road Trip.m3u8", Origin::Library)],
            "{:?}",
            plan.logs
        );
        assert!(plan.remove.is_empty());
        assert_eq!(plan.owned.get("Road Trip.m3u8"), Some(&Origin::Library));
    }

    #[test]
    fn listing_groups_by_source_and_shows_changes() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Nav.m3u8", &["A/5.flac"]);
        file(
            &root,
            "Playlists",
            "Foreign.m3u8",
            &["A/9.flac", "A/8.flac"],
        );
        let mut owned = BTreeMap::new();
        owned.insert("Nav.m3u8".to_string(), Origin::Navidrome);
        write_state(&root, &owned).unwrap();
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![src(
                Origin::Library,
                vec![pl("Mix", &["A/1.flac"]), pl("Empty", &[])],
            )],
        );
        let rows = listing_rows(&plan).join("\n");
        assert!(
            rows.starts_with("On the iPod: 2 playlist(s) from Media Ferry, 1 from other tools"),
            "{rows}"
        );
        assert!(
            rows.contains("Library playlists — 1\n  Mix  1 track(s)"),
            "{rows}"
        );
        assert!(
            rows.contains("Navidrome playlists (as last pulled) — 1\n  Nav  1 track(s)"),
            "{rows}"
        );
        assert!(
            rows.contains("/Playlists/Foreign.m3u8  2 track(s)"),
            "{rows}"
        );
        assert!(
            rows.contains("Next sync changes\n  Mix.m3u8 — written"),
            "{rows}"
        );
        assert!(rows.contains("Skipped — 1"), "{rows}");
    }

    #[test]
    fn the_old_navidrome_record_is_read_and_replaced() {
        let (_tmp, root) = ipod();
        fs::create_dir_all(root.join(".walkman-sync")).unwrap();
        fs::write(
            root.join(OLD_NAVIDROME_STATE),
            r#"{"files":["Gym (Navidrome).m3u8"]}"#,
        )
        .unwrap();
        file(&root, "Playlists", "Gym (Navidrome).m3u8", &["A/1.flac"]);
        file(&root, "Playlists", "Gym.m3u", &["A/1.flac"]);
        let plan = plan_ipod(
            &root,
            FOLDER,
            vec![
                src(Origin::Library, vec![pl("Gym", &["A/1.flac"])]),
                src(Origin::Navidrome, vec![]),
            ],
        );
        assert_eq!(written(&plan), vec![("Gym.m3u8", Origin::Library)]);
        assert_eq!(
            plan.remove,
            vec!["Gym (Navidrome).m3u8".to_string(), "Gym.m3u".to_string()]
        );
        apply(&on(&plan), &plan).unwrap();
        assert!(!root.join(OLD_NAVIDROME_STATE).exists());
        assert_eq!(
            read_state(&root).into_iter().collect::<Vec<_>>(),
            vec![("Gym.m3u8".to_string(), Origin::Library)]
        );
    }

    #[test]
    fn sources_match_library_files() {
        let index = LibraryIndex::from_entries(vec![Entry {
            folder: 0,
            rel_path: "Queen/Opera/01 Night.flac".into(),
            artist: "Queen".into(),
            title: "Night".into(),
            album: String::new(),
            track_no: 1,
        }]);
        let mix = crate::audiomuse::Playlist {
            name: "Late".into(),
            tracks: vec![
                crate::audiomuse::Track {
                    artist: "Queen".into(),
                    title: "Night".into(),
                    album: String::new(),
                },
                crate::audiomuse::Track {
                    artist: "Nope".into(),
                    title: "Gone".into(),
                    album: String::new(),
                },
            ],
            ..Default::default()
        };
        let s = audiomuse_source(&[mix], &index);
        assert_eq!(
            s.playlists[0].tracks,
            vec!["Queen/Opera/01 Night.flac".to_string()]
        );
        assert_eq!(s.playlists[0].missing, vec!["Nope – Gone".to_string()]);

        let nav = crate::navidrome::Playlist {
            name: "Bus_instant".into(),
            songs: vec![crate::navidrome::Song {
                artist: "Queen".into(),
                title: "Night".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut logs = Vec::new();
        assert!(
            navidrome_source(std::slice::from_ref(&nav), &index, true, &mut logs)
                .playlists
                .is_empty()
        );
        assert_eq!(
            navidrome_source(&[nav], &index, false, &mut logs).playlists[0]
                .tracks
                .len(),
            1
        );
    }
}
