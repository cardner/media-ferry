//! hash58: the iTunesDB signature checked by iPod Classic and nano 3G/4G firmware.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/hash58.py` @ 477c54f (GPL-3.0),
//! itself a port of libgpod's src/itdb_hash58.c (Christophe Fergeau, based on
//! wtbw's proof of concept; BSD-style license, notice reproduced below).
//!
//! ```text
//!     Redistribution and use in source and binary forms, with or without
//!     modification, are permitted provided that the following conditions are met:
//!       1. Redistributions of source code must retain the above copyright
//!          notice, this list of conditions and the following disclaimer.
//!       2. Redistributions in binary form must reproduce the above copyright
//!          notice, this list of conditions and the following disclaimer in the
//!          documentation and/or other materials provided with the distribution.
//!       3. The name of the author may not be used to endorse or promote
//!          products derived from this software without specific prior written
//!          permission.
//!     THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS OR IMPLIED
//!     WARRANTIES ... ARE DISCLAIMED. (full text: libgpod src/itdb_hash58.c)
//! ```
//!
//! The signature is an HMAC-SHA1 over the whole file, keyed from the 8-byte
//! FireWire GUID, with a few mhbd header fields zeroed while hashing.

use anyhow::{bail, Result};
use sha1::{Digest, Sha1};

const TABLE1: [u8; 256] = hex256(
    b"637C777BF26B6FC53001672BFED7AB76CA82C97DFA5947F0ADD4A2AF9CA472C0\
      B7FD9326363FF7CC34A5E5F171D8311504C723C31896059A071280E2EB27B275\
      09832C1A1B6E5AA0523BD6B329E32F8453D100ED20FCB15B6ACBBE394A4C58CF\
      D0EFAAFB434D338545F9027F503C9FA851A3408F929D38F5BCB6DA2110FFF3D2\
      CD0C13EC5F974417C4A77E3D645D197360814FDC222A908846EEB814DE5E0BDB\
      E0323A0A4906245CC2D3AC629195E479E7C8376D8DD54EA96C56F4EA657AAE08\
      BA78252E1CA6B4C6E8DD741F4BBD8B8A703EB5664803F60E613557B986C11D9E\
      E1F8981169D98E949B1E87E9CE5528DF8CA1890DBFE6426841992D0FB054BB16",
);
const TABLE2: [u8; 256] = hex256(
    b"52096AD53036A538BF40A39E81F3D7FB7CE339829B2FFF87348E4344C4DEE9CB\
      547B9432A6C2233DEE4C950B42FAC34E082EA16628D924B2765BA2496D8BD125\
      72F8F66486689816D4A45CCC5D65B6926C704850FDEDB9DA5E154657A78D9D84\
      90D8AB008CBCD30AF7E45805B8B34506D02C1E8FCA3F0F02C1AFBD0301138A6B\
      3A9111414F67DCEA97F2CFCEF0B4E67396AC7422E7AD3585E2F937E81C75DF6E\
      47F11A711D29C5896FB7620EAA18BE1BFC563E4BC6D279209ADBC0FE78CD5AF4\
      1FDDA8338807C731B11210592780EC5F60517FA919B54A0D2DE57A9F93C99CEF\
      A0E03B4DAE2AF5B0C8EBBB3C83539961172B047EBA77D626E169146355210C7D",
);
const FIXED: [u8; 18] = [
    0x67, 0x23, 0xFE, 0x30, 0x45, 0x33, 0xF8, 0x90, 0x99, 0x21, 0x07, 0xC1, 0xD0, 0x12, 0xB2, 0xA1,
    0x07, 0x81,
];

// mhbd header fields involved in signing
const DB_ID: std::ops::Range<usize> = 0x18..0x20; // zeroed while hashing, then restored
const HASH_SCHEME: std::ops::Range<usize> = 0x30..0x32; // set to 1 (hash58)
const UNK_0X32: std::ops::Range<usize> = 0x32..0x46; // zeroed while hashing, then restored
const HASH58: std::ops::Range<usize> = 0x58..0x6C; // the signature itself

const fn hex_val(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'A'..=b'F' => c - b'A' + 10,
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("bad hex"),
    }
}

