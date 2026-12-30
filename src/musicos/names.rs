//! Names that a FAT or exFAT card cannot hold: those with `?`, `:` and the like,
//! or with a dot or a space at the end, as "R.E.M.".
//!
//! macOS writes such a name with a stand-in for each of these characters, which
//! it hides from its programs. Over Wi-Fi they show, and the player refuses the
//! true ones. So names get the stand-ins on their way to the player and lose
//! them on their way back, and a song is the same file by cable and over Wi-Fi.

/// The first character of the row of stand-ins; the others follow in this order.
const FIRST: u32 = 0xF020;
/// Refused anywhere. `/` and `\\` are never in a name here.
const ANYWHERE: [(char, u32); 7] = [
    ('"', 0),
    ('*', 1),
    (':', 2),
    ('<', 3),
    ('>', 4),
    ('?', 5),
    ('|', 7),
];
/// Refused at the end.
const LAST: [(char, u32); 2] = [(' ', 8), ('.', 9)];

fn swap(part: &str, find: impl Fn(char, bool) -> Option<char>) -> String {
    let end = part.char_indices().last().map_or(0, |(at, _)| at);
    let swapped = part.char_indices();
    swapped
        .map(|(at, c)| find(c, at == end).unwrap_or(c))
        .collect()
}

fn each_part(rel: &str, find: impl Fn(char, bool) -> Option<char>) -> String {
    let parts: Vec<String> = rel.split('/').map(|part| swap(part, &find)).collect();
    parts.join("/")
}

fn row(last: bool) -> impl Iterator<Item = (char, u32)> {
    ANYWHERE
        .into_iter()
        .chain(LAST.into_iter().filter(move |_| last))
}

/// The path as a card can hold it.
pub fn on_card(rel: &str) -> String {
    each_part(rel, |c, last| {
        let (_, at) = row(last).find(|(real, _)| *real == c)?;
        char::from_u32(FIRST + at)
    })
}

/// The path as the library has it, from the one on a card.
pub fn in_library(rel: &str) -> String {
    if cfg!(windows) {
        // Windows shows the stand-ins, by cable too, and in a shared library
        return rel.to_string();
    }
    each_part(rel, |c, last| {
        let at = u32::from(c).checked_sub(FIRST)?;
        let (real, _) = row(last).find(|(_, n)| *n == at)?;
        Some(real)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As macOS 27 wrote them to an exFAT image.
    #[test]
    fn names_are_spelled_as_macos_spells_them() {
        for (real, card) in [
            ("R.E.M./1.flac", "R.E.M\u{f029}/1.flac"),
            ("Wait../a ", "Wait.\u{f029}/a\u{f028}"),
            ("b. /Who?", "b.\u{f028}/Who\u{f025}"),
            (
                "\"*:<>|/x",
                "\u{f020}\u{f021}\u{f022}\u{f023}\u{f024}\u{f027}/x",
            ),
            ("Zo\u{eb}/1. a.flac", "Zo\u{eb}/1. a.flac"),
            ("", ""),
        ] {
            assert_eq!(on_card(real), card);
            assert_eq!(on_card(card), card, "it is not changed twice");
            if !cfg!(windows) {
                assert_eq!(in_library(card), real);
            }
        }
        // where the card could have the true one, it is somebody else's
        assert_eq!(in_library("a\u{f029}b"), "a\u{f029}b");
    }
}
