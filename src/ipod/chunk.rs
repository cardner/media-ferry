//! Lossless iTunesDB chunk tree.
//!
//! Ported from morgenman/RepriseOS-Sync-Tool `ipodsync/itunesdb.py` @ 477c54f (GPL-3.0).
//!
//! Every iTunesDB record ("mh??" chunk) starts with:
//!   +0  tag (4 ASCII bytes)
//!   +4  header length
//!   +8  either total length (record + children) or, for list chunks, child count
//! Parsing keeps every header byte verbatim, so anything we don't understand
//! (games-related fields, iTunes-written data, unknown section types) survives a
//! rewrite untouched. Serializing only recomputes lengths and child counts.

use std::collections::BTreeMap;

use anyhow::{bail, Result};

/// Chunks whose +8 field is a child count; their children follow the header.
const LIST_TAGS: [&[u8; 4]; 4] = [b"mhlt", b"mhlp", b"mhla", b"mhli"];
/// Chunks with no chunk children: the bytes after the header are opaque body.
const LEAF_TAGS: [&[u8; 4]; 1] = [b"mhod"];

pub fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn put_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

fn is_list(tag: &[u8; 4]) -> bool {
    LIST_TAGS.contains(&tag)
}
fn is_leaf(tag: &[u8; 4]) -> bool {
    LEAF_TAGS.contains(&tag)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chunk {
    pub tag: [u8; 4],
    /// Full header, including the tag/length fields.
    pub header: Vec<u8>,
    pub children: Vec<Chunk>,
    /// Leaf payload, or unparsed trailing bytes.
    pub body: Vec<u8>,
}

impl Chunk {
    pub fn new(tag: &[u8; 4], header: Vec<u8>, children: Vec<Chunk>, body: Vec<u8>) -> Self {
        Self {
            tag: *tag,
            header,
            children,
            body,
        }
    }

    pub fn is(&self, tag: &[u8; 4]) -> bool {
        &self.tag == tag
    }

    pub fn find(&self, tag: &[u8; 4]) -> impl Iterator<Item = &Chunk> {
        let tag = *tag;
        self.children.iter().filter(move |c| c.tag == tag)
    }

    pub fn get_u32(&self, off: usize) -> u32 {
        u32_at(&self.header, off)
    }

    pub fn set_u32(&mut self, off: usize, val: u32) {
        put_u32(&mut self.header, off, val);
    }

    /// Parse the chunk at offset `o`; return (chunk, offset just past it).
    pub fn parse(b: &[u8], o: usize) -> Result<(Chunk, usize)> {
        if o + 12 > b.len() {
            bail!("truncated chunk at {o:#x}");
        }
        let tag: [u8; 4] = b[o..o + 4].try_into().unwrap();
        let hlen = u32_at(b, o + 4) as usize;
        if hlen < 12 || o + hlen > b.len() {
            bail!("bad header length {hlen} for {} at {o:#x}", tag_str(&tag));
        }
        let header = b[o..o + hlen].to_vec();
        if is_list(&tag) {
            let count = u32_at(b, o + 8);
            let mut p = o + hlen;
            let mut kids = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let (c, next) = Chunk::parse(b, p)?;
                kids.push(c);
                p = next;
            }
            return Ok((Chunk::new(&tag, header, kids, Vec::new()), p));
        }
        let total = u32_at(b, o + 8) as usize;
        let end = o + total;
        if total < hlen || end > b.len() {
            bail!("bad total length {total} for {} at {o:#x}", tag_str(&tag));
        }
        if is_leaf(&tag) {
            return Ok((
                Chunk::new(&tag, header, Vec::new(), b[o + hlen..end].to_vec()),
                end,
            ));
        }
        let mut kids = Vec::new();
        let mut p = o + hlen;
        while p + 12 <= end && &b[p..p + 2] == b"mh" {
            let (c, next) = Chunk::parse(b, p)?;
            kids.push(c);
            p = next;
        }
        if p > end {
            bail!("{} at {o:#x}: children overrun the record", tag_str(&tag));
        }
        if &tag == b"mhyp" {
            kids = titles_to_headings(kids);
        }
        Ok((Chunk::new(&tag, header, kids, b[p..end].to_vec()), end))
    }

    pub fn to_bytes(&mut self) -> Vec<u8> {
        let mut kids = Vec::new();
        for c in &mut self.children {
            kids.extend(c.to_bytes());
        }
        let n_children = self.children.len() as u32;
        if is_list(&self.tag) {
            self.set_u32(8, n_children);
            let mut out = self.header.clone();
            out.extend(kids);
            return out;
        }
        let total = (self.header.len() + kids.len() + self.body.len()) as u32;
        self.set_u32(8, total);
        match &self.tag {
            b"mhbd" => self.set_u32(0x14, n_children),
            b"mhit" | b"mhia" | b"mhii" | b"mhip" => self.set_u32(12, n_children),
            b"mhyp" => {
                let mhods = self.find(b"mhod").count() as u32;
                let mhips = self.find(b"mhip").count() as u32;
                self.set_u32(12, mhods);
                self.set_u32(16, mhips);
            }
            _ => {}
        }
        let mut out = self.header.clone();
        out.extend(kids);
        out.extend(&self.body);
        out
    }
}

