//! On-The-Go playlists the Apple firmware saves in `iPod_Control/iTunes/OTGPlaylistInfo`
//! (and `OTGPlaylistInfo_1`, `_2`, … when several were saved).
//!
//! Layout per libgpod (`process_OTG_file`): `mhpo`, then u32 header length, entry
//! length and entry count; each entry starts with a u32 index into the
//! iTunesDB's track list. Because an index is a position, every rewrite of the
//! iTunesDB that reorders tracks has to rewrite these files too, or On-The-Go
//! shows other songs.

use std::fs;
use std::path::{Path, PathBuf};

use super::chunk::u32_at;

pub const PREFIX: &str = "OTGPlaylistInfo";

/// One On-The-Go file, with the track id each entry points at (None when its
/// index is past the track list).
#[derive(Clone, Debug)]
pub struct OtgFile {
    pub path: PathBuf,
    data: Vec<u8>,
    entries: Vec<Option<u32>>,
}

/// Header and entry length, and the track-list indices.
fn parse(data: &[u8]) -> Option<(usize, usize, Vec<u32>)> {
    if data.len() < 16 || &data[..4] != b"mhpo" {
        return None;
    }
    let hlen = u32_at(data, 4) as usize;
    let elen = u32_at(data, 8) as usize;
    let count = u32_at(data, 12) as usize;
    if hlen < 16 || elen < 4 || hlen + count.checked_mul(elen)? > data.len() {
        return None;
    }
    Some((
        hlen,
        elen,
        (0..count).map(|i| u32_at(data, hlen + i * elen)).collect(),
    ))
}

fn is_otg_name(name: &str) -> bool {
    name == PREFIX
        || name
            .strip_prefix(PREFIX)
            .and_then(|n| n.strip_prefix('_'))
            .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// The On-The-Go files in `itunes`, read against the track ids of the iTunesDB
/// now on the iPod, in track-list order.
pub fn read(itunes: &Path, track_ids: &[u32]) -> Vec<OtgFile> {
    let Ok(dir) = fs::read_dir(itunes) else {
        return Vec::new();
    };
    let mut out: Vec<OtgFile> = dir
        .flatten()
        .filter(|e| is_otg_name(&e.file_name().to_string_lossy()))
        .filter_map(|e| {
            let data = fs::read(e.path()).ok()?;
            let (_, _, idx) = parse(&data)?;
            let entries = idx
                .iter()
                .map(|&i| track_ids.get(i as usize).copied())
                .collect();
            Some(OtgFile {
                path: e.path(),
                data,
                entries,
            })
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

impl OtgFile {
    /// Track ids listed, in order.
    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries.iter().flatten().copied()
    }

    /// The file rewritten for a new track list: same header and entry tails,
    /// indices pointing at the same tracks; tracks no longer listed are dropped.
    /// `id_now` gives a track's id in that list.
    pub fn remapped(&self, new_ids: &[u32], id_now: impl Fn(u32) -> Option<u32>) -> Vec<u8> {
        let (hlen, elen, _) = parse(&self.data).expect("parsed when read");
        let pos: std::collections::HashMap<u32, u32> = new_ids
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i as u32))
            .collect();
        let mut out = self.data[..hlen].to_vec();
        let mut kept = 0u32;
        for (n, id) in self.entries.iter().enumerate() {
            let Some(&new) = id.and_then(&id_now).and_then(|id| pos.get(&id)) else {
                continue;
            };
            out.extend(new.to_le_bytes());
            out.extend(&self.data[hlen + n * elen + 4..hlen + (n + 1) * elen]);
            kept += 1;
        }
        out[12..16].copy_from_slice(&kept.to_le_bytes());
        out.extend(&self.data[hlen + self.entries.len() * elen..]);
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An On-The-Go file listing these track-list indices (entry length 8).
    pub(crate) fn otg_file(indices: &[u32]) -> Vec<u8> {
        let (hlen, elen) = (0x14usize, 8usize);
        let mut d = vec![0u8; hlen];
        d[..4].copy_from_slice(b"mhpo");
        d[4..8].copy_from_slice(&(hlen as u32).to_le_bytes());
        d[8..12].copy_from_slice(&(elen as u32).to_le_bytes());
        d[12..16].copy_from_slice(&(indices.len() as u32).to_le_bytes());
        for (n, i) in indices.iter().enumerate() {
            d.extend(i.to_le_bytes());
            d.extend((0xA0 + n as u32).to_le_bytes());
        }
        d
    }

    #[test]
    fn reads_ids_and_remaps_to_a_new_order() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("OTGPlaylistInfo"), otg_file(&[2, 0, 9])).unwrap();
        fs::write(dir.path().join("OTGPlaylistInfo_1"), otg_file(&[1])).unwrap();
        fs::write(dir.path().join("OTGPlaylistInfo_x"), otg_file(&[1])).unwrap();
        fs::write(dir.path().join("iTunesDB"), b"not otg").unwrap();
        let files = read(dir.path(), &[100, 101, 102]);
        assert_eq!(files.len(), 2);
        assert_eq!(
            files[0].ids().collect::<Vec<_>>(),
            vec![102, 100],
            "index 9 is past the list"
        );
        assert_eq!(files[1].ids().collect::<Vec<_>>(), vec![101]);

        // 100 moved to the end, 102 removed
        let out = files[0].remapped(&[101, 100], Some);
        let (hlen, elen, idx) = parse(&out).unwrap();
        assert_eq!((hlen, elen, idx), (0x14, 8, vec![1]));
        assert_eq!(
            u32_at(&out, hlen + 4),
            0xA1,
            "entry tail kept with its track"
        );
    }

    #[test]
    fn rejects_other_files() {
        assert!(parse(b"mhdp\x60\0\0\0").is_none());
        let mut short = otg_file(&[1, 2]);
        short.truncate(short.len() - 4);
        assert!(parse(&short).is_none());
    }
}
