//! Read the iPod's 'Play Counts' file (plays, skips and ratings since last sync).
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/playcounts.py` @ 477c54f (GPL-3.0).
//!
//! Entries are in the same order as the tracks in the iTunesDB that was on the
//! device when they were recorded. Layout per libgpod (playcounts_read).

use anyhow::{bail, Result};

use super::chunk::u32_at;
use super::MAC_EPOCH_OFFSET;

const NO_RATING: u32 = 0xFFFF_FFFF;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayCount {
    pub plays: u32,
    /// Unix seconds, 0 = never.
    pub last_played: i64,
    pub bookmark_ms: u32,
    /// 0..100, None = unchanged.
    pub rating: Option<u32>,
    pub skips: u32,
    pub last_skipped: i64,
}

fn unix(mac: u32) -> i64 {
    if mac == 0 {
        0
    } else {
        mac as i64 - MAC_EPOCH_OFFSET
    }
}

pub fn parse(data: &[u8]) -> Result<Vec<PlayCount>> {
    if data.len() < 16 || &data[..4] != b"mhdp" {
        bail!("not a Play Counts file");
    }
    let hlen = u32_at(data, 4) as usize;
    let elen = u32_at(data, 8) as usize;
    let count = u32_at(data, 12) as usize;
    if hlen < 0x60 || elen < 0x0C {
        bail!("unexpected Play Counts layout");
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = hlen + i * elen;
        if o + elen > data.len() {
            bail!("truncated Play Counts file");
        }
        let e = &data[o..o + elen];
        let mut pc = PlayCount {
            plays: u32_at(e, 0),
            last_played: unix(u32_at(e, 4)),
            bookmark_ms: u32_at(e, 8),
            ..Default::default()
        };
        if elen >= 0x10 {
            let r = u32_at(e, 12);
            pc.rating = if r == NO_RATING { None } else { Some(r) };
        }
        if elen >= 0x1C {
            pc.skips = u32_at(e, 20);
            pc.last_skipped = unix(u32_at(e, 24));
        }
        out.push(pc);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries() {
        let (hlen, elen) = (0x60usize, 0x1Cusize);
        let mut d = vec![0u8; hlen + 2 * elen];
        d[..4].copy_from_slice(b"mhdp");
        d[4..8].copy_from_slice(&(hlen as u32).to_le_bytes());
        d[8..12].copy_from_slice(&(elen as u32).to_le_bytes());
        d[12..16].copy_from_slice(&2u32.to_le_bytes());
        let e0 = hlen;
        d[e0..e0 + 4].copy_from_slice(&3u32.to_le_bytes());
        let mac = (1_700_000_000i64 + MAC_EPOCH_OFFSET) as u32;
        d[e0 + 4..e0 + 8].copy_from_slice(&mac.to_le_bytes());
        d[e0 + 12..e0 + 16].copy_from_slice(&80u32.to_le_bytes());
        d[e0 + 20..e0 + 24].copy_from_slice(&1u32.to_le_bytes());
        let e1 = hlen + elen;
        d[e1 + 12..e1 + 16].copy_from_slice(&NO_RATING.to_le_bytes());
        let pcs = parse(&d).unwrap();
        assert_eq!(pcs.len(), 2);
        assert_eq!(pcs[0].plays, 3);
        assert_eq!(pcs[0].last_played, 1_700_000_000);
        assert_eq!(pcs[0].rating, Some(80));
        assert_eq!(pcs[0].skips, 1);
        assert_eq!(pcs[1].rating, None);
        assert_eq!(pcs[1].last_played, 0);
    }

    #[test]
    fn rejects_truncated() {
        let mut d = vec![0u8; 0x60];
        d[..4].copy_from_slice(b"mhdp");
        d[4..8].copy_from_slice(&0x60u32.to_le_bytes());
        d[8..12].copy_from_slice(&0x1Cu32.to_le_bytes());
        d[12..16].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse(&d).is_err());
    }
}
