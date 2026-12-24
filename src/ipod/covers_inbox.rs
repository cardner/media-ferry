//! RockWheel's "covers inbox": album covers the computer prepares, so the
//! iPod's Updating Library doesn't have to decode them itself.
//!
//! On an iPod Video, RockWheel decodes each new embedded picture at about 2 s
//! a picture (`covers: … decoded in …` in `.rockbox/health.log`). That is
//! most of the "Updating Library" wait after a sync. RockWheel 3.0 instead
//! takes ready-made covers from `.rockbox/covers_inbox.dat`, which its own
//! Mac app writes ("Make Covers for Sideloaded Songs"). The firmware reads it
//! during the next Updating Library and then deletes it.
//!
//! The format is RockWheel's `apps/covers_table.h` (struct
//! `covers_inbox_header`, `covers_inbox_entry`, `covers_inbox_block`). All
//! fields are little-endian:
//! - a 64-byte header;
//! - one 32-byte entry per picture, sorted by (size, quick key);
//! - each entry's blocks at a 512-aligned offset. This app writes only the
//!   required one, the "large" picture: the picture fitted into the screen's
//!   height (never enlarged) as RGB565. The iPod makes its other sizes from it.
//!
//! A picture is matched by the byte range the firmware's tag reader finds
//! for it (`albumart.pos` / `.size` in `lib/rbcodec/metadata/flac.c`,
//! `mp4.c` and `id3tags.c`). `picture_span` copies those rules. If it finds
//! a different range, the entry simply isn't matched and the iPod decodes
//! the picture itself, as it would with no inbox.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::storage::target::Target;

pub const INBOX_NAME: &str = "covers_inbox.dat";
const INBOX_TMP: &str = "covers_inbox.tmp";
/// The `Features:` word of `rockbox-info.txt` that says the build reads it.
pub const FEATURE: &str = "covers_inbox";

const MAGIC: u32 = 0x4943_5752; // "RWCI"
const VERSION: u32 = 1;
const FORMAT_RGB565: u32 = 1;
const ALIGN: usize = 512;
const MAX_ENTRIES: usize = 26_000;
const BLOCK_MAGIC: u32 = 0x5043_5752; // "RWCP"
const BLOCK_LARGE: u16 = 1;
const QUICK_PART: usize = 4096;
const HEADER_SIZE: usize = 64;
const ENTRY_SIZE: usize = 32;
const BLOCK_HEAD: usize = 32;
const MAKER: &str = "media-ferry";

// ------------------------------------------------------------------ sums

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, slot) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    })
}

/// zlib's CRC-32 (`covers_crc32`), continued from `crc` (0 to start).
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = !crc;
    for &b in data {
        c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// zlib's Adler-32 (`covers_adler32`), continued from `adler` (1 to start).
pub fn adler32(adler: u32, data: &[u8]) -> u32 {
    const BASE: u32 = 65521;
    let (mut a, mut b) = (adler & 0xffff, adler >> 16);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= BASE;
        b %= BASE;
    }
    b << 16 | a
}

/// The picture's quick key: the CRC of its first and last 4 KB, or of all of
/// it when it is under 8 KB (`quick_picture()` in pictureflow.c).
pub fn quick_key(pic: &[u8]) -> u32 {
    if pic.len() < 2 * QUICK_PART {
        return crc32(0, pic);
    }
    let head = crc32(0, &pic[..QUICK_PART]);
    crc32(head, &pic[pic.len() - QUICK_PART..])
}

// ------------------------------------------------- where the picture is

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn read_at(f: &mut File, pos: u64, buf: &mut [u8]) -> Option<()> {
    f.seek(SeekFrom::Start(pos)).ok()?;
    f.read_exact(buf).ok()
}

/// Where RockWheel's tag reader finds the song's picture: (offset, size) in
/// the file. None for no picture, a format this doesn't follow, or a case it
/// leaves to the iPod (unsynchronised ID3 frames, Vorbis-comment pictures).
pub fn picture_span(path: &Path) -> Option<(u64, u32)> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut f = File::open(path).ok()?;
    match ext.as_str() {
        "flac" => flac_span(&mut f),
        "m4a" | "m4b" | "mp4" | "aac" | "alac" => mp4_span(&mut f),
        "mp3" => id3_span(&mut f),
        _ => None,
    }
}

