//! The `.scrobbler.log` format, in which players log what was played.

#[derive(Clone, Debug)]
pub struct ScrobbleEntry {
    pub artist: String,
    pub album: String,
    pub track: String,
    pub track_number: String,
    pub duration_secs: u32,
    pub timestamp: i64,
    pub source_flag: String,
    pub mbid: String,
}

pub fn parse_scrobbler_log(text: &str) -> (Vec<String>, Vec<ScrobbleEntry>) {
    let mut header = Vec::new();
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') {
            header.push(line.to_string());
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 7 {
            continue;
        }
        entries.push(ScrobbleEntry {
            artist: parts[0].to_string(),
            album: parts[1].to_string(),
            track: parts[2].to_string(),
            track_number: parts[3].to_string(),
            duration_secs: parts[4].trim().parse().unwrap_or(0),
            timestamp: parts[6].trim().parse().unwrap_or(0),
            source_flag: parts.get(5).copied().unwrap_or("L").to_string(),
            mbid: parts
                .get(7)
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
        });
    }
    (header, entries)
}

pub fn is_uploadable_scrobble(entry: &ScrobbleEntry) -> bool {
    entry.source_flag.eq_ignore_ascii_case("L")
        && !entry.artist.trim().is_empty()
        && !entry.track.trim().is_empty()
        && entry.timestamp != 0
}

pub fn count_uploadable_scrobbles(text: &str) -> usize {
    let (_, entries) = parse_scrobbler_log(text);
    entries
        .iter()
        .filter(|entry| is_uploadable_scrobble(entry))
        .count()
}

pub(crate) fn scrobble_log_body(header: &[String], entries: &[ScrobbleEntry]) -> String {
    let mut body = header.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    for entry in entries {
        let duration = if entry.duration_secs > 0 {
            entry.duration_secs.to_string()
        } else {
            String::new()
        };
        let mut line = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            entry.artist,
            entry.album,
            entry.track,
            entry.track_number,
            duration,
            entry.source_flag,
            entry.timestamp
        );
        if !entry.mbid.is_empty() {
            line.push('\t');
            line.push_str(&entry.mbid);
        }
        body.push_str(&line);
        body.push('\n');
    }
    body
}

/// The `#CLIENT/` line of a scrobbler log header (`RepriseOS`, `Rockbox ipod6g …`).
pub fn log_client(header: &[String]) -> Option<&str> {
    header
        .iter()
        .find_map(|line| line.strip_prefix("#CLIENT/"))
        .map(str::trim)
        .filter(|c| !c.is_empty())
}

/// `#TZ/UNKNOWN`: the player wrote its clock time, which may be local rather than UTC.
pub fn log_time_zone_unknown(header: &[String]) -> bool {
    header
        .iter()
        .filter_map(|line| line.strip_prefix("#TZ/"))
        .any(|tz| tz.trim().eq_ignore_ascii_case("UNKNOWN"))
}
