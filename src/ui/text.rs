//! Cutting, padding and wrapping words to the columns they take on screen.
//! A Japanese character takes two columns and an emoji of several characters
//! two in all, so nothing here counts characters.

use std::fmt::Display;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// As much of the start of `s` as fits in `w` columns.
fn head(s: &str, w: usize) -> &str {
    let mut end = 0;
    for (i, c) in s.char_indices() {
        let next = i + c.len_utf8();
        // measured whole: an emoji is narrower than the sum of its characters
        if s[..next].width() > w {
            break;
        }
        end = next;
    }
    &s[..end]
}

/// As much of the end of `s` as fits in `w` columns: of a long text being
/// typed, the part to show.
pub fn tail(s: &str, w: usize) -> &str {
    let mut start = s.len();
    for (i, _) in s.char_indices().rev() {
        if s[i..].width() > w {
            break;
        }
        start = i;
    }
    // no accent or emoji part without what it belongs to
    match start {
        0 => s,
        _ => s[start..].trim_start_matches(|c: char| c.width() == Some(0)),
    }
}

/// `s` in at most `w` columns, with `…` where its end was cut off.
pub fn cut(s: &str, w: usize) -> String {
    match w {
        _ if s.width() <= w => s.to_string(),
        0 => String::new(),
        _ => format!("{}…", head(s, w - 1)),
    }
}

/// `s` in at most `w` columns, with `…` where its start was cut off: the end
/// of a path tells more.
pub fn cut_start(s: &str, w: usize) -> String {
    match w {
        _ if s.width() <= w => s.to_string(),
        0 => String::new(),
        _ => format!("…{}", tail(s, w - 1)),
    }
}

/// `s` in exactly `w` columns: cut, or with spaces after it.
pub fn pad(s: &str, w: usize) -> String {
    let s = cut(s, w);
    let gap = " ".repeat(w - s.width());
    s + &gap
}

/// `s` at the right of exactly `w` columns.
pub fn pad_left(s: &str, w: usize) -> String {
    let s = cut(s, w);
    " ".repeat(w - s.width()) + &s
}

/// Lines of at most `w` columns, broken between words where there are any.
/// There is always one. In fewer than two columns, a wide character sticks out.
pub fn wrap(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut lines = Vec::new();
    for part in text.split('\n') {
        let mut line = String::new();
        for (i, word) in part.split(' ').enumerate() {
            if i > 0 && line.width() + 1 + word.width() <= w {
                line.push(' ');
                line.push_str(word);
                continue;
            }
            if i > 0 {
                lines.push(std::mem::take(&mut line));
            }
            // a word too long for a line fills as many as it needs
            let mut rest = word;
            while rest.width() > w {
                let first = rest.chars().next().map_or(0, char::len_utf8);
                let (fits, after) = rest.split_at(head(rest, w).len().max(first));
                lines.push(fits.to_string());
                rest = after;
            }
            line.push_str(rest);
        }
        lines.push(line);
    }
    lines
}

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

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: [&str; 9] = [
        "",
        "short",
        "a much longer title",
        "日本語のタイトル",
        "霧 fog 霧",
        "🎅🏻 holiday",
        "👩‍👩‍👧 family",
        "🎙️ radio",
        "Beyonce\u{301} live",
    ];

    #[test]
    fn keeps_to_its_columns() {
        for s in WORDS {
            for w in 0..24 {
                assert_eq!(pad(s, w).width(), w, "{s} {w}");
                assert_eq!(pad_left(s, w).width(), w, "{s} {w}");
                assert!(cut(s, w).width() <= w, "{s} {w}");
                assert!(cut_start(s, w).width() <= w, "{s} {w}");
                assert!(tail(s, w).width() <= w && s.ends_with(tail(s, w)));
                let whole = s.width() <= w;
                assert_eq!(cut(s, w) == s, whole, "{s} {w}");
                assert_eq!(cut_start(s, w) == s, whole, "{s} {w}");
            }
        }
    }

    #[test]
    fn shows_where_it_cut() {
        assert_eq!(cut("a much longer", 7), "a much…");
        assert_eq!(cut_start("/Volumes/MEDIA/Music", 6), "…Music");
        // the third character would need two of the one column left
        assert_eq!(cut("日本語", 5), "日本…");
        assert_eq!(pad("日本語", 4), "日… ");
        assert_eq!(pad_left("日本語", 4), " 日…");
        for cut in [cut, cut_start, pad, pad_left] {
            assert_eq!((cut("日本", 0), cut("日本", 1)), ("".into(), "…".into()));
        }
        assert_eq!(cut("👩‍👩‍👧👩‍👩‍👧", 3), "👩‍👩‍👧…");
        assert_eq!(tail("Beyonce\u{301}", 0), "", "no accent alone");
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(wrap("", 9), [""]);
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("two  spaces", 20), ["two  spaces"]);
        assert_eq!(wrap("a\nb", 9), ["a", "b"]);
        assert_eq!(
            wrap("to incomprehensible", 7),
            ["to", "incompr", "ehensib", "le"]
        );
        assert_eq!(wrap("霧笛 日本語の話", 6), ["霧笛", "日本語", "の話"]);
        for s in WORDS {
            for w in 0..12 {
                let lines = wrap(s, w);
                let fits = |l: &String| l.width() <= w.max(2);
                assert!(!lines.is_empty() && lines.iter().all(fits), "{lines:?}");
                let kept = |t: &str| t.replace(' ', "");
                assert_eq!(kept(&lines.concat()), kept(s), "nothing is lost");
            }
        }
    }

    #[test]
    fn counts_as_people_do() {
        assert_eq!(plural(1u32, "track"), "1 track");
        assert_eq!(plural(0usize, "track"), "0 tracks");
        assert_eq!(plural(2u64, "match"), "2 matches");
    }
}
