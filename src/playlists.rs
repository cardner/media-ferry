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

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::likes::LibraryIndex;
use crate::storage;
use crate::sync::AppConfig;

/// Which source wrote each `/Playlists` file (relative to the iPod root).
pub const STATE: &str = ".walkman-sync/playlists.json";
/// The Navidrome-only record this replaces.
const OLD_NAVIDROME_STATE: &str = ".walkman-sync/navidrome.json";
/// Names other parts of the app own on the iPod.
const RESERVED: &[&str] = &["liked songs"];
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
        let dir = music.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Self { root, scan: vec![dir.clone()], dir, ext: ".m3u", ipod_folder: None, label: "Walkman" }
    }

    fn line(&self, rel: &str) -> String {
        match &self.ipod_folder {
            Some(folder) => ipod_line(folder, rel),
            None => rel.replace('\\', "/"),
        }
    }

    fn shown(&self, base: &str, name: &str) -> String {
        if base.is_empty() { format!("/{name}") } else { format!("/{base}/{name}") }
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

// ── names and tracks ───────────────────────────────────────────

pub(crate) fn file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').trim();
    if cleaned.is_empty() { "Playlist".into() } else { cleaned.to_string() }
}

fn strip_playlist_ext(name: &str) -> &str {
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
    format!("/{folder}/{}", crate::ipod::short_path(&rel.replace('\\', "/")))
}

// ── state ──────────────────────────────────────────────────────

