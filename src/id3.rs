//! Reads the frames of an MP3's ID3v2 tag, for what identifies a song
//! (`keys`) and for its picture (`art`). Content keys are saved in catalogs
//! and on players: what is read here may not change, even for a damaged tag.
//!
//! `ipod::covers_inbox` keeps its own reader, which follows the rules of
//! RockWheel's, and so does `ipod::tags::release_time`, which is stricter.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// The frames of a tag. Damage ends them early.
pub struct Frames {
    body: Vec<u8>,
    version: u8,
    at: usize,
}

/// The bytes the tag takes at the start of a file, 0 when it has none. None
/// when the file is too short to tell.
pub fn len(file: &mut File) -> Option<u64> {
    let head = header(file)?;
    if &head[..3] != b"ID3" {
        file.seek(SeekFrom::Start(0)).ok()?;
        return Some(0);
    }
    Some(10 + u64::from(syncsafe(&head[6..])))
}

fn header(file: &mut File) -> Option<[u8; 10]> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut head = [0; 10];
    file.read_exact(&mut head).ok()?;
    Some(head)
}

impl Frames {
    /// Those of the tag at the start of `file`, unless it is larger than
    /// `most` or cut short.
    pub fn read(file: &mut File, most: usize) -> Option<Self> {
        let head = header(file)?;
        let size = syncsafe(&head[6..]) as usize;
        if &head[..3] != b"ID3" || size > most {
            return None;
        }
        let mut body = vec![0; size];
        file.read_exact(&mut body).ok()?;
        let (version, flags) = (head[3], head[5]);
        let at = match body.first_chunk() {
            // an extended header; only 2.4 counts its size in
            Some(size) if flags & 0x40 != 0 && version == 4 => syncsafe(size) as usize,
            Some(size) if flags & 0x40 != 0 => 4 + u32::from_be_bytes(*size) as usize,
            _ => 0,
        };
        Some(Self { body, version, at })
    }

    /// The next frame's name (three letters in 2.2, else four) and contents.
    pub fn next_frame(&mut self) -> Option<(&str, &[u8])> {
        let (name_len, head_len) = match self.version {
            2 => (3, 6),
            _ => (4, 10),
        };
        let rest = self.body.get(self.at..)?;
        // the two flag bytes at the end may be missing
        let name = rest.get(..name_len)?;
        let size = rest.get(name_len..name_len * 2)?;
        let size = match (self.version, size) {
            (4, _) => syncsafe(size),
            _ => size.iter().fold(0, |n, b| n << 8 | u32::from(*b)),
        } as usize;
        let name = std::str::from_utf8(name).ok()?;
        if name.bytes().all(|b| b == 0) || size == 0 {
            return None;
        }
        let frame = rest.get(head_len..head_len + size)?;
        self.at += head_len + size;
        Some((name, frame))
    }
}

/// A number in four bytes of seven bits.
pub fn syncsafe(bytes: &[u8]) -> u32 {
    let bits = |b: &u8| u32::from(b & 0x7F);
    bytes.iter().take(4).fold(0, |n, b| n << 7 | bits(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// What is read from a file that starts with this tag.
    fn read(version: u8, flags: u8, body: &[u8], size: u8) -> Option<Vec<(String, Vec<u8>)>> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"ID3").unwrap();
        file.write_all(&[version, 0, flags, 0, 0, 0, size]).unwrap();
        file.write_all(body).unwrap();
        assert_eq!(len(&mut file), Some(10 + u64::from(size)));
        let mut frames = Frames::read(&mut file, 100)?;
        let mut all = Vec::new();
        while let Some((name, bytes)) = frames.next_frame() {
            all.push((name.to_string(), bytes.to_vec()));
        }
        Some(all)
    }

    fn names(version: u8, flags: u8, body: &[u8]) -> Vec<String> {
        let all = read(version, flags, body, body.len() as u8).unwrap();
        all.into_iter().map(|f| f.0).collect()
    }

    #[test]
    fn each_version_has_its_own_frames() {
        let whole = |name: &str, bytes: &[u8]| vec![(name.to_string(), bytes.to_vec())];
        let two = b"TT2\0\0\x03\0Hi";
        assert_eq!(read(2, 0, two, 9), Some(whole("TT2", b"\0Hi")));
        let three = b"TIT2\0\0\0\x03\0\0\0Hi";
        for version in [3, 4] {
            assert_eq!(read(version, 0, three, 13), Some(whole("TIT2", b"\0Hi")));
        }
        // the same bytes are 256 in 2.3 and 128 in 2.4
        let mut long = b"APIC\0\0\x01\0\0\0".to_vec();
        long.extend([7; 90]);
        assert!(names(3, 0, &long).is_empty(), "256 bytes are not there");
        assert!(names(4, 0, &long).is_empty(), "128 bytes are not there");
        long[6] = 0;
        long[7] = 90;
        assert_eq!(names(3, 0, &long), ["APIC"]);
    }

    #[test]
    fn an_extended_header_is_passed_over() {
        let frame = b"TIT2\0\0\0\x01\0\0x";
        // 2.4 counts the four bytes of the size, 2.3 does not
        assert_eq!(
            names(4, 0x40, &[b"\0\0\0\x06ab", &frame[..]].concat()),
            ["TIT2"]
        );
        assert_eq!(
            names(3, 0x40, &[b"\0\0\0\x02ab", &frame[..]].concat()),
            ["TIT2"]
        );
        assert!(names(3, 0x40, b"\xff\xff\xff\xff").is_empty());
    }

    #[test]
    fn damage_ends_the_frames() {
        let good = b"TIT2\0\0\0\x01\0\0x";
        for bad in [
            &b"TPE1\0\0\0\x7f\0\0x"[..],
            b"TPE1\0\0\0\0\0\0",
            b"\0\0\0\0\0\0\0\x01\0\0x",
            b"TP",
        ] {
            assert_eq!(
                names(3, 0, &[&good[..], bad, good].concat()),
                ["TIT2"],
                "{bad:?}"
            );
        }
        assert_eq!(read(3, 0, good, 50), None, "cut short");
        assert_eq!(read(3, 0, &[0; 120], 101), None, "larger than asked for");
    }

    #[test]
    fn a_file_without_a_tag_has_none() {
        let mut file = tempfile::tempfile().unwrap();
        assert_eq!(len(&mut file), None, "too short to tell");
        file.write_all(&[0xFF; 20]).unwrap();
        assert_eq!(len(&mut file), Some(0));
        assert!(Frames::read(&mut file, 100).is_none());
    }
}
