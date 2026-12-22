//! Forgiving XML for feeds and OPML: wrong encodings, bare `&`, tags left
//! open and dates in any of the ways feeds write them.

use quick_xml::events::BytesStart;
use quick_xml::Reader;

/// The document as text. UTF-8 unless it says otherwise; Latin-1 and UTF-16
/// are the others feeds use.
pub fn to_text(bytes: &[u8]) -> String {
    let wide = |b: &[u8], read: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = b.chunks_exact(2).map(|c| read([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => return wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => return wide(rest, u16::from_be_bytes),
        _ => {}
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim_start_matches('\u{feff}').to_string(),
        Err(_) => {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).to_lowercase();
            if head.contains("iso-8859-1") || head.contains("windows-1252") {
                bytes.iter().map(|b| char::from(*b)).collect()
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }
}

pub fn reader(text: &str) -> Reader<&[u8]> {
    let mut reader = Reader::from_str(text);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.allow_unmatched_ends = true;
    config.allow_dangling_amp = true;
    reader
}

/// The tag's name with its prefix, in lower case.
pub fn name(tag: &BytesStart) -> String {
    String::from_utf8_lossy(tag.name().as_ref()).to_ascii_lowercase()
}

pub struct Attributes(Vec<(String, String)>);

impl Attributes {
    /// Empty when the tag does not have it.
    pub fn get(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    }
}

pub fn attributes(tag: &BytesStart) -> Attributes {
    Attributes(
        tag.html_attributes()
            .with_checks(false)
            .flatten()
            .map(|a| {
                (
                    String::from_utf8_lossy(a.key.as_ref()).to_ascii_lowercase(),
                    // an address with a bare & is not valid XML, but means itself
                    super::decode_entities(&String::from_utf8_lossy(&a.value)),
                )
            })
            .collect(),
    )
}

/// `Tue, 03 Nov 2026 06:00:00 GMT` or `2026-11-03T06:00:00Z`, and the ways
/// feeds get them wrong, as unix seconds.
pub fn date(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.get(..4)?.bytes().all(|b| b.is_ascii_digit()) && text.as_bytes().get(4) == Some(&b'-') {
        return iso_date(text);
    }
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut day, mut month, mut year, mut secs, mut zone) = (None, None, None, 0, 0);
    let mut after_time = false;
    for word in text.split([' ', ',', '-']).filter(|w| !w.is_empty()) {
        if word.contains(':') {
            secs = clock(word)?;
            after_time = true;
        } else if let (true, Some(offset)) = (after_time, word.strip_prefix('+')) {
            zone = offset_secs(offset)?;
        } else if let Ok(n) = word.parse::<i64>() {
            if after_time && word.len() == 4 && year.is_some() {
                // the - of -0500 was split away
                zone = -offset_secs(word)?;
            } else if word.len() <= 2 && day.is_none() {
                day = Some(n);
            } else if year.is_none() {
                year = Some(if n < 70 {
                    n + 2000
                } else if n < 100 {
                    n + 1900
                } else {
                    n
                });
            }
        } else {
            let lower = word.to_ascii_lowercase();
            if after_time {
                zone = match lower.as_str() {
                    "edt" => -4,
                    "est" | "cdt" => -5,
                    "cst" | "mdt" => -6,
                    "mst" | "pdt" => -7,
                    "pst" => -8,
                    _ => 0,
                } * 3600;
            } else if month.is_none() {
                month = MONTHS
                    .iter()
                    .position(|m| lower.starts_with(m))
                    .map(|i| i as i64 + 1);
            }
        }
    }
    days(year?, month?, day?).map(|d| d * 86_400 + secs - zone)
}

fn iso_date(text: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| text.get(r)?.parse::<i64>().ok();
    let start = days(num(0..4)?, num(5..7)?, num(8..10)?)? * 86_400;
    let rest = text.get(11..).unwrap_or("");
    let at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (time, zone) = rest.split_at(at);
    let secs = if time.is_empty() { 0 } else { clock(time)? };
    let offset = match zone.as_bytes().first() {
        Some(b'+') => offset_secs(&zone[1..])?,
        Some(b'-') => -offset_secs(&zone[1..])?,
        _ => 0,
    };
    Some(start + secs - offset)
}

fn clock(text: &str) -> Option<i64> {
    let mut parts = text.trim().split(':');
    let mut next = |max: i64| -> Option<i64> {
        let part = parts.next().unwrap_or("0");
        let n = part.split('.').next()?.parse::<i64>().ok()?;
        (0..=max).contains(&n).then_some(n)
    };
    // 24:00 is written for midnight
    Some(next(24)? % 24 * 3600 + next(59)? * 60 + next(60)?)
}

fn offset_secs(text: &str) -> Option<i64> {
    let digits: String = text.chars().filter(|c| *c != ':').collect();
    let n: i64 = digits.parse().ok()?;
    Some(match digits.len() {
        1 | 2 => n * 3600,
        _ => n / 100 * 3600 + n % 100 * 60,
    })
}

/// Days from 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1900..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let of_era = y - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    Some(era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dates_as_feeds_write_them() {
        let six = 1_793_685_600; // 2026-11-03 06:00 UTC
        for text in [
            "Tue, 03 Nov 2026 06:00:00 GMT",
            "Tue, 3 Nov 2026 06:00:00 +0000",
            "Tue, 03 Nov 2026 01:00:00 -0500",
            "Tue, 03 Nov 2026 01:00:00 EST",
            "Tuesday, 03 November 2026 11:30 +0530",
            "Wed, 03 Nov 26 06:00:00 Z",
            "Nov 3, 2026 06:00:00",
            "2026-11-03T06:00:00Z",
            "2026-11-03T06:00:00.250Z",
            "2026-11-03 07:00:00+01:00",
            "2026-11-03T01:00:00-0500",
        ] {
            assert_eq!(date(text), Some(six), "{text}");
        }
        assert_eq!(date("2026-11-03"), Some(six - 6 * 3600));
        assert_eq!(date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(date("29 Feb 2024 00:00:00 GMT"), Some(1_709_164_800));
        for text in [
            "",
            "soon",
            "é é é",
            "2026-13-03T00:00:00Z",
            "03 Nov",
            "é2026-11",
        ] {
            assert_eq!(date(text), None, "{text}");
        }
    }
}
