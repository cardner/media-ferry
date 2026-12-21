//! Apple's text order on the iPod Classic (firmware 2.0.5), reproduced exactly.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/collate.py` @ 477c54f (GPL-3.0);
//! `assets/ipod/collate_table.bin` is that project's `ipodsync/collate_table.bin`.
//!
//! The music menus sort, group and binary-search with one comparison (the
//! firmware's text compare at 0x0803a574): leading characters up to U+0020 are
//! skipped, then each character gets a primary weight and the sequences of
//! non-zero weights are compared; when one is a prefix of the other, the one with
//! fewer weighted characters comes first. Weights for U+0000..U+00FF come from a
//! table in the firmware (case- and accent-insensitive: A, a and À share one);
//! every other character weighs its own code point. So Greek, Cyrillic and Latin
//! Extended letters (U+0100 and up, e.g. Ł, Œ) sort before '0' and 'A', and
//! kana, kanji, hangul and full-width forms sort after 'z', in code point order.

use std::sync::OnceLock;

/// Upper 16 bits of the firmware's table at 0x089070c4 (256 LE u32 entries).
const TABLE_BYTES: &[u8; 1024] = include_bytes!("../../assets/ipod/collate_table.bin");

fn primary_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, w) in t.iter_mut().enumerate() {
            let b = &TABLE_BYTES[i * 4..i * 4 + 4];
            *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 16;
        }
        t
    })
}

/// The non-zero primary weights the firmware compares, in order; None when
/// nothing is left after the leading characters up to U+0020.
pub fn weights(text: &str) -> Option<Vec<u32>> {
    let codes: Vec<u16> = text.encode_utf16().collect();
    let start = codes.iter().position(|&c| c > 0x20)?;
    let table = primary_table();
    Some(
        codes[start..]
            .iter()
            .map(|&c| {
                if c < 0x100 {
                    table[c as usize]
                } else {
                    c as u32
                }
            })
            .filter(|&w| w != 0)
            .collect(),
    )
}

/// Sort key: keys compare exactly as the firmware compares the strings
/// (lexicographic, a prefix first). An empty string (or only spaces and
/// control characters) sorts after every other one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(u8, Vec<u32>);

pub fn key(text: &str) -> Key {
    match weights(text) {
        None => Key(1, Vec::new()),
        Some(w) => Key(0, w),
    }
}

// Letters for the scroll index. Each must cover one contiguous run of the
// order, so letters follow the weights: everything before 'A' (punctuation,
// digits, Latin Extended, Greek, Cyrillic) is '#', A-Z by primary weight,
// kana by gojuon row (hiragana and katakana are separate runs in code point
// order), hangul by initial consonant, other CJK ideographs by their first
// character, and anything else '#'.
const KANA_ROWS: [(u32, char); 10] = [
    (0x41, 'あ'),
    (0x4B, 'か'),
    (0x55, 'さ'),
    (0x5F, 'た'),
    (0x6A, 'な'),
    (0x6F, 'は'),
    (0x7E, 'ま'),
    (0x83, 'や'),
    (0x89, 'ら'),
    (0x8E, 'わ'),
];
/// Doubles join their base.
const HANGUL_INITIALS: [char; 19] = [
    'ㄱ', 'ㄱ', 'ㄴ', 'ㄷ', 'ㄷ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅂ', 'ㅅ', 'ㅅ', 'ㅇ', 'ㅈ', 'ㅈ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];
const HASH: u16 = b'#' as u16;

/// UTF-16 code of the scroll letter for a `key()`.
pub fn jump_letter(k: &Key) -> u16 {
    if k.0 != 0 || k.1.is_empty() {
        return HASH;
    }
    let w = k.1[0];
    let table = primary_table();
    let letters: Vec<(u32, u8)> = (b'A'..=b'Z').map(|c| (table[c as usize], c)).collect();
    if w < letters[0].0 {
        return HASH;
    }
    if w <= letters[25].0 {
        let c = letters
            .iter()
            .filter(|(lw, _)| *lw <= w)
            .next_back()
            .unwrap()
            .1;
        return c as u16;
    }
    if (0x3041..=0x3096).contains(&w) || (0x30A1..=0x30F6).contains(&w) {
        let katakana = w >= 0x30A1;
        let off = w - if katakana { 0x60 } else { 0 } - 0x3000;
        let row = KANA_ROWS
            .iter()
            .filter(|(start, _)| *start <= off)
            .next_back()
            .unwrap()
            .1;
        return (row as u32 + if katakana { 0x60 } else { 0 }) as u16;
    }
    if (0xAC00..=0xD7A3).contains(&w) {
        return HANGUL_INITIALS[((w - 0xAC00) / 588) as usize] as u32 as u16;
    }
    if (0x3400..=0x9FFF).contains(&w) || (0xF900..=0xFAFF).contains(&w) {
        return w as u16;
    }
    HASH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_and_accent_insensitive() {
        assert_eq!(key("abba"), key("ABBA"));
        assert_eq!(key("Ébène"), key("ebene"));
    }

    #[test]
    fn leading_spaces_skipped_and_empty_last() {
        assert_eq!(key("  Air"), key("Air"));
        assert!(key("zzz") < key(""));
        assert!(key("zzz") < key("   "));
    }

    #[test]
    fn prefix_first() {
        assert!(key("Abba") < key("Abbas"));
    }

    #[test]
    fn non_latin_before_digits_and_letters() {
        assert!(key("Ωmega") < key("0"));
        assert!(key("0") < key("A"));
        assert!(key("z") < key("あ"));
    }

    #[test]
    fn jump_letters() {
        assert_eq!(jump_letter(&key("abba")), 'A' as u16);
        assert_eq!(jump_letter(&key("Zappa")), 'Z' as u16);
        assert_eq!(jump_letter(&key("Émile")), 'E' as u16);
        assert_eq!(jump_letter(&key("2Pac")), HASH);
        assert_eq!(jump_letter(&key("")), HASH);
        assert_eq!(jump_letter(&key("きゃりー")), 'か' as u16);
        assert_eq!(jump_letter(&key("カ")), 'カ' as u16);
        assert_eq!(jump_letter(&key("빅뱅")), 'ㅂ' as u16);
        assert_eq!(jump_letter(&key("東京")), '東' as u16);
    }

    /// Weights computed by ipodsync's collate.py.
    #[test]
    fn matches_python_reference() {
        let w = |s: &str| weights(s).unwrap()[..3.min(weights(s).unwrap().len())].to_vec();
        assert_eq!(w("abba"), vec![1743, 1763, 1763]);
        assert_eq!(w("Émile"), vec![1823, 2021, 1933]);
        assert_eq!(w("2Pac"), vec![1735, 2077, 1743]);
        assert_eq!(w("Ωmega"), vec![937, 2021, 1823]);
        assert_eq!(jump_letter(&key("빅뱅")), 0x3142);
        assert_eq!(jump_letter(&key("Ωmega")), HASH);
    }
}