/// flac.c: of the PICTURE blocks, the first of the highest rank (a JPEG over
/// others, then a front cover), its data after the MIME type, description and
/// four dimension words.
fn flac_span(f: &mut File) -> Option<(u64, u32)> {
    let mut head = [0u8; 4];
    read_at(f, 0, &mut head)?;
    if &head != b"fLaC" {
        return None;
    }
    let len = f.metadata().ok()?.len();
    let mut pos = 4u64;
    let mut best: Option<(i32, u64, u32)> = None;
    loop {
        let mut bh = [0u8; 4];
        read_at(f, pos, &mut bh)?;
        let last = bh[0] & 0x80 != 0;
        let kind = bh[0] & 0x7f;
        let size = u32::from_be_bytes([0, bh[1], bh[2], bh[3]]) as u64;
        let body = pos + 4;
        if body + size > len {
            break;
        }
        if kind == 4 && vorbis_has_picture(f, body, size) {
            // a base64 picture in the comments: the iPod's own business
            return None;
        }
        if kind == 6 && size >= 32 && best.map(|b| b.0 < 3).unwrap_or(true) {
            if let Some(found) = flac_picture(f, body, size) {
                if best.map(|b| found.0 > b.0).unwrap_or(true) {
                    best = Some(found);
                }
            }
        }
        if last {
            break;
        }
        pos = body + size;
    }
    best.map(|(_, p, s)| (p, s))
}

fn flac_picture(f: &mut File, body: u64, size: u64) -> Option<(i32, u64, u32)> {
    let mut b = [0u8; 8];
    read_at(f, body, &mut b)?;
    let pic_type = be32(&b[0..4]);
    let mime_len = be32(&b[4..8]) as u64;
    if mime_len > 64 || 8 + mime_len + 4 > size {
        return None;
    }
    let mut mime = vec![0u8; mime_len as usize];
    read_at(f, body + 8, &mut mime)?;
    let jpeg = mime == b"image/jpeg" || mime == b"image/jpg";
    if !jpeg && mime != b"image/png" {
        return None;
    }
    let mut d = [0u8; 4];
    read_at(f, body + 8 + mime_len, &mut d)?;
    let desc_len = be32(&d) as u64;
    let len_at = 8 + mime_len + 4 + desc_len + 16;
    if len_at + 4 > size {
        return None;
    }
    read_at(f, body + len_at, &mut d)?;
    let pic_size = be32(&d) as u64;
    if pic_size == 0 || pic_size > size - (len_at + 4) {
        return None;
    }
    let rank = if jpeg { 2 } else { 0 } + i32::from(pic_type == 3);
    Some((rank, body + len_at + 4, pic_size as u32))
}

fn vorbis_has_picture(f: &mut File, body: u64, size: u64) -> bool {
    if size > 1 << 20 {
        return true; // too big to read here: leave the file to the iPod
    }
    let mut buf = vec![0u8; size as usize];
    if read_at(f, body, &mut buf).is_none() {
        return true;
    }
    let key = b"metadata_block_picture=";
    buf.windows(key.len()).any(|w| w.eq_ignore_ascii_case(key))
}

/// Atom header at `pos`: (type, body offset, end).
fn atom(f: &mut File, pos: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
    if pos + 8 > end {
        return None;
    }
    let mut h = [0u8; 8];
    read_at(f, pos, &mut h)?;
    let mut size = be32(&h[0..4]) as u64;
    let kind = [h[4], h[5], h[6], h[7]];
    let mut body = pos + 8;
    if size == 1 {
        let mut l = [0u8; 8];
        read_at(f, body, &mut l)?;
        size = u64::from_be_bytes(l);
        body += 8;
    } else if size == 0 {
        size = end - pos;
    }
    if size < body - pos || pos + size > end {
        return None;
    }
    Some((kind, body, pos + size))
}

fn find_atom(f: &mut File, mut pos: u64, end: u64, want: &[u8; 4]) -> Option<(u64, u64)> {
    while let Some((kind, body, next)) = atom(f, pos, end) {
        if &kind == want {
            return Some((body, next));
        }
        pos = next;
    }
    None
}

