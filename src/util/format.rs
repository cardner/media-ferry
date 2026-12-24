//! Sizes, speeds, times and counts, as people read them.

use std::fmt::Display;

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
    let s = secs.round() as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    }
}

pub fn human_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "estimating…".into();
    }
    let s = secs.round() as u64;
    if s < 1 {
        "<1s left".into()
    } else if s < 60 {
        format!("{s}s left")
    } else if s < 3600 {
        format!("{}:{:02} left", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02} left", s / 3600, (s / 60) % 60, s % 60)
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
    }

    #[test]
    fn formats_rate() {
        assert_eq!(human_rate(800.0), "800 B/s");
        assert_eq!(human_rate(12.5 * 1024.0 * 1024.0), "12.5 MB/s");
    }
}
