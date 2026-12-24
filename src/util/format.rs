//! Sizes, speeds, times and counts, as people read them.

use std::fmt::Display;

use super::clock;

/// `1 track`, `3 tracks`; `1 match`, `3 matches`.
pub fn plural<N: Copy + Display + PartialEq + From<u8>>(n: N, one: &str) -> String {
    format!("{n} {}", noun(n, one))
}

/// The word alone, for a number with a style of its own.
pub fn noun<N: PartialEq + From<u8>>(n: N, one: &str) -> String {
    let end = match one {
        _ if n == N::from(1) => "",
        _ if one.ends_with("ch") => "es",
        _ => "s",
    };
    format!("{one}{end}")
}

pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

pub fn human_rate(bps: f64) -> String {
    let b = bps.max(0.0);
    if b < 1024.0 {
        format!("{b:.0} B/s")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB/s", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB/s", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB/s", b / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn human_elapsed(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0s".into();
    }
    match secs.round() as u64 {
        s if s < 60 => format!("{s}s"),
        s => minutes(s),
    }
}

/// `24:10`, `1:02:03`.
pub fn minutes(s: u64) -> String {
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

pub fn human_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "estimating…".into();
    }
    match secs.round() {
        s if s < 1.0 => "<1s left".into(),
        s => format!("{} left", human_elapsed(s)),
    }
}

pub fn human_eta_display(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "estimating…".into();
    }
    let quantized = if secs < 60.0 {
        secs.round()
    } else if secs < 600.0 {
        (secs / 5.0).round() * 5.0
    } else {
        (secs / 15.0).round() * 15.0
    };
    human_eta(quantized)
}

/// `just now`, `5 min ago`, `3 h ago`, `2 days ago`, of a time in seconds since
/// 1970.
pub fn ago(at: i64) -> String {
    match clock::secs() - at {
        ..60 => "just now".into(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86_400 => format!("{} h ago", s / 3600),
        s => format!("{} ago", plural(s / 86_400, "day")),
    }
}

/// [`ago`] where there is little room: `5m ago`, `3h ago`, `2d ago`; `never`
/// for 0.
pub fn ago_short(at: f64) -> String {
    if at == 0.0 {
        return "never".into();
    }
    match clock::now().as_secs_f64() - at {
        s if s < 60.0 => "just now".into(),
        s if s < 3600.0 => format!("{}m ago", (s / 60.0) as i64),
        s if s < 86_400.0 => format!("{}h ago", (s / 3600.0) as i64),
        s => format!("{}d ago", (s / 86_400.0) as i64),
    }
}

/// Year, month and day (Howard Hinnant's `civil_from_days`).
pub fn civil(at: i64) -> (i64, i64, i64) {
    let z = at.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_as_people_do() {
        assert_eq!(plural(1u32, "track"), "1 track");
        assert_eq!(plural(0usize, "track"), "0 tracks");
        assert_eq!(plural(2u64, "match"), "2 matches");
    }

    #[test]
    fn formats_eta() {
        assert_eq!(human_eta(0.2), "<1s left");
        assert_eq!(human_eta(12.0), "12s left");
        assert_eq!(human_eta(90.0), "1:30 left");
        assert_eq!(human_eta(3661.0), "1:01:01 left");
    }

    #[test]
    fn display_eta_quantizes_above_a_minute() {
        assert_eq!(human_eta_display(12.0), "12s left");
        assert_eq!(human_eta_display(222.0), "3:40 left");
        assert_eq!(human_eta_display(3661.0), "1:01:00 left");
    }

    #[test]
    fn formats_elapsed() {
        assert_eq!(human_elapsed(0.2), "0s");
        assert_eq!(human_elapsed(12.0), "12s");
        assert_eq!(human_elapsed(90.0), "1:30");
        assert_eq!(human_elapsed(3661.0), "1:01:01");
        assert_eq!((minutes(5), minutes(1450)), ("0:05".into(), "24:10".into()));
    }

    #[test]
    fn formats_rate() {
        assert_eq!(human_rate(800.0), "800 B/s");
        assert_eq!(human_rate(12.5 * 1024.0 * 1024.0), "12.5 MB/s");
    }
    #[test]
    fn says_how_long_ago() {
        let _clock = clock::stop();
        let now = clock::secs();
        assert_eq!(ago(now + 1000), "just now", "a clock set back");
        assert_eq!(ago(now - 59), "just now");
        assert_eq!(ago(now - 480), "8 min ago");
        assert_eq!(ago(now - 7_300), "2 h ago");
        assert_eq!(ago(now - 86_400), "1 day ago");
        assert_eq!(ago(now - 3 * 86_400), "3 days ago");
        let short = |s: i64| ago_short((now - s) as f64);
        assert_eq!((short(5), short(480)), ("just now".into(), "8m ago".into()));
        assert_eq!(
            (short(7_300), short(200_000)),
            ("2h ago".into(), "2d ago".into())
        );
        assert_eq!(ago_short(0.0), "never");
    }

    #[test]
    fn knows_the_date() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(1_709_164_800), (2024, 2, 29));
    }
}