/// Decode 512 hex digits (whitespace from line continuations skipped) at compile time.
const fn hex256(s: &[u8]) -> [u8; 256] {
    let mut out = [0u8; 256];
    let mut i = 0;
    let mut n = 0;
    let mut hi: i16 = -1;
    while i < s.len() {
        let c = s[i];
        i += 1;
        if c == b' ' || c == b'\n' {
            continue;
        }
        if hi < 0 {
            hi = hex_val(c) as i16;
        } else {
            out[n] = ((hi as u8) << 4) | hex_val(c);
            n += 1;
            hi = -1;
        }
    }
    assert!(n == 256);
    out
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

fn lcm(a: u32, b: u32) -> u32 {
    if a == 0 || b == 0 {
        return 1;
    }
    a * b / gcd(a, b)
}

/// '000A27001234ABCD' (USB serial / SysInfo FirewireGuid) -> 8 bytes.
pub fn parse_guid(guid: &str) -> Result<[u8; 8]> {
    let g = guid.trim().to_ascii_lowercase();
    let g = g.strip_prefix("0x").unwrap_or(&g);
    let raw = hex::decode(g).map_err(|e| anyhow::anyhow!("bad FireWire GUID {guid:?}: {e}"))?;
    if raw.len() != 8 {
        bail!("FireWire GUID must be 8 bytes, got {}: {guid:?}", raw.len());
    }
    Ok(raw.try_into().unwrap())
}

fn key(fwid: &[u8; 8]) -> [u8; 64] {
    let mut y = [0u8; 16];
    for i in 0..4 {
        let l = lcm(fwid[i * 2] as u32, fwid[i * 2 + 1] as u32);
        let hi = ((l >> 8) & 0xFF) as usize;
        let lo = (l & 0xFF) as usize;
        y[i * 4..i * 4 + 4].copy_from_slice(&[TABLE1[hi], TABLE2[hi], TABLE1[lo], TABLE2[lo]]);
    }
    let mut h = Sha1::new();
    h.update(FIXED);
    h.update(y);
    let digest = h.finalize();
    let mut out = [0u8; 64];
    out[..20].copy_from_slice(&digest);
    out
}

/// Signature for `db`, which must already have the signing fields prepared.
fn compute(db: &[u8], fwid: &[u8; 8]) -> [u8; 20] {
    let k = key(fwid);
    let mut inner = Sha1::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(db);
    let inner = inner.finalize();
    let mut outer = Sha1::new();
    outer.update(k.map(|b| b ^ 0x5C));
    outer.update(inner);
    outer.finalize().into()
}

/// Return a copy of a serialized iTunesDB with a fresh hash58 signature.
pub fn sign(db: &[u8], fwid: &[u8; 8]) -> Result<Vec<u8>> {
    if db.len() < 0x6C || &db[..4] != b"mhbd" {
        bail!("not an iTunesDB (mhbd) or too short to sign");
    }
    let mut b = db.to_vec();
    let db_id = b[DB_ID].to_vec();
    let unk = b[UNK_0X32].to_vec();
    b[DB_ID].fill(0);
    b[UNK_0X32].fill(0);
    b[HASH58].fill(0);
    b[HASH_SCHEME].copy_from_slice(&1u16.to_le_bytes());
    let sig = compute(&b, fwid);
    b[HASH58].copy_from_slice(&sig);
    b[DB_ID].copy_from_slice(&db_id);
    b[UNK_0X32].copy_from_slice(&unk);
    Ok(b)
}

pub fn verify(db: &[u8], fwid: &[u8; 8]) -> bool {
    match sign(db, fwid) {
        Ok(signed) => signed[HASH58] == db[HASH58],
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_decode() {
        assert_eq!(TABLE1[0], 0x63);
        assert_eq!(TABLE1[255], 0x16);
        assert_eq!(TABLE2[0], 0x52);
        assert_eq!(TABLE2[255], 0x7D);
    }

    #[test]
    fn guid_parsing() {
        assert_eq!(
            parse_guid("0x000A27001234ABCD").unwrap(),
            [0x00, 0x0A, 0x27, 0x00, 0x12, 0x34, 0xAB, 0xCD]
        );
        assert!(parse_guid("1234").is_err());
        assert!(parse_guid("zz0A27001234ABCD").is_err());
    }

    #[test]
    fn sign_then_verify_keeps_db_id() {
        let mut db = vec![0u8; 0x100];
        db[..4].copy_from_slice(b"mhbd");
        db[0x18..0x20].copy_from_slice(&[9; 8]);
        db[0x40] = 7;
        db[0xF0] = 0x55;
        let guid = parse_guid("000A27001234ABCD").unwrap();
        let signed = sign(&db, &guid).unwrap();
        assert!(verify(&signed, &guid));
        assert_eq!(&signed[0x18..0x20], &[9; 8]);
        assert_eq!(signed[0x40], 7);
        assert_eq!(&signed[0x30..0x32], &[1, 0]);
        // A different device, or a changed byte, does not verify.
        assert!(!verify(&signed, &parse_guid("000A27001234ABCE").unwrap()));
        let mut tampered = signed.clone();
        tampered[0xF0] ^= 1;
        assert!(!verify(&tampered, &guid));
        // Re-signing is stable.
        assert_eq!(sign(&signed, &guid).unwrap(), signed);
    }

    /// Signatures computed by ipodsync's hash58.py on the same input.
    #[test]
    fn matches_python_reference() {
        let mut db = vec![0u8; 0x100];
        db[..4].copy_from_slice(b"mhbd");
        db[0x18..0x20].copy_from_slice(&[9; 8]);
        db[0x40] = 7;
        db[0xF0] = 0x55;
        for (guid, want) in [
            (
                "000A27001234ABCD",
                "30a918a25579bf46b6a58f3edbb1185afbcd05e3",
            ),
            (
                "00D0E5F1A2B3C4D7",
                "fb9a01e2660790fba91de869e1c1bc58fd28f84e",
            ),
        ] {
            let signed = sign(&db, &parse_guid(guid).unwrap()).unwrap();
            assert_eq!(hex::encode(&signed[HASH58]), want, "guid {guid}");
        }
    }
}