/// mp4.c: moov/udta/meta/ilst/covr, the first JPEG data atom (or else the
/// first PNG), its picture after the atom's 16-byte head.
fn mp4_span(f: &mut File) -> Option<(u64, u32)> {
    let len = f.metadata().ok()?.len();
    let (moov, moov_end) = find_atom(f, 0, len, b"moov")?;
    let (udta, udta_end) = find_atom(f, moov, moov_end, b"udta")?;
    let (meta, meta_end) = find_atom(f, udta, udta_end, b"meta")?;
    // ISO meta has 4 bytes of version and flags; QuickTime's has none
    let mut probe = [0u8; 8];
    read_at(f, meta, &mut probe)?;
    let children = if &probe[4..8] == b"hdlr" {
        meta
    } else {
        meta + 4
    };
    let (ilst, ilst_end) = find_atom(f, children, meta_end, b"ilst")?;
    let (covr, covr_end) = find_atom(f, ilst, ilst_end, b"covr")?;
    let mut at = covr;
    let mut png: Option<(u64, u32)> = None;
    while at + 24 <= covr_end {
        let mut head = [0u8; 24];
        read_at(f, at, &mut head)?;
        let data_size = be32(&head[0..4]) as u64;
        if data_size < 24 || data_size > covr_end - at || &head[4..8] != b"data" {
            break;
        }
        let image = &head[16..24];
        if image.starts_with(&[0xff, 0xd8, 0xff]) {
            return Some((at + 16, (data_size - 16) as u32));
        }
        if image == b"\x89PNG\r\n\x1a\n" && png.is_none() {
            png = Some((at + 16, (data_size - 16) as u32));
        }
        at += data_size;
    }
    png
}

/// id3tags.c: the first APIC frame, or a later JPEG one after a first that
/// isn't. ID3v2.3 and 2.4 only, and only frames stored plainly (no
/// unsynchronisation, compression, encryption or data-length word).
fn id3_span(f: &mut File) -> Option<(u64, u32)> {
    let mut h = [0u8; 10];
    read_at(f, 0, &mut h)?;
    if &h[0..3] != b"ID3" || !(3..=4).contains(&h[3]) {
        return None;
    }
    let version = h[3];
    let flags = h[5];
    if flags & 0x80 != 0 {
        return None; // unsynchronised tag
    }
    let syncsafe = |b: &[u8]| u64::from(crate::id3::syncsafe(b));
    let tag_end = 10 + syncsafe(&h[6..10]);
    let mut pos = 10u64;
    if flags & 0x40 != 0 {
        let mut e = [0u8; 4];
        read_at(f, pos, &mut e)?;
        pos += if version == 4 {
            syncsafe(&e)
        } else {
            4 + be32(&e) as u64
        };
    }
    let mut found: Option<(u64, u32, bool)> = None;
    while pos + 10 <= tag_end {
        let mut fh = [0u8; 10];
        read_at(f, pos, &mut fh)?;
        if fh[0] == 0 {
            break; // padding
        }
        let size = if version == 4 {
            syncsafe(&fh[4..8])
        } else {
            be32(&fh[4..8]) as u64
        };
        let body = pos + 10;
        if body + size > tag_end {
            break;
        }
        let picture = &fh[0..4] == b"APIC" && found.map(|p| !p.2).unwrap_or(true);
        if picture {
            // any format flag (v2.4 low byte, v2.3 compression/encryption)
            if fh[9] != 0 {
                return None;
            }
            if let Some((skip, jpeg)) = apic_head(f, body, size) {
                found = Some((body + skip, (size - skip) as u32, jpeg));
                if jpeg {
                    break;
                }
            }
        }
        pos = body + size;
    }
    found.filter(|p| p.1 > 0).map(|(p, s, _)| (p, s))
}

/// The bytes before an APIC frame's picture, and whether it is a JPEG.
fn apic_head(f: &mut File, body: u64, size: u64) -> Option<(u64, bool)> {
    let n = size.min(4096) as usize;
    let mut b = vec![0u8; n];
    read_at(f, body, &mut b)?;
    let enc = *b.first()?;
    let rest = &b[1..];
    let (mime_len, jpeg) = if rest.starts_with(b"image/jpeg\0") {
        (11, true)
    } else if rest.starts_with(b"image/jpg\0") {
        (10, true)
    } else if rest.starts_with(b"image/png\0") {
        (10, false)
    } else {
        return None;
    };
    let mut at = 1 + mime_len + 1; // encoding, MIME type, picture type
    if enc == 1 || enc == 2 {
        loop {
            if at + 1 >= n {
                return None;
            }
            if b[at] == 0 && b[at + 1] == 0 {
                at += 2;
                break;
            }
            at += 2;
        }
    } else {
        let nil = b.get(at..)?.iter().position(|&x| x == 0)?;
        at += nil + 1;
    }
    (at as u64 <= size).then_some((at as u64, jpeg))
}

