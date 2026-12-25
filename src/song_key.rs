//! Which song an artist and a title name, whatever the spelling: the keys that
//! likes, play counts and playlists are matched by.

use regex::Regex;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Between the artist and the title in a key.
pub(crate) const UNIT: char = '\u{241F}';

/// The song a key stands for.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TrackMeta {
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub when: i64,
}

fn base(value: &str) -> String {
    let punct: Vec<(char, char)> = [
        ('‘', '\''),
        ('’', '\''),
        ('‛', '\''),
        ('′', '\''),
        ('“', '"'),
        ('”', '"'),
        ('‐', '-'),
        ('‑', '-'),
        ('‒', '-'),
        ('–', '-'),
        ('—', '-'),
        ('―', '-'),
        ('−', '-'),
        ('\u{00a0}', ' '),
        ('\u{200b}', '\0'),
    ]
    .into_iter()
    .collect();
    let nfkc: String = value.nfkc().collect();
    let mapped: String = nfkc
        .chars()
        .filter(|c| !unicodedata_combining(*c))
        .map(|c| {
            punct
                .iter()
                .find(|(from, _)| *from == c)
                .map(|(_, to)| *to)
                .unwrap_or(c)
        })
        .filter(|c| *c != '\0')
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unicodedata_combining(c: char) -> bool {
    unicode_normalization::char::canonical_combining_class(c) != 0
}

// Compiled once: these run for every library track when an index is built.
fn track_no_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{1,3}(?:[-.]\d{1,3})?(?:\s*[-._]\s*|\s+)(\S.*)$").expect("valid regex")
    })
}

/// A file-name title without its leading track number ("01 Song",
/// "2-03 Song", "06_Song" → "Song"); None when it has none.
pub(crate) fn strip_leading_track_no(title: &str) -> Option<&str> {
    track_no_re()
        .captures(title.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
}

fn noise_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?ix)\s*[\(\[\-–—]\s*(
        \d{4}\s+)?(re-?master(ed)?(\s+\d{4})?
        | remaster
        | explicit(\s+version)?
        | clean(\s+version)?
        | album\s+version
        | single\s+version
        | original\s+version
        | bonus\s+track
        | deluxe(\s+edition)?
        | expanded(\s+edition)?
        | anniversary(\s+edition)?
        | mono | stereo
        | \d{4}\s+(stereo\s+|mono\s+)?mix
        | (stereo|mono)\s+mix(\s+\d{4})?
    )\s*[\)\]]?\s*$",
        )
        .expect("noise")
    })
}

fn feat_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s*[\(\[]?\s*(feat\.?|ft\.?|featuring|with)\s+[^\)\]]*[\)\]]?\s*$")
            .expect("feat")
    })
}

fn multi_artist_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*(?:;|/|\bvs\.?\b|\band\b|&|,)\s*").expect("multi"))
}

pub fn norm_title(value: &str) -> String {
    let noise = noise_re();
    let feat = feat_re();
    let mut text = base(value);
    for _ in 0..3 {
        let stripped = feat
            .replace(&noise.replace(&text, ""), "")
            .trim()
            .to_string();
        if stripped == text {
            break;
        }
        text = if stripped.is_empty() { text } else { stripped };
    }
    text.to_lowercase()
}

pub fn norm_artist(value: &str) -> String {
    feat_re().replace(&base(value), "").trim().to_lowercase()
}

pub fn primary_artist(value: &str) -> String {
    let n = norm_artist(value);
    multi_artist_re()
        .splitn(&n, 2)
        .next()
        .unwrap_or(&n)
        .trim()
        .to_string()
}

pub fn track_key(artist: &str, title: &str) -> String {
    format!("{}{UNIT}{}", norm_artist(artist), norm_title(title))
}

pub fn loose_key(artist: &str, title: &str) -> String {
    format!("{}{UNIT}{}", primary_artist(artist), norm_title(title))
}

pub fn split_key(key: &str) -> (String, String) {
    match key.split_once(UNIT) {
        Some((a, t)) => (a.to_string(), t.to_string()),
        None => (key.to_string(), String::new()),
    }
}

pub fn artist_candidates(value: &str) -> Vec<String> {
    let full = norm_artist(value);
    let mut seen = Vec::new();
    if !full.is_empty() {
        seen.push(full.clone());
    }
    for part in multi_artist_re().split(&full) {
        let part = part.trim();
        if !part.is_empty() && !seen.iter().any(|s| s == part) {
            seen.push(part.to_string());
        }
    }
    let raw = base(value).to_lowercase();
    if !raw.is_empty() && !seen.contains(&raw) {
        seen.push(raw);
    }
    seen
}