fn read_state(root: &Path) -> BTreeMap<String, Origin> {
    let read = |rel: &str| fs::read_to_string(root.join(rel)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if let Some(v) = read(STATE) {
        return v
            .get("files")
            .and_then(|f| f.as_object())
            .map(|files| {
                files
                    .iter()
                    .filter_map(|(name, o)| Some((name.clone(), Origin::parse(o.as_str()?)?)))
                    .collect()
            })
            .unwrap_or_default();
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

fn write_state(root: &Path, owned: &BTreeMap<String, Origin>) -> std::io::Result<()> {
    let path = root.join(STATE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let files: serde_json::Map<String, Value> =
        owned.iter().map(|(n, o)| (n.clone(), Value::String(o.as_str().into()))).collect();
    let body = serde_json::json!({ "files": files });
    fs::write(path, serde_json::to_string_pretty(&body).unwrap_or_default() + "\n")?;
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

fn playlist_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && storage::is_playlist(n))
        .collect();
    names.sort();
    names
}

fn read_tracks(path: &Path) -> HashSet<String> {
    let raw = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&raw).lines().filter_map(line_key).collect()
}

/// Decide every playlist file under `<root>/Playlists`. `folder` is the
/// music folder relative to the root (`iPod_Control/Music`). Nothing is written.
pub fn plan_ipod(root: &Path, folder: &str, sources: Vec<Source>) -> IpodPlan {
    plan_device(&Device::ipod(root, folder), sources)
}

/// One plan for a player's playlists from every source read now; a source
/// not read keeps its files as they are.
pub fn plan_device(dev: &Device, sources: Vec<Source>) -> IpodPlan {
    let root = dev.root.as_path();
    let mut plan = IpodPlan { root: root.to_path_buf(), dir: dev.dir.clone(), ..IpodPlan::default() };
    let state = read_state(root);
    let owner = |file: &str| state.iter().find(|(n, _)| n.eq_ignore_ascii_case(file)).map(|(_, o)| *o);
    let read: HashSet<Origin> = sources.iter().map(|s| s.origin).collect();

    // what is on the iPod now
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut others: Vec<DeviceFile> = Vec::new();
    let mut owned_files: Vec<String> = Vec::new();
    for base in &dev.scan {
        let base = base.as_str();
        for name in playlist_files(&root.join(base)) {
            let tracks = read_tracks(&root.join(base).join(&name));
            let key = name_key(&name);
            match owner(&name).filter(|_| base == dev.dir) {
                Some(origin) => {
                    owned_files.push(name.clone());
                    if !read.contains(&origin) {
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
                None => others.push(DeviceFile { base: base.to_string(), name, key, tracks }),
            }
        }
    }

    // what the sources have
    for source in sources {
        let label = source.origin.label();
        for p in source.playlists {
            let key = name_key(&p.name);
            if RESERVED.contains(&key.as_str()) {
                plan.logs.push(format!("{label} {:?}: skipped (the likes sync writes Liked Songs)", p.name));
                continue;
            }
            if p.tracks.is_empty() {
                plan.logs.push(if p.missing.is_empty() {
                    format!("{label} {:?}: skipped, empty", p.name)
                } else {
                    format!("{label} {:?}: skipped, none of its {} track(s) are in the library", p.name, p.missing.len())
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
        if let Some(f) = others.iter().find(|f| f.key == c.key || same_tracks(&c.tracks, &f.tracks)) {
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
    used.extend(kept.iter().filter_map(|k| k.file.as_ref()).map(|f| f.to_lowercase()));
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
        plan.listing.push(Listed { file_name: file_name.clone(), origin: k.origin, tracks: k.matched });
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
    plan.listing.sort_by(|a, b| a.origin.cmp(&b.origin).then(a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase())));
    plan.others = others.iter().map(|f| (dev.shown(&f.base, &f.name), f.tracks.len())).collect();
    let keep: HashSet<String> = plan.owned.keys().map(|f| f.to_lowercase()).collect();
    plan.remove = owned_files.into_iter().filter(|f| !keep.contains(&f.to_lowercase())).collect();
    plan.remove.sort();
    plan.remove.dedup();
    plan
}

/// Rows for a preview or a log: what is written and removed, then why
/// playlists were skipped.
pub fn summary(plan: &IpodPlan) -> Vec<String> {
    let mut rows = Vec::new();
    for f in &plan.write {
        let mut line = format!("{} — {} track(s) ({})", f.file_name, f.matched, f.origin.label());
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

/// The Playlists screen: what the iPod holds by source, what the next sync
/// changes, and what it skips.
pub fn listing_rows(plan: &IpodPlan) -> Vec<String> {
    let mut rows = vec![format!(
        "On the iPod: {} playlist(s) from Walkman Sync, {} from other tools",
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
            rows.push(format!("  {}  {} track(s)", strip_playlist_ext(&l.file_name), l.tracks));
        }
    }
    if !plan.others.is_empty() {
        rows.push(String::new());
        rows.push(format!("Other tools (left as they are) — {}", plan.others.len()));
        for (path, n) in &plan.others {
            rows.push(format!("  {path}  {n} track(s)"));
        }
    }
    let changed: Vec<&PlannedFile> = plan
        .write
        .iter()
        .filter(|f| fs::read_to_string(plan.root.join(&plan.dir).join(&f.file_name)).ok().as_deref() != Some(f.body.as_str()))
        .collect();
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
    let (root, folder) = ipod_target(config)?;
    let index = LibraryIndex::from_catalog(&config.source_dir());
    let mut notes = Vec::new();
    let sources = if index.entries.is_empty() {
        notes.push("The library is not indexed yet (Index library first): library playlists shown as on the iPod".to_string());
        Vec::new()
    } else {
        match chosen_library_source(config, &index) {
            Some(s) => vec![s],
            None => {
                notes.push("Playlist folder not reachable: library playlists shown as on the iPod".to_string());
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
pub fn apply(plan: &IpodPlan) -> Result<(usize, usize), String> {
    let dir = plan.root.join(&plan.dir);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut written = 0usize;
    for f in &plan.write {
        let path = dir.join(&f.file_name);
        if fs::read_to_string(&path).ok().as_deref() == Some(f.body.as_str()) {
            continue;
        }
        storage::write_text(&path.to_string_lossy(), &f.body).map_err(|e| format!("{}: {e}", path.display()))?;
        written += 1;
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

// ── sources ────────────────────────────────────────────────────

/// Library playlists (`playlist_dir`, Liked Songs excluded). None when the
/// folder cannot be read, so their files on the iPod are kept.
pub fn library_source(playlist_dir: &str, source_dir: &str, index: &LibraryIndex) -> Option<Source> {
    if playlist_dir.is_empty() || !Path::new(playlist_dir).is_dir() {
        return None;
    }
    let playlists = crate::sync::library_playlist_files(playlist_dir)
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .map(|n| strip_playlist_ext(&n.to_string_lossy()).to_string())
                .unwrap_or_default();
            let mut p = SourcePlaylist { name, ..SourcePlaylist::default() };
            for rel in crate::sync::playlist_tracks(&path, source_dir) {
                let found = index
                    .by_rel_path(&rel)
                    .map(|e| e.rel_path.clone())
                    .or_else(|| Path::new(source_dir).join(&rel).is_file().then(|| rel.clone()));
                match found {
                    Some(r) => p.tracks.push(r.replace('\\', "/")),
                    None => p.missing.push(rel),
                }
            }
            p
        })
        .collect();
    Some(Source { origin: Origin::Library, playlists })
}

/// The library playlists chosen for the active player (all of them unless its
/// selection leaves some out). A playlist left out is not offered, so the plan
/// removes the copy this app wrote earlier.
pub fn chosen_library_source(config: &AppConfig, index: &LibraryIndex) -> Option<Source> {
    let mut source = library_source(&config.playlist_dir(), &config.source_dir(), index)?;
    let sel = config.selection();
    source.playlists.retain(|p| sel.wants_library_playlist(&p.name));
    Some(source)
}

/// AudioMuse mixes, matched to library files by artist and title.
pub fn audiomuse_source(mixes: &[crate::audiomuse::Playlist], index: &LibraryIndex) -> Source {
    let playlists = mixes
        .iter()
        .map(|mix| {
            let mut p = SourcePlaylist { name: mix.name.clone(), ..SourcePlaylist::default() };
            for t in &mix.tracks {
                match index.resolve(&t.artist, &t.title) {
                    Some(e) => p.tracks.push(e.rel_path.replace('\\', "/")),
                    None => p.missing.push(format!("{} – {}", t.artist, t.title)),
                }
            }
            p
        })
        .collect();
    Source { origin: Origin::AudioMuse, playlists }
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
            logs.push(format!("Navidrome playlist {:?}: skipped (an AudioMuse mix; the AudioMuse pull writes it)", list.name));
            continue;
        }
        let mut p = SourcePlaylist { name: list.name.clone(), ..SourcePlaylist::default() };
        for song in &list.songs {
            match crate::navidrome::match_song(index, song) {
                Some(e) => p.tracks.push(e.rel_path.replace('\\', "/")),
                None => p.missing.push(format!("{} – {}", song.artist, song.title)),
            }
        }
        out.push(p);
    }
    Source { origin: Origin::Navidrome, playlists: out }
}

// ── sync step ──────────────────────────────────────────────────

/// The iPod and its music folder, when the active player is a connected iPod.
pub fn ipod_target(config: &AppConfig) -> Option<(PathBuf, String)> {
    if !config.is_ipod() {
        return None;
    }
    let dest = if config.dest_is_connected() { config.dest_drive() } else { config.internal_drive() };
    crate::sync::ipod_layout(&dest)
}

/// Sync library, before the plan is made: library playlists and (when set
/// up) Navidrome playlists, so their tracks join the copy. AudioMuse mixes
/// already on the iPod are kept as they are.
pub fn sync_step(config: &AppConfig, progress: &mut dyn FnMut(&str)) -> Vec<String> {
    let Some((root, folder)) = ipod_target(config) else { return Vec::new() };
    let mut logs = vec!["Playlists:".to_string()];
    let index = LibraryIndex::from_catalog(&config.source_dir());
    if index.entries.is_empty() {
        logs.push("  the library is not indexed yet (Index library first); playlists on the iPod kept".into());
        return logs;
    }
    let mut notes = Vec::new();
    let mut sources = Vec::new();
    match chosen_library_source(config, &index) {
        Some(s) => sources.push(s),
        None => notes.push("playlist folder not reachable; library playlists on the iPod kept".to_string()),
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
        match crate::navidrome::fetch(&config.credentials, progress) {
            Ok(lists) => {
                sources.push(navidrome_source(&lists, &index, config.credentials.audiomuse_ready(), &mut notes))
            }
            Err(e) => notes.push(format!("{e}; Navidrome playlists on the iPod kept")),
        }
    }
    let plan = plan_ipod(&root, &folder, sources);
    match apply(&plan) {
        Ok((written, removed)) => logs.push(format!(
            "  {} playlist(s): {written} written, {} unchanged, {removed} removed",
            plan.owned.len(),
            plan.write.len() - written
        )),
        Err(e) => logs.push(format!("  {e}")),
    }
    logs.extend(notes.into_iter().map(|l| format!("  {l}")));
    logs.extend(summary(&plan).into_iter().map(|l| format!("  {l}")));
    logs
}

/// A stock Walkman's playlists (its music folder), when one is connected.
pub fn stock_device(config: &AppConfig) -> Option<Device> {
    if !config.is_stock() {
        return None;
    }
    let dest = if config.dest_is_connected() { config.dest_drive() } else { config.internal_drive() };
    if dest.is_empty() || storage::is_remote(&dest) || !Path::new(&dest).is_dir() {
        return None;
    }
    Some(Device::stock(Path::new(&dest)))
}

/// The library playlists as the sync planned them: only tracks being
/// synced, as paths under the music folder.
pub fn synced_library_source(plan: &crate::sync::LibraryPlan) -> Source {
    let playlists = plan
        .playlist
        .iter()
        .map(|(name, tracks)| SourcePlaylist {
            name: strip_playlist_ext(name).to_string(),
            tracks: tracks.iter().map(|t| t.replace('\\', "/")).collect(),
            missing: Vec::new(),
        })
        .collect();
    Source { origin: Origin::Library, playlists }
}

/// Sync on a stock Walkman, after the copy: the library playlists by the
/// shared plan. AudioMuse's mixes are kept as they are.
pub fn stock_sync_step(dev: &Device, plan: &crate::sync::LibraryPlan) -> Vec<String> {
    let plan = plan_device(dev, vec![synced_library_source(plan)]);
    let mut logs = vec!["Playlists:".to_string()];
    match apply(&plan) {
        Ok((written, removed)) => logs.push(format!(
            "  {} playlist(s): {written} written, {} unchanged, {removed} removed",
            plan.owned.len(),
            plan.write.len() - written
        )),
        Err(e) => logs.push(format!("  {e}")),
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
    let index = LibraryIndex::from_catalog(&config.source_dir());
    if index.entries.is_empty() {
        pulled.error = "The library is not indexed yet (Index library first); playlists on the iPod kept".into();
        return pulled;
    }
    let mut sources = Vec::new();
    let mut notes = Vec::new();
    match chosen_library_source(config, &index) {
        Some(s) => {
            pulled.rows.push(format!("Library: {} playlist(s)", s.playlists.len()));
            sources.push(s);
        }
        None => pulled.rows.push("Library: playlist folder not reachable; its playlists on the iPod kept".into()),
    }
    if crate::audiomuse::configured(config) {
        progress("Fetching AudioMuse mixes…");
        match crate::audiomuse::fetch_mixes(config) {
            Ok(mixes) => {
                pulled.rows.push(format!("AudioMuse: {} mix(es)", mixes.len()));
                sources.push(audiomuse_source(&mixes, &index));
            }
            Err(e) => pulled.rows.push(format!("{e}; its mixes on the iPod kept")),
        }
    }
    if crate::navidrome::configured(config) {
        match crate::navidrome::fetch(&config.credentials, progress) {
            Ok(lists) => {
                pulled.rows.push(format!("Navidrome: {} playlist(s)", lists.len()));
                sources.push(navidrome_source(&lists, &index, config.credentials.audiomuse_ready(), &mut notes));
            }
            Err(e) => pulled.rows.push(format!("{e}; its playlists on the iPod kept")),
        }
    }
    pulled.plan = plan_ipod(&root, &folder, sources);
    pulled.rows.push(String::new());
    pulled.rows.extend(notes);
    pulled.rows.extend(summary(&pulled.plan));
    pulled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::likes::Entry;

    const FOLDER: &str = "iPod_Control/Music";

    fn pl(name: &str, tracks: &[&str]) -> SourcePlaylist {
        SourcePlaylist { name: name.into(), tracks: tracks.iter().map(|t| t.to_string()).collect(), missing: Vec::new() }
    }

    fn src(origin: Origin, lists: Vec<SourcePlaylist>) -> Source {
        Source { origin, playlists: lists }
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
        plan.write.iter().map(|f| (f.file_name.as_str(), f.origin)).collect()
    }

    fn ten(prefix: &str) -> Vec<String> {
        (1..=10).map(|n| format!("{prefix}/{n:02}.flac")).collect()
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
        fs::write(music.join("Other.m3u"), format!("#EXTM3U\n{}\n", five.join("\n"))).unwrap();
        let five: Vec<&str> = five.iter().map(|t| t.as_str()).collect();
        let dev = Device::stock(&music);
        assert_eq!(dev.dir, "MUSIC");

        let lists = || vec![pl("Mix", &["A\\1.flac", "A/2.flac"]), pl("Mine", &["C/1.flac"]), pl("Road", &five)];
        let plan = plan_device(&dev, vec![src(Origin::Library, lists())]);
        // Mine.m3u is named like a library playlist: an older copy, taken over
        assert_eq!(written(&plan), vec![("Mix.m3u", Origin::Library), ("Mine.m3u", Origin::Library)]);
        assert_eq!(plan.write[0].body, "#EXTM3U\nA/1.flac\nA/2.flac\n");
        assert_eq!(plan.remove, vec!["Mix.m3u8"]);
        // another tool's playlist with the same tracks blocks a duplicate
        assert!(plan.logs.iter().any(|l| l.contains("already on the Walkman as /MUSIC/Other.m3u")), "{:?}", plan.logs);
        apply(&plan).unwrap();
        assert!(music.join("Mix.m3u").is_file() && !music.join("Mix.m3u8").exists());
        assert!(music.join("Other.m3u").is_file() && !music.join("Road.m3u").exists());
        // the record sits at the volume root, outside the music folder
        assert!(tmp.path().join(STATE).is_file() && !music.join(".walkman-sync").exists());

        // an AudioMuse pull: the mix named like the library playlist is skipped,
        // and the library's files are kept though the library was not read
        let plan = plan_device(&dev, vec![src(Origin::AudioMuse, vec![pl("Mix", &["Z/1.flac"]), pl("Late", &["A/2.flac"])])]);
        assert_eq!(written(&plan), vec![("Late.m3u", Origin::AudioMuse)]);
        assert!(plan.remove.is_empty(), "{:?}", plan.remove);
        apply(&plan).unwrap();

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
                src(Origin::Navidrome, vec![pl("Road Trip", &["A/1.flac"]), pl("GYM", &["A/1.flac", "A/2.flac"]), pl("Gym", &["A/1.flac"])]),
                src(Origin::Library, vec![pl("road trip", &["A/1.flac", "A/3.flac"])]),
                src(Origin::AudioMuse, vec![pl("Late", &["A/4.flac"])]),
            ],
        );
        assert_eq!(
            written(&plan),
            vec![("road trip.m3u8", Origin::Library), ("Late.m3u8", Origin::AudioMuse), ("GYM.m3u8", Origin::Navidrome)],
            "{:?}",
            plan.logs
        );
        assert!(plan.logs.iter().any(|l| l.contains("\"Road Trip\": skipped, same as library playlist")), "{:?}", plan.logs);
        let short = crate::ipod::short_path("A/1.flac");
        assert!(plan.write[0].body.starts_with(&format!("#EXTM3U\n/iPod_Control/Music/{short}\n")));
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
                        SourcePlaylist { name: "Elsewhere".into(), missing: vec!["Q – gone".into()], ..Default::default() },
                        pl("Liked Songs", &all),
                    ],
                ),
            ],
        );
        let names: Vec<&str> = plan.write.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(names, vec!["Saturday.m3u8", "Two.m3u8"], "{:?}", plan.logs);
        // two alike playlists from one source are both kept
        let alike = plan_ipod(&root, FOLDER, vec![src(Origin::Navidrome, vec![pl("Daily Mix 3", &all), pl("Artist Radio 3", &all)])]);
        assert_eq!(alike.write.len(), 2, "{:?}", alike.logs);
        let logs = plan.logs.join("\n");
        assert!(logs.contains("\"Weekend\": skipped, same as library playlist \"Saturday\" (10 track(s) there, 9 here)"), "{logs}");
        assert!(logs.contains("\"Empty\": skipped, empty") && logs.contains("\"Elsewhere\": skipped, none"), "{logs}");
        assert!(logs.contains("Liked Songs"), "{logs}");
    }

    #[test]
    fn other_tools_files_are_kept_and_block_duplicates() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Gym.m3u8", &["A/1.flac"]);
        file(&root, FOLDER, "Liked Songs.m3u8", &["A/1.flac"]);
        let plan = plan_ipod(&root, FOLDER, vec![src(Origin::Navidrome, vec![pl("gym", &["A/2.flac"]), pl("Liked songs", &["A/2.flac"])])]);
        assert!(plan.write.is_empty() && plan.remove.is_empty(), "{:?}", plan.logs);
        assert!(plan.logs[1].contains("already on the iPod as /Playlists/Gym.m3u8"), "{:?}", plan.logs);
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
            vec![src(Origin::Library, vec![pl("Mix", &["A/1.flac"])]), src(Origin::AudioMuse, vec![pl("Late", &["A/3.flac"])])],
        );
        assert_eq!(written(&plan), vec![("Mix.m3u8", Origin::Library), ("Late.m3u8", Origin::AudioMuse)], "{:?}", plan.logs);
        assert_eq!(plan.remove, vec!["Mix.m3u".to_string()]);
        let (w, r) = apply(&plan).unwrap();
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
            vec![src(Origin::Library, vec![pl("Fresh", &["A/1.flac"])]), src(Origin::Navidrome, vec![pl("late_automatic", &["A/8.flac"])])],
        );
        assert_eq!(written(&plan), vec![("Fresh.m3u8", Origin::Library)], "{:?}", plan.logs);
        assert_eq!(plan.remove, vec!["Gone.m3u8".to_string(), "Old Nav.m3u8".to_string()]);
        assert_eq!(plan.owned.get("Late.m3u8"), Some(&Origin::AudioMuse));
        assert!(plan.logs.iter().any(|l| l.contains("same as AudioMuse mix \"Late\"")), "{:?}", plan.logs);
    }

    #[test]
    fn a_library_playlist_replaces_a_navidrome_one_with_its_name() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Road Trip.m3u8", &["A/1.flac"]);
        let mut owned = BTreeMap::new();
        owned.insert("Road Trip.m3u8".to_string(), Origin::Navidrome);
        write_state(&root, &owned).unwrap();
        // Navidrome not read this time, but the library wins the name and the file
        let plan = plan_ipod(&root, FOLDER, vec![src(Origin::Library, vec![pl("Road Trip", &["A/2.flac"])])]);
        assert_eq!(written(&plan), vec![("Road Trip.m3u8", Origin::Library)], "{:?}", plan.logs);
        assert!(plan.remove.is_empty());
        assert_eq!(plan.owned.get("Road Trip.m3u8"), Some(&Origin::Library));
    }

    #[test]
    fn listing_groups_by_source_and_shows_changes() {
        let (_tmp, root) = ipod();
        file(&root, "Playlists", "Nav.m3u8", &["A/5.flac"]);
        file(&root, "Playlists", "Foreign.m3u8", &["A/9.flac", "A/8.flac"]);
        let mut owned = BTreeMap::new();
        owned.insert("Nav.m3u8".to_string(), Origin::Navidrome);
        write_state(&root, &owned).unwrap();
        let plan = plan_ipod(&root, FOLDER, vec![src(Origin::Library, vec![pl("Mix", &["A/1.flac"]), pl("Empty", &[])])]);
        let rows = listing_rows(&plan).join("\n");
        assert!(rows.starts_with("On the iPod: 2 playlist(s) from Walkman Sync, 1 from other tools"), "{rows}");
        assert!(rows.contains("Library playlists — 1\n  Mix  1 track(s)"), "{rows}");
        assert!(rows.contains("Navidrome playlists (as last pulled) — 1\n  Nav  1 track(s)"), "{rows}");
        assert!(rows.contains("/Playlists/Foreign.m3u8  2 track(s)"), "{rows}");
        assert!(rows.contains("Next sync changes\n  Mix.m3u8 — written"), "{rows}");
        assert!(rows.contains("Skipped — 1"), "{rows}");
    }

    #[test]
    fn the_old_navidrome_record_is_read_and_replaced() {
        let (_tmp, root) = ipod();
        fs::create_dir_all(root.join(".walkman-sync")).unwrap();
        fs::write(root.join(OLD_NAVIDROME_STATE), r#"{"files":["Gym (Navidrome).m3u8"]}"#).unwrap();
        file(&root, "Playlists", "Gym (Navidrome).m3u8", &["A/1.flac"]);
        file(&root, "Playlists", "Gym.m3u", &["A/1.flac"]);
        let plan = plan_ipod(&root, FOLDER, vec![src(Origin::Library, vec![pl("Gym", &["A/1.flac"])]), src(Origin::Navidrome, vec![])]);
        assert_eq!(written(&plan), vec![("Gym.m3u8", Origin::Library)]);
        assert_eq!(plan.remove, vec!["Gym (Navidrome).m3u8".to_string(), "Gym.m3u".to_string()]);
        apply(&plan).unwrap();
        assert!(!root.join(OLD_NAVIDROME_STATE).exists());
        assert_eq!(read_state(&root).into_iter().collect::<Vec<_>>(), vec![("Gym.m3u8".to_string(), Origin::Library)]);
    }

    #[test]
    fn sources_match_library_files() {
        let index = LibraryIndex::from_entries(
            "/lib",
            vec![Entry { rel_path: "Queen/Opera/01 Night.flac".into(), artist: "Queen".into(), title: "Night".into(), album: String::new(), track_no: 1 }],
        );
        let mix = crate::audiomuse::Playlist {
            name: "Late".into(),
            tracks: vec![
                crate::audiomuse::Track { artist: "Queen".into(), title: "Night".into(), album: String::new() },
                crate::audiomuse::Track { artist: "Nope".into(), title: "Gone".into(), album: String::new() },
            ],
            ..Default::default()
        };
        let s = audiomuse_source(&[mix], &index);
        assert_eq!(s.playlists[0].tracks, vec!["Queen/Opera/01 Night.flac".to_string()]);
        assert_eq!(s.playlists[0].missing, vec!["Nope – Gone".to_string()]);

        let nav = crate::navidrome::Playlist {
            name: "Bus_instant".into(),
            songs: vec![crate::navidrome::Song { artist: "Queen".into(), title: "Night".into(), ..Default::default() }],
            ..Default::default()
        };
        let mut logs = Vec::new();
        assert!(navidrome_source(&[nav.clone()], &index, true, &mut logs).playlists.is_empty());
        assert_eq!(navidrome_source(&[nav], &index, false, &mut logs).playlists[0].tracks.len(), 1);
    }
}