/// iTunes writes a podcast's heading (mhip) without counting its title (mhod)
/// in its length, so the title reads as the playlist's. The playlist's own
/// come before every mhip: one after an mhip is that one's.
fn titles_to_headings(kids: Vec<Chunk>) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::with_capacity(kids.len());
    for kid in kids {
        match out.last_mut() {
            Some(item) if kid.is(b"mhod") && item.is(b"mhip") => item.children.push(kid),
            _ => out.push(kid),
        }
    }
    out
}

pub fn tag_str(tag: &[u8; 4]) -> String {
    String::from_utf8_lossy(tag).into_owned()
}

pub struct ITunesDb {
    pub root: Chunk,
}

impl ITunesDb {
    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        let (root, end) = Chunk::parse(b, 0)?;
        if !root.is(b"mhbd") {
            bail!("not an iTunesDB: starts with {:?}", tag_str(&root.tag));
        }
        if end != b.len() {
            bail!("mhbd claims {end} bytes but file has {}", b.len());
        }
        Ok(Self { root })
    }

    pub fn to_bytes(&mut self) -> Vec<u8> {
        self.root.to_bytes()
    }

    pub fn version(&self) -> u32 {
        self.root.get_u32(0x10)
    }

    /// Index of each mhsd child in `root.children`, by section type.
    pub fn sections(&self) -> BTreeMap<u32, usize> {
        let mut out = BTreeMap::new();
        for (i, c) in self.root.children.iter().enumerate() {
            if c.is(b"mhsd") {
                out.insert(c.get_u32(12), i);
            }
        }
        out
    }

    /// The list chunk (mhlt / mhlp / mhla) inside section `typ`.
    pub fn section_list(&mut self, typ: u32) -> Option<&mut Chunk> {
        let i = *self.sections().get(&typ)?;
        self.root.children[i].children.first_mut()
    }

    /// Track records (mhit) of the tracks section, in file order.
    pub fn tracks(&self) -> Vec<&Chunk> {
        match self.sections().get(&1) {
            Some(&i) => self.root.children[i]
                .children
                .first()
                .map(|l| l.children.iter().collect())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn hdr(tag: &[u8; 4], len: usize) -> Vec<u8> {
        let mut h = vec![0u8; len];
        h[0..4].copy_from_slice(tag);
        put_u32(&mut h, 4, len as u32);
        h
    }

    /// A minimal, structurally valid iTunesDB with tracks, playlists and albums
    /// sections and an empty master playlist. Not signed.
    pub fn template() -> Vec<u8> {
        let mut master = Chunk::new(b"mhyp", hdr(b"mhyp", 0x6C), Vec::new(), Vec::new());
        master.header[0x14] = 1;
        let mut title = vec![0u8; 24];
        title[0..4].copy_from_slice(b"mhod");
        put_u32(&mut title, 4, 24);
        put_u32(&mut title, 12, 1);
        let name: Vec<u8> = "iPod"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let mut body = Vec::new();
        for v in [1u32, name.len() as u32, 1, 0] {
            body.extend(v.to_le_bytes());
        }
        body.extend(name);
        master
            .children
            .push(Chunk::new(b"mhod", title, Vec::new(), body));
        let sec = |typ: u32, list: Chunk| {
            let mut h = hdr(b"mhsd", 0x60);
            put_u32(&mut h, 12, typ);
            Chunk::new(b"mhsd", h, vec![list], Vec::new())
        };
        let mut root_h = hdr(b"mhbd", 0xF4);
        put_u32(&mut root_h, 0x10, 0x75);
        let mut root = Chunk::new(
            b"mhbd",
            root_h,
            vec![
                sec(
                    1,
                    Chunk::new(b"mhlt", hdr(b"mhlt", 0x5C), Vec::new(), Vec::new()),
                ),
                sec(
                    3,
                    Chunk::new(
                        b"mhlp",
                        hdr(b"mhlp", 0x5C),
                        vec![master.clone()],
                        Vec::new(),
                    ),
                ),
                sec(
                    2,
                    Chunk::new(b"mhlp", hdr(b"mhlp", 0x5C), vec![master], Vec::new()),
                ),
                sec(
                    4,
                    Chunk::new(b"mhla", hdr(b"mhla", 0x5C), Vec::new(), Vec::new()),
                ),
            ],
            Vec::new(),
        );
        root.to_bytes()
    }

    #[test]
    fn round_trip_is_byte_identical() {
        let bytes = template();
        let mut db = ITunesDb::from_bytes(&bytes).unwrap();
        assert_eq!(db.to_bytes(), bytes);
        assert_eq!(db.sections().len(), 4);
    }

    #[test]
    fn unknown_chunks_and_trailing_bytes_survive() {
        let mut bytes = template();
        // Append an unknown section with an opaque body to mhbd.
        let mut unk = hdr(b"mhsd", 0x60);
        put_u32(&mut unk, 12, 9);
        put_u32(&mut unk, 8, 0x60 + 5);
        unk.extend(b"games");
        bytes.extend(&unk);
        let total = bytes.len() as u32;
        put_u32(&mut bytes, 8, total);
        let children = u32_at(&bytes, 0x14) + 1;
        put_u32(&mut bytes, 0x14, children);
        let mut db = ITunesDb::from_bytes(&bytes).unwrap();
        assert_eq!(db.to_bytes(), bytes);
    }

    #[test]
    fn rejects_garbage() {
        assert!(ITunesDb::from_bytes(b"nope").is_err());
        assert!(ITunesDb::from_bytes(&[0u8; 64]).is_err());
    }

    #[test]
    fn a_heading_keeps_the_title_itunes_puts_after_it() {
        use crate::ipod::build::{mhip, string_mhod, TITLE};
        let mut heading = mhip(0, 0);
        heading.set_u32(0x10, 0x100);
        heading.children = vec![string_mhod(TITLE, "Show")];
        let kids = vec![string_mhod(TITLE, "Podcasts"), heading, mhip(7, 0)];
        let whole = Chunk::new(b"mhyp", hdr(b"mhyp", 0x6C), kids, Vec::new()).to_bytes();
        let at = whole.windows(4).position(|w| w == b"mhip").unwrap();
        let header = whole[at + 4..at + 8].to_vec();
        let mut itunes = whole.clone();
        itunes[at + 8..at + 12].copy_from_slice(&header);
        for bytes in [&whole, &itunes] {
            let (mut list, _) = Chunk::parse(bytes, 0).unwrap();
            assert_eq!(list.find(b"mhod").count(), 1);
            assert!(list.find(b"mhip").all(|item| item.children.len() == 1));
            assert_eq!(list.to_bytes(), whole);
        }
    }
}
