//! Checks the signatures `ssh-keygen -Y sign` makes with an Ed25519 key.
//!
//! Releases are signed with a key kept outside GitHub (`scripts/sign-release.sh`),
//! so whoever can change a release still cannot make the app install it.

use base64::Engine;
use ring::signature::{UnparsedPublicKey, ED25519};

const MAGIC: &[u8] = b"SSHSIG";
const KIND: &[u8] = b"ssh-ed25519";

/// Takes the front off `data`: its length, then that many bytes.
fn string<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, rest) = data.split_first_chunk::<4>()?;
    let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
    if len > rest.len() {
        return None;
    }
    let (found, rest) = rest.split_at(len);
    *data = rest;
    Some(found)
}

fn put_string(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let text: String = text.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// The public keys in `text`, one to a line as in a `.pub` file. `#` starts a
/// note.
pub fn keys(text: &str) -> Vec<Vec<u8>> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("ssh-ed25519 "))
        .filter_map(|rest| decode(rest.split_whitespace().next()?))
        .collect()
}

/// Whether `signature` is one of `message`, made for `purpose` by one of
/// `trusted`.
pub fn is_good(message: &[u8], signature: &str, purpose: &str, trusted: &[Vec<u8>]) -> bool {
    check(message, signature, purpose, trusted).is_some()
}

/// The format is OpenSSH's PROTOCOL.sshsig.
fn check(message: &[u8], signature: &str, purpose: &str, trusted: &[Vec<u8>]) -> Option<()> {
    let inner = signature
        .trim()
        .strip_prefix("-----BEGIN SSH SIGNATURE-----")?
        .strip_suffix("-----END SSH SIGNATURE-----")?;
    let blob = decode(inner)?;
    let mut left = blob.strip_prefix(MAGIC)?.strip_prefix(&[0, 0, 0, 1])?;
    let key = string(&mut left)?;
    let namespace = string(&mut left)?;
    let reserved = string(&mut left)?;
    let hash = string(&mut left)?;
    let mut signed = string(&mut left)?;
    // made for something else, such as a git commit
    let ours = namespace == purpose.as_bytes() && reserved.is_empty();
    if !ours || !left.is_empty() || !trusted.iter().any(|t| t == key) {
        return None;
    }
    let digest = match hash {
        b"sha512" => ring::digest::digest(&ring::digest::SHA512, message),
        b"sha256" => ring::digest::digest(&ring::digest::SHA256, message),
        _ => return None,
    };
    let mut key = key;
    if string(&mut key)? != KIND || string(&mut signed)? != KIND {
        return None;
    }
    let (public, bytes) = (string(&mut key)?, string(&mut signed)?);
    let mut data = MAGIC.to_vec();
    for part in [namespace, reserved, hash, digest.as_ref()] {
        put_string(&mut data, part);
    }
    UnparsedPublicKey::new(&ED25519, public)
        .verify(&data, bytes)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // made by OpenSSH 10.5 with keys that are gone
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJswJwRI5pBfk91nQzCeLZq89PTG5bWlIc3TVhDwJWcN test main";
    const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIN1C5CTQYUOZUQadU58o3f/i1bZyi8bSQsdTrI3rzMj5 test other";
    const MESSAGE: &[u8] = b"# Media Ferry 9.9.9\nabc  a.zip\n";
    const GOOD: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgmzAnBEjmkF+T3WdDMJ4tmrz09M
bltaUhzdNWEPAlZw0AAAALbWVkaWEtZmVycnkAAAAAAAAABnNoYTUxMgAAAFMAAAALc3No
LWVkMjU1MTkAAABABDZA51NJsuzORNVpBu64mbHj6lMVoMBTx2Rtf50PBmPPsNJ49F6uqS
UjE7cZYV7npT8Ixbwj4zhoRQshZQogAw==
-----END SSH SIGNATURE-----
";
    /// The same key and message, for the purpose `file`.
    const FOR_A_FILE: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgmzAnBEjmkF+T3WdDMJ4tmrz09M
bltaUhzdNWEPAlZw0AAAAEZmlsZQAAAAAAAAAGc2hhNTEyAAAAUwAAAAtzc2gtZWQyNTUx
OQAAAEBft3amBKIPDOcRA/nFe9zY3BYFYwCwX9uQzvwpep9DyKh7IMZQAVwauFp3G+Hj3W
J+gTJBVNTxQrwu24afLBIA
-----END SSH SIGNATURE-----
";

    #[test]
    fn takes_only_a_trusted_key_the_same_words_and_the_right_purpose() {
        let ours = "media-ferry";
        let both = keys(&format!("# a note\n{OTHER}\n\n{KEY}\nssh-rsa AAAA no"));
        assert_eq!(both.len(), 2);
        assert!(is_good(MESSAGE, GOOD, ours, &both));
        assert!(is_good(MESSAGE, &GOOD.replace('\n', "\r\n"), ours, &both));
        assert!(is_good(MESSAGE, FOR_A_FILE, "file", &both));

        assert!(!is_good(MESSAGE, FOR_A_FILE, ours, &both));
        assert!(!is_good(MESSAGE, GOOD, ours, &keys(OTHER)), "another key");
        assert!(!is_good(MESSAGE, GOOD, ours, &[]), "no keys");
        assert!(!is_good(b"# Media Ferry 9.9.8\n", GOOD, ours, &both));
        assert!(!is_good(MESSAGE, "", ours, &both));
    }

    #[test]
    fn the_release_keys_can_be_read() {
        let text = include_str!("release-keys.pub");
        let mut found = keys(text);
        for key in &found {
            let mut key = &key[..];
            assert_eq!(string(&mut key), Some(KIND));
            assert_eq!(string(&mut key).map(<[u8]>::len), Some(32));
            assert!(key.is_empty());
        }
        found.dedup();
        assert_eq!(found.len(), 2, "the signing key and its backup");
    }

    #[test]
    fn a_changed_or_cut_signature_is_refused() {
        let trusted = keys(KEY);
        let lines: Vec<&str> = GOOD.trim().lines().collect();
        let blob = decode(&lines[1..lines.len() - 1].concat()).unwrap();
        let armored = |blob: &[u8]| {
            let text = base64::engine::general_purpose::STANDARD.encode(blob);
            format!("{}\n{text}\n{}\n", lines[0], lines[lines.len() - 1])
        };
        assert!(is_good(MESSAGE, &armored(&blob), "media-ferry", &trusted));
        for i in 0..blob.len() {
            let mut changed = blob.clone();
            changed[i] ^= 1;
            assert!(
                !is_good(MESSAGE, &armored(&changed), "media-ferry", &trusted),
                "{i}"
            );
            assert!(
                !is_good(MESSAGE, &armored(&blob[..i]), "media-ferry", &trusted),
                "{i}"
            );
        }
        let longer = [&blob[..], b"x"].concat();
        assert!(!is_good(
            MESSAGE,
            &armored(&longer),
            "media-ferry",
            &trusted
        ));
    }
}
