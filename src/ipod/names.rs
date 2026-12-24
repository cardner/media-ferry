//! The short names music goes under in `iPod_Control/Music`.

use super::device;

const SHORT_NAME_CHARS: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Where a file lives inside the iPod's music folder: `F00`..`F49` and a
/// 6-character name, as Finder and iTunes do. RepriseOS skips tracks once
/// their paths grow long (the budget shrinks as the library grows), so music
/// is never stored under its library path. `rel` is the library path (or the
/// old path on the iPod); the same `rel` always gives the same name.
pub fn short_path(rel: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let rel = rel.replace('\\', "/");
    // macOS and SMB shares hand out decomposed names, playlists composed ones
    let key: String = rel
        .trim_matches('/')
        .nfc()
        .collect::<String>()
        .to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    let folder = h % 50;
    let mut n = h / 50;
    let mut name = String::with_capacity(6);
    for _ in 0..6 {
        name.push(SHORT_NAME_CHARS[(n % 36) as usize] as char);
        n /= 36;
    }
    let file = rel.rsplit('/').next().unwrap_or("");
    match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("F{folder:02}/{name}.{}", ext.to_ascii_lowercase())
        }
        _ => format!("F{folder:02}/{name}"),
    }
}

/// A path inside the music folder that is already in the `Fnn/` layout.
/// Whether music in this folder (root-relative, or a full path) is stored
/// under short `Fnn/NAME` paths: only inside `iPod_Control`, which Apple's
/// firmware reads. A RockWheel iPod's `/Music` keeps the library's names.
pub fn uses_short_names(folder: &str) -> bool {
    folder
        .split(['/', '\\'])
        .any(|part| part.eq_ignore_ascii_case(device::CONTROL_DIR))
}

pub fn is_short_layout(rel: &str) -> bool {
    let first = rel
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .as_bytes();
    rel.contains('/')
        && first.len() == 3
        && (first[0] | 0x20) == b'f'
        && first[1].is_ascii_digit()
        && first[2].is_ascii_digit()
}