// ------------------------------------------------------------ pictures

/// One picture of the inbox: its sums and its blocks (header and pixels).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub size: u32,
    pub quick: u32,
    pub crc: u32,
    pub adler: u32,
    pub blocks: Vec<u8>,
}

/// The size a `w` by `h` picture takes in the `side`-pixel box, never
/// enlarged (`covers_fit()` with the firmware's rounding).
pub fn large_fit(w: u32, h: u32, side: u32) -> (u32, u32) {
    if w == 0 || h == 0 || (w <= side && h <= side) {
        return (w, h);
    }
    if h > w {
        (((side * w + h / 2) / h).max(1), side)
    } else {
        (side, ((side * h + w / 2) / w).max(1))
    }
}

fn rgb565(p: [u8; 3]) -> u16 {
    let r = (p[0] as u32 * 31 + 127) / 255;
    let g = (p[1] as u32 * 63 + 127) / 255;
    let b = (p[2] as u32 * 31 + 127) / 255;
    (r << 11 | g << 5 | b) as u16
}

/// The picture's large block, header and pixels, or None if it won't decode.
pub fn large_block(pic: &[u8], crc: u32, side: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(pic).ok()?;
    let (w, h) = large_fit(img.width(), img.height(), side);
    if w == 0 || h == 0 {
        return None;
    }
    let img = if (w, h) == (img.width(), img.height()) {
        img.to_rgb8()
    } else {
        let mut img = img;
        // a quick first shrink of very large sources
        if img.width().max(img.height()) > side * 4 {
            img = img.thumbnail(side * 2, side * 2);
        }
        image::imageops::resize(
            &img.to_rgb8(),
            w,
            h,
            image::imageops::FilterType::CatmullRom,
        )
    };
    let mut pixels = Vec::with_capacity((w * h * 2) as usize);
    for p in img.pixels() {
        pixels.extend_from_slice(&rgb565(p.0).to_le_bytes());
    }
    let mut out = Vec::with_capacity(BLOCK_HEAD + pixels.len() + 32);
    out.extend_from_slice(&BLOCK_MAGIC.to_le_bytes());
    out.extend_from_slice(&BLOCK_LARGE.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.extend_from_slice(&crc32(0, &pixels).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&[0u8; 12]);
    out.extend_from_slice(&pixels);
    out.resize(out.len().next_multiple_of(32), 0);
    Some(out)
}

/// The inbox entry of the song's picture, read from `path`: None for a song
/// without one this app can place, or one that won't decode.
pub fn entry_for(path: &Path, side: u32) -> Option<Entry> {
    let (pos, size) = picture_span(path)?;
    let mut f = File::open(path).ok()?;
    let mut pic = vec![0u8; size as usize];
    read_at(&mut f, pos, &mut pic)?;
    let crc = crc32(0, &pic);
    let blocks = large_block(&pic, crc, side)?;
    Some(Entry {
        size,
        quick: quick_key(&pic),
        crc,
        adler: adler32(1, &pic),
        blocks,
    })
}

// ----------------------------------------------------------------- file

/// Sorted by (size, quick key), one entry per picture. Two different
/// pictures with the same size and quick key are both left out, as the
/// firmware can't tell them apart.
pub fn settle(entries: Vec<Entry>) -> Vec<Entry> {
    let mut by_key: HashMap<(u32, u32), Option<Entry>> = HashMap::new();
    for e in entries {
        match by_key.get_mut(&(e.size, e.quick)) {
            None => {
                by_key.insert((e.size, e.quick), Some(e));
            }
            Some(slot) => {
                if slot
                    .as_ref()
                    .is_some_and(|o| (o.crc, o.adler) != (e.crc, e.adler))
                {
                    *slot = None;
                }
            }
        }
    }
    let mut out: Vec<Entry> = by_key.into_values().flatten().collect();
    out.sort_by_key(|e| (e.size, e.quick));
    out.truncate(MAX_ENTRIES);
    out
}

/// The whole file, from settled entries.
pub fn encode(entries: &[Entry], side: u32, made: u32) -> Vec<u8> {
    let index_end = HEADER_SIZE + entries.len() * ENTRY_SIZE;
    let mut at = index_end.next_multiple_of(ALIGN);
    let mut index = Vec::with_capacity(entries.len() * ENTRY_SIZE);
    let mut offsets = Vec::with_capacity(entries.len());
    for e in entries {
        offsets.push(at);
        for v in [
            e.size,
            e.quick,
            e.crc,
            e.adler,
            at as u32,
            e.blocks.len() as u32,
            0,
            0,
        ] {
            index.extend_from_slice(&v.to_le_bytes());
        }
        at = (at + e.blocks.len()).next_multiple_of(ALIGN);
    }
    let file_size = offsets
        .last()
        .zip(entries.last())
        .map(|(o, e)| o + e.blocks.len())
        .unwrap_or(index_end);
    let mut out = vec![0u8; file_size];
    let mut maker = [0u8; 16];
    maker[..MAKER.len()].copy_from_slice(MAKER.as_bytes());
    let mut head = Vec::with_capacity(HEADER_SIZE);
    for v in [
        MAGIC,
        VERSION,
        HEADER_SIZE as u32,
        side,
        FORMAT_RGB565,
        entries.len() as u32,
        file_size as u32,
        crc32(0, &index),
        0, // colour_kind: no slides given, so no colours either
    ] {
        head.extend_from_slice(&v.to_le_bytes());
    }
    head.extend_from_slice(&maker);
    head.extend_from_slice(&made.to_le_bytes());
    head.extend_from_slice(&0u32.to_le_bytes());
    let head_crc = crc32(0, &head);
    head.extend_from_slice(&head_crc.to_le_bytes());
    out[..HEADER_SIZE].copy_from_slice(&head);
    out[HEADER_SIZE..index_end].copy_from_slice(&index);
    for (e, o) in entries.iter().zip(offsets) {
        out[o..o + e.blocks.len()].copy_from_slice(&e.blocks);
    }
    out
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// The entries of a file `encode` (or RockWheel's app) wrote for `side`, with
/// their blocks; None if it isn't one.
pub fn decode(b: &[u8], side: u32) -> Option<Vec<Entry>> {
    let ok = le32(b, 0)? == MAGIC
        && le32(b, 4)? == VERSION
        && le32(b, 8)? as usize == HEADER_SIZE
        && le32(b, 12)? == side
        && le32(b, 16)? == FORMAT_RGB565
        && le32(b, 24)? as usize == b.len()
        && le32(b, 60)? == crc32(0, &b[..60]);
    if !ok {
        return None;
    }
    let count = le32(b, 20)? as usize;
    let index = b.get(HEADER_SIZE..HEADER_SIZE + count * ENTRY_SIZE)?;
    if crc32(0, index) != le32(b, 28)? {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = i * ENTRY_SIZE;
        let offset = le32(index, at + 16)? as usize;
        let length = le32(index, at + 20)? as usize;
        if offset == 0 {
            continue; // a picture the iPod has: nothing to carry over
        }
        out.push(Entry {
            size: le32(index, at)?,
            quick: le32(index, at + 4)?,
            crc: le32(index, at + 8)?,
            adler: le32(index, at + 12)?,
            blocks: b.get(offset..offset + length)?.to_vec(),
        });
    }
    Some(out)
}

// ---------------------------------------------------------------- device

/// The large pictures' side for a RockWheel build that reads the inbox (the
/// screen's height), or None when the build doesn't say it does.
pub fn inbox_side(root: &Path) -> Option<u32> {
    let info = super::device::rockbox_info(root)?;
    if !info.is_rockwheel() || !info.features.split(':').any(|f| f.trim() == FEATURE) {
        return None;
    }
    match info.target.to_ascii_lowercase().as_str() {
        "ipodvideo" | "ipod6g" => Some(240),
        "ipodcolor" | "ipodphoto" => Some(176),
        _ => None,
    }
}

/// What `write_for_songs` did.
#[derive(Debug, Default, PartialEq)]
pub struct Written {
    /// Pictures in the file, carried over ones included.
    pub pictures: usize,
    /// Songs whose picture was prepared now.
    pub songs: usize,
    pub bytes: usize,
}

/// Prepare the covers of `songs` (files on the computer, byte for byte the
/// iPod's copies) and put them in the iPod's inbox, with any pictures an
/// inbox the iPod hasn't read yet already holds. `progress(done, total)`.
/// Ok(None) when this iPod doesn't take an inbox, or there is nothing to put.
pub fn write_for_songs(
    on: &Target,
    songs: &[PathBuf],
    progress: &(dyn Fn(usize, usize) + Sync),
) -> std::io::Result<Option<Written>> {
    let root = &on.root();
    let Some(side) = inbox_side(root) else {
        return Ok(None);
    };
    let Some(dir) = crate::storage::volume::child_named(root, ".rockbox") else {
        return Ok(None);
    };
    let done = std::sync::atomic::AtomicUsize::new(0);
    let fresh: Vec<Entry> = songs
        .par_iter()
        .filter_map(|p| {
            let e = entry_for(p, side);
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            progress(n, songs.len());
            e
        })
        .collect();
    let prepared = fresh.len();
    let path = dir.join(INBOX_NAME);
    let mut all = fs::read(&path)
        .ok()
        .and_then(|b| decode(&b, side))
        .unwrap_or_default();
    all.extend(fresh);
    let entries = settle(all);
    if entries.is_empty() {
        return Ok(None);
    }
    let made = crate::util::clock::secs() as u32;
    let bytes = encode(&entries, side, made);
    // written whole under another name first: the firmware drops a .tmp
    let tmp = dir.join(INBOX_TMP);
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, &path)?;
    Ok(Some(Written {
        pictures: entries.len(),
        songs: prepared,
        bytes: bytes.len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_match_zlib() {
        assert_eq!(crc32(0, b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11e6_0398);
        // continued sums equal one pass
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xcbf4_3926);
    }

    #[test]
    fn quick_key_takes_both_ends_of_a_large_picture() {
        let small = vec![7u8; 100];
        assert_eq!(quick_key(&small), crc32(0, &small));
        let mut big = vec![0u8; 20_000];
        big[10_000] = 1; // the middle doesn't count
        let mut other = big.clone();
        other[10_000] = 2;
        assert_eq!(quick_key(&big), quick_key(&other));
        other[19_999] = 9;
        assert_ne!(quick_key(&big), quick_key(&other));
    }

    #[test]
    fn large_fit_keeps_shape_and_never_grows() {
        assert_eq!(large_fit(1000, 1000, 240), (240, 240));
        assert_eq!(large_fit(1000, 500, 240), (240, 120));
        assert_eq!(large_fit(500, 1000, 240), (120, 240));
        assert_eq!(large_fit(200, 150, 240), (200, 150));
    }

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 128]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut out, image::ImageOutputFormat::Jpeg(90))
            .unwrap();
        out.into_inner()
    }

    fn flac_with(pictures: &[(&str, u32, &[u8])], vorbis: &[u8]) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        let mut blocks: Vec<(u8, Vec<u8>)> = vec![(0, vec![0u8; 34])];
        if !vorbis.is_empty() {
            blocks.push((4, vorbis.to_vec()));
        }
        for (mime, kind, data) in pictures {
            let mut b = Vec::new();
            b.extend_from_slice(&kind.to_be_bytes());
            b.extend_from_slice(&(mime.len() as u32).to_be_bytes());
            b.extend_from_slice(mime.as_bytes());
            b.extend_from_slice(&3u32.to_be_bytes());
            b.extend_from_slice(b"art");
            b.extend_from_slice(&[0u8; 16]);
            b.extend_from_slice(&(data.len() as u32).to_be_bytes());
            b.extend_from_slice(data);
            blocks.push((6, b));
        }
        let n = blocks.len();
        for (i, (kind, b)) in blocks.into_iter().enumerate() {
            let last = if i + 1 == n { 0x80 } else { 0 };
            out.push(kind | last);
            out.extend_from_slice(&(b.len() as u32).to_be_bytes()[1..]);
            out.extend_from_slice(&b);
        }
        out.extend_from_slice(&[0xff, 0xf8, 0, 0]); // audio
        out
    }

    fn span_of(name: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(name);
        fs::write(&p, bytes).unwrap();
        let (pos, size) = picture_span(&p)?;
        Some(bytes[pos as usize..pos as usize + size as usize].to_vec())
    }

    #[test]
    fn flac_picture_is_the_best_ranked() {
        let png = b"\x89PNG\r\n\x1a\nnot really";
        let back = b"\xff\xd8\xffback";
        let front = b"\xff\xd8\xfffront";
        let f = flac_with(
            &[
                ("image/png", 3, png),
                ("image/jpeg", 4, back),
                ("image/jpeg", 3, front),
            ],
            b"",
        );
        assert_eq!(span_of("a.flac", &f).unwrap(), front);
        let f = flac_with(&[("image/png", 3, png), ("image/jpeg", 4, back)], b"");
        assert_eq!(span_of("a.flac", &f).unwrap(), back);
        let f = flac_with(&[("image/gif", 3, b"GIF89a")], b"");
        assert_eq!(span_of("a.flac", &f), None);
    }

    #[test]
    fn flac_with_a_vorbis_picture_is_left_to_the_ipod() {
        let f = flac_with(
            &[("image/jpeg", 3, b"\xff\xd8\xffx")],
            b"\x04\0\0\0x\x01\0\0\0\x1a\0\0\0METADATA_BLOCK_PICTURE=AA",
        );
        assert_eq!(span_of("a.flac", &f), None);
    }

    fn mp4_atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn data_atom(pic: &[u8]) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 13, 0, 0, 0, 0];
        body.extend_from_slice(pic);
        mp4_atom(b"data", &body)
    }

    #[test]
    fn mp4_picture_is_the_first_jpeg_in_covr() {
        let png = b"\x89PNG\r\n\x1a\nPNGDATA!";
        let jpg = b"\xff\xd8\xff\xe0JPEGDATA";
        let mut covr_body = data_atom(png);
        covr_body.extend(data_atom(jpg));
        let ilst = mp4_atom(b"ilst", &mp4_atom(b"covr", &covr_body));
        let mut meta_body = vec![0u8; 4];
        meta_body.extend(mp4_atom(b"hdlr", &[0u8; 25]));
        meta_body.extend(ilst);
        let moov = mp4_atom(b"moov", &mp4_atom(b"udta", &mp4_atom(b"meta", &meta_body)));
        let mut file = mp4_atom(b"ftyp", b"M4A \0\0\0\0");
        file.extend(moov);
        file.extend(mp4_atom(b"mdat", &[1, 2, 3]));
        assert_eq!(span_of("a.m4a", &file).unwrap(), jpg);
    }

    fn id3_frame(id: &[u8; 4], body: &[u8], v4: bool) -> Vec<u8> {
        let mut v = id.to_vec();
        let n = body.len() as u32;
        if v4 {
            v.extend_from_slice(&[
                (n >> 21) as u8 & 0x7f,
                (n >> 14) as u8 & 0x7f,
                (n >> 7) as u8 & 0x7f,
                n as u8 & 0x7f,
            ]);
        } else {
            v.extend_from_slice(&n.to_be_bytes());
        }
        v.extend_from_slice(&[0, 0]);
        v.extend_from_slice(body);
        v
    }

    fn id3_tag(frames: &[u8], v4: bool) -> Vec<u8> {
        let n = frames.len() as u32 + 16;
        let mut v = vec![b'I', b'D', b'3', if v4 { 4 } else { 3 }, 0, 0];
        v.extend_from_slice(&[
            (n >> 21) as u8 & 0x7f,
            (n >> 14) as u8 & 0x7f,
            (n >> 7) as u8 & 0x7f,
            n as u8 & 0x7f,
        ]);
        v.extend_from_slice(frames);
        v.extend_from_slice(&[0u8; 16]);
        v.extend_from_slice(&[0xff, 0xfb, 0x90, 0]);
        v
    }

    #[test]
    fn mp3_picture_skips_the_apic_head() {
        let jpg = b"\xff\xd8\xffJPEG";
        for v4 in [false, true] {
            let mut latin = vec![0u8];
            latin.extend_from_slice(b"image/jpeg\0\x03cover\0");
            latin.extend_from_slice(jpg);
            let mut frames = id3_frame(b"TIT2", b"\0Song", v4);
            frames.extend(id3_frame(b"APIC", &latin, v4));
            assert_eq!(span_of("a.mp3", &id3_tag(&frames, v4)).unwrap(), jpg);

            let mut utf16 = vec![1u8];
            utf16.extend_from_slice(b"image/jpeg\0\x03\xff\xfec\0\0\0");
            utf16.extend_from_slice(jpg);
            let frames = id3_frame(b"APIC", &utf16, v4);
            assert_eq!(span_of("a.mp3", &id3_tag(&frames, v4)).unwrap(), jpg);
        }
    }

    #[test]
    fn mp3_png_then_jpeg_takes_the_jpeg() {
        let mut png = vec![0u8];
        png.extend_from_slice(b"image/png\0\x03\0\x89PNG\r\n\x1a\n");
        let mut jpg = vec![0u8];
        jpg.extend_from_slice(b"image/jpeg\0\x04\0\xff\xd8\xffJ");
        let mut frames = id3_frame(b"APIC", &png, false);
        frames.extend(id3_frame(b"APIC", &jpg, false));
        assert_eq!(
            span_of("a.mp3", &id3_tag(&frames, false)).unwrap(),
            b"\xff\xd8\xffJ"
        );
    }

    #[test]
    fn file_round_trips_and_follows_the_layout() {
        let a = jpeg(600, 600);
        let b = jpeg(100, 50);
        let mk = |pic: &[u8]| {
            let crc = crc32(0, pic);
            Entry {
                size: pic.len() as u32,
                quick: quick_key(pic),
                crc,
                adler: adler32(1, pic),
                blocks: large_block(pic, crc, 240).unwrap(),
            }
        };
        let (ea, eb) = (mk(&a), mk(&b));
        // the big one is fitted, the small one kept at its size
        assert_eq!(&ea.blocks[8..12], &[240, 0, 240, 0]);
        assert_eq!(&eb.blocks[8..12], &[100, 0, 50, 0]);
        let entries = settle(vec![ea.clone(), eb.clone(), ea.clone()]);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].size < entries[1].size);
        let file = encode(&entries, 240, 1_766_000_000);
        assert_eq!(le32(&file, 0), Some(MAGIC));
        assert_eq!(le32(&file, 24), Some(file.len() as u32));
        for i in 0..2 {
            let off = le32(&file, HEADER_SIZE + i * ENTRY_SIZE + 16).unwrap() as usize;
            assert_eq!(off % ALIGN, 0);
            assert!(off >= HEADER_SIZE + 2 * ENTRY_SIZE);
            assert_eq!(le32(&file, off), Some(BLOCK_MAGIC));
            // the block's crc is of its pixels
            let (w, h) = (
                u16::from_le_bytes([file[off + 8], file[off + 9]]) as usize,
                u16::from_le_bytes([file[off + 10], file[off + 11]]) as usize,
            );
            let px = &file[off + BLOCK_HEAD..off + BLOCK_HEAD + w * h * 2];
            assert_eq!(le32(&file, off + 12), Some(crc32(0, px)));
        }
        assert_eq!(decode(&file, 240).unwrap(), entries);
        assert_eq!(decode(&file, 176), None);
    }

    #[test]
    fn same_key_different_pictures_are_both_dropped() {
        let e = |crc| Entry {
            size: 10,
            quick: 1,
            crc,
            adler: 1,
            blocks: vec![],
        };
        assert!(settle(vec![e(1), e(2)]).is_empty());
        assert_eq!(settle(vec![e(1), e(1)]).len(), 1);
    }

    #[test]
    fn writes_only_for_a_build_that_reads_it_and_merges_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".rockbox")).unwrap();
        let info = |features: &str| {
            fs::write(
                root.join(".rockbox/rockbox-info.txt"),
                format!("Target: ipodvideo\nVersion: 3.0.0\nDistribution: RockWheel\nFeatures: albumart:{features}\n"),
            )
            .unwrap()
        };
        let song = |name: &str, w: u32| {
            let p = root.join(name);
            fs::write(&p, flac_with(&[("image/jpeg", 3, &jpeg(w, w))], b"")).unwrap();
            p
        };
        let a = song("a.flac", 300);
        let b = song("b.flac", 320);
        info("tagcache");
        assert!(
            write_for_songs(&Target::ipod(root), std::slice::from_ref(&a), &|_, _| {})
                .unwrap()
                .is_none()
        );
        info("tagcache:covers_inbox");
        let w = write_for_songs(&Target::ipod(root), &[a], &|_, _| {})
            .unwrap()
            .unwrap();
        assert_eq!((w.pictures, w.songs), (1, 1));
        // not read by the iPod yet: the next sync keeps its pictures
        let w = write_for_songs(&Target::ipod(root), &[b], &|_, _| {})
            .unwrap()
            .unwrap();
        assert_eq!((w.pictures, w.songs), (2, 1));
        assert!(!root.join(".rockbox").join(INBOX_TMP).exists());
    }
}
