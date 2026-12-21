//! Album artwork for the iPod Classic: `iPod_Control/Artwork/ArtworkDB` + `F<fmt>_<n>.ithmb`.
//!
//! Being ported from morgenman/RepriseOS-Sync-Tool `ipodsync/artwork.py` @ 477c54f
//! (GPL-3.0); see docs/ipod-artwork-plan.md. This file: picking each album's cover
//! source, and read-only tools (an art-source inventory and an ArtworkDB dump).
//! Writing is in `artwork_write`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;

use super::chunk::u32_at;

pub const ARTWORK_DIR: &str = "iPod_Control/Artwork";
pub const COVER_NAMES: [&str; 6] = [
    "cover",
    "folder",
    "front",
    "album",
    "albumart",
    "albumartlarge",
];
pub const IMAGE_EXTS: [&str; 3] = [".jpg", ".jpeg", ".png"];

/// The best cover image in a folder: by name (`COVER_NAMES` order, exact or as a
/// prefix), then the largest. Hidden files (`._*` AppleDouble included) are skipped.
pub fn folder_image(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<((usize, std::cmp::Reverse<u64>), PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let ext = super::tags::ext_of(&name);
        if !IMAGE_EXTS.contains(&ext.as_str()) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let stem = name[..name.len() - ext.len()].to_ascii_lowercase();
        let named = COVER_NAMES
            .iter()
            .position(|n| stem == *n || stem.starts_with(n))
            .unwrap_or(99);
        let rank = (named, std::cmp::Reverse(meta.len()));
        if best.as_ref().map(|(r, _)| rank < *r).unwrap_or(true) {
            best = Some((rank, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

/// An embedded picture: the front cover if there is one, else the first.
#[derive(Clone, Debug)]
pub struct Embedded {
    pub data: Vec<u8>,
    pub front: bool,
    pub mime: String,
}

pub fn embedded_image(path: &Path) -> Option<Embedded> {
    let file = crate::ipod::tags::open_tagged(path).ok()?;
    let mut first: Option<Embedded> = None;
    for tag in file.tags() {
        for p in tag.pictures() {
            let e = Embedded {
                data: p.data().to_vec(),
                front: p.pic_type() == PictureType::CoverFront,
                mime: p.mime_type().map(|m| m.to_string()).unwrap_or_default(),
            };
            if e.front {
                return Some(e);
            }
            first.get_or_insert(e);
        }
    }
    first
}

/// What an image file is, from its bytes: enough to tell what will decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageKind {
    /// "jpeg", "jpeg-progressive", "jpeg-arithmetic", "png", "webp", "gif", "bmp" or "unknown"
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
    /// JPEG colour components (1 grey, 3 YCbCr/RGB, 4 CMYK/YCCK); 0 when unknown.
    pub components: u8,
    /// The `image` crate (what the renderer will use) decodes it.
    pub decodes: bool,
}

pub fn image_kind(b: &[u8]) -> ImageKind {
    let decodes = image::load_from_memory(b).is_ok();
    let mut k = ImageKind {
        format: "unknown",
        width: 0,
        height: 0,
        components: 0,
        decodes,
    };
    if b.starts_with(&[0xFF, 0xD8]) {
        k.format = "jpeg";
        let mut i = 2;
        while i + 4 <= b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xFF || m == 0x01 || (0xD0..=0xD7).contains(&m) {
                i += if m == 0xFF { 1 } else { 2 };
                continue;
            }
            let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
                if i + 10 <= b.len() {
                    k.height = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                    k.width = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                    k.components = b[i + 9];
                }
                k.format = match m {
                    0xC2 | 0xC6 | 0xCA | 0xCE => "jpeg-progressive",
                    0xC9..=0xCB | 0xCD..=0xCF => "jpeg-arithmetic",
                    _ => "jpeg",
                };
                break;
            }
            i += 2 + len;
        }
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.len() >= 24 {
        k.format = "png";
        k.width = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        k.height = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        k.format = "webp";
    } else if b.starts_with(b"GIF8") {
        k.format = "gif";
    } else if b.starts_with(b"BM") {
        k.format = "bmp";
    }
    k
}

/// One album folder's art, for the phase A inventory.
#[derive(Clone, Debug)]
pub struct AlbumArt {
    /// Relative to the scanned root, '/'-separated.
    pub dir: String,
    pub tracks: usize,
    pub folder: Option<(String, u64, ImageKind)>,
    /// From the first track by name: (front cover?, mime, bytes, kind).
    pub embedded: Option<(bool, String, u64, ImageKind)>,
}

impl AlbumArt {
    /// The source upstream would use: the folder image, else the embedded art.
    pub fn source(&self) -> Option<&ImageKind> {
        self.folder
            .as_ref()
            .map(|f| &f.2)
            .or(self.embedded.as_ref().map(|e| &e.3))
    }
}

/// Every folder under `root` holding audio files, with its cover sources.
pub fn inventory(root: &Path) -> Vec<AlbumArt> {
    let mut by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for e in walkdir::WalkDir::new(root).into_iter().flatten() {
        let name = e.file_name().to_string_lossy();
        if !e.file_type().is_file() || name.starts_with('.') {
            continue;
        }
        if super::tags::is_media(&name) {
            by_dir
                .entry(e.path().parent().unwrap().to_path_buf())
                .or_default()
                .push(e.path().to_path_buf());
        }
    }
    by_dir
        .into_iter()
        .map(|(dir, mut tracks)| {
            tracks.sort();
            let rel = dir
                .strip_prefix(root)
                .unwrap_or(&dir)
                .to_string_lossy()
                .replace('\\', "/");
            let folder = folder_image(&dir).and_then(|p| {
                let b = std::fs::read(&p).ok()?;
                Some((
                    p.file_name()?.to_string_lossy().into_owned(),
                    b.len() as u64,
                    image_kind(&b),
                ))
            });
            let embedded = embedded_image(&tracks[0]).map(|e| {
                (
                    e.front,
                    e.mime.clone(),
                    e.data.len() as u64,
                    image_kind(&e.data),
                )
            });
            AlbumArt {
                dir: rel,
                tracks: tracks.len(),
                folder,
                embedded,
            }
        })
        .collect()
}

pub fn inventory_report(albums: &[AlbumArt]) -> Vec<String> {
    let mut out = Vec::new();
    let with_folder = albums.iter().filter(|a| a.folder.is_some()).count();
    let embedded_only = albums
        .iter()
        .filter(|a| a.folder.is_none() && a.embedded.is_some())
        .count();
    let none: Vec<&AlbumArt> = albums.iter().filter(|a| a.source().is_none()).collect();
    let undecodable: Vec<&AlbumArt> = albums
        .iter()
        .filter(|a| a.source().map(|k| !k.decodes).unwrap_or(false))
        .collect();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for k in albums.iter().filter_map(|a| a.source()) {
        let cmyk = if k.components == 4 { " cmyk" } else { "" };
        *kinds.entry(format!("{}{cmyk}", k.format)).or_default() += 1;
    }
    let small = albums
        .iter()
        .filter(|a| {
            a.source()
                .map(|k| k.width > 0 && k.width.min(k.height) < 320)
                .unwrap_or(false)
        })
        .count();
    let not_square = albums
        .iter()
        .filter(|a| {
            a.source()
                .map(|k| k.height > 0 && (k.width as f64 / k.height as f64 - 1.0).abs() > 0.05)
                .unwrap_or(false)
        })
        .count();
    out.push(format!(
        "{} album folders, {} tracks: {} with a folder image, {} with embedded art only, {} with none",
        albums.len(),
        albums.iter().map(|a| a.tracks).sum::<usize>(),
        with_folder,
        embedded_only,
        none.len()
    ));
    out.push(format!(
        "  source kinds: {}",
        kinds
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push(format!(
        "  {} won't decode, {} smaller than 320 px (Cover Flow), {} not square (will be cropped)",
        undecodable.len(),
        small,
        not_square
    ));
    for a in &none {
        out.push(format!("  no art: {}", a.dir));
    }
    for a in &undecodable {
        let k = a.source().unwrap();
        out.push(format!(
            "  won't decode ({}, {} components): {}",
            k.format, k.components, a.dir
        ));
    }
    let folder_names: BTreeMap<String, usize> = albums
        .iter()
        .filter_map(|a| a.folder.as_ref())
        .fold(BTreeMap::new(), |mut m, f| {
            *m.entry(f.0.to_ascii_lowercase()).or_default() += 1;
            m
        });
    out.push(format!(
        "  folder image names: {}",
        folder_names
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out
}

// ---------------------------------------------------------------- ArtworkDB dump

/// ArtworkDB list records: +8 is a child count, not a length.
const LIST_TAGS: [&[u8; 4]; 3] = [b"mhli", b"mhla", b"mhlf"];

fn tag_str(t: &[u8]) -> String {
    String::from_utf8_lossy(&t[..4]).into_owned()
}

/// One thumbnail reference (an mhni).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumb {
    pub format: u32,
    pub file: String,
    pub offset: u32,
    pub size: u32,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Debug, Default)]
pub struct ArtworkDbSummary {
    /// mhfd header bytes, for diffing against an iTunes-written one.
    pub mhfd_header: Vec<u8>,
    /// (format id, slot bytes) from the mhif records.
    pub formats: Vec<(u32, u32)>,
    /// (image id, song dbid, source bytes, thumbnails).
    pub images: Vec<(u32, u64, u32, Vec<Thumb>)>,
    pub albums: usize,
}

fn walk(
    b: &[u8],
    o: usize,
    end: usize,
    depth: usize,
    s: &mut ArtworkDbSummary,
    out: &mut Vec<String>,
) -> Result<usize> {
    if o + 12 > end {
        bail!("truncated record at {o:#x}");
    }
    let tag: [u8; 4] = b[o..o + 4].try_into().unwrap();
    let hlen = u32_at(b, o + 4) as usize;
    if hlen < 12 || o + hlen > end {
        bail!("bad header length for {} at {o:#x}", tag_str(&tag));
    }
    let pad = "  ".repeat(depth);
    if LIST_TAGS.contains(&&tag) {
        let n = u32_at(b, o + 8);
        out.push(format!("{pad}{} {n} items", tag_str(&tag)));
        let mut p = o + hlen;
        for _ in 0..n {
            p = walk(b, p, end, depth + 1, s, out)?;
        }
        return Ok(p);
    }
    if &tag == b"mhaf" {
        // +8 is not a length here (iTunes writes 0x3C); it is a leaf record
        out.push(format!("{pad}mhaf"));
        return Ok(o + hlen);
    }
    let total = u32_at(b, o + 8) as usize;
    if total < hlen || o + total > end {
        bail!("bad total length for {} at {o:#x}", tag_str(&tag));
    }
    let rec_end = o + total;
    match &tag {
        b"mhfd" => {
            s.mhfd_header = b[o..o + hlen].to_vec();
            out.push(format!(
                "{pad}mhfd header {hlen:#x}: {}",
                hex::encode(&b[o + 12..o + hlen])
            ));
        }
        b"mhsd" => out.push(format!(
            "{pad}mhsd type {}",
            u16::from_le_bytes([b[o + 12], b[o + 13]])
        )),
        b"mhii" => {
            let id = u32_at(b, o + 0x10);
            let dbid = u64::from_le_bytes(b[o + 0x14..o + 0x1C].try_into().unwrap());
            let src = u32_at(b, o + 0x30);
            s.images.push((id, dbid, src, Vec::new()));
            if s.images.len() <= 3 {
                out.push(format!(
                    "{pad}mhii id {id:#x} song dbid {dbid:#x} source {src} bytes"
                ));
            }
        }
        b"mhif" => {
            let fid = u32_at(b, o + 0x10);
            let size = u32_at(b, o + 0x14);
            s.formats.push((fid, size));
            out.push(format!("{pad}mhif format {fid} slot {size} bytes"));
        }
        b"mhia" => s.albums += 1,
        b"mhni" => {
            let format = u32_at(b, o + 0x10);
            let offset = u32_at(b, o + 0x14);
            let size = u32_at(b, o + 0x18);
            let vpad = u16::from_le_bytes([b[o + 0x1C], b[o + 0x1D]]);
            let hpad = u16::from_le_bytes([b[o + 0x1E], b[o + 0x1F]]);
            let height = u16::from_le_bytes([b[o + 0x20], b[o + 0x21]]).saturating_sub(vpad);
            let width = u16::from_le_bytes([b[o + 0x22], b[o + 0x23]]).saturating_sub(hpad);
            // its child: a string mhod with the ithmb name
            let mut file = String::new();
            let c = o + hlen;
            if c + 0x24 <= rec_end && &b[c..c + 4] == b"mhod" {
                let len = u32_at(b, c + 0x18) as usize;
                let enc = b[c + 0x1C];
                let data = &b[c + 0x24..(c + 0x24 + len).min(rec_end)];
                file = if enc == 2 {
                    let units: Vec<u16> = data
                        .chunks(2)
                        .map(|p| u16::from_le_bytes([p[0], *p.get(1).unwrap_or(&0)]))
                        .collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::from_utf8_lossy(data).into_owned()
                };
            }
            let t = Thumb {
                format,
                file,
                offset,
                size,
                width,
                height,
            };
            if s.images.len() <= 3 {
                out.push(format!("{pad}mhni {t:?}"));
            }
            if let Some(img) = s.images.last_mut() {
                img.3.push(t);
            }
            return Ok(rec_end);
        }
        b"mhod" => {
            // container mhods (type 2: mhni, type 6: mhaf) hold one record after the header
            let c = o + hlen;
            if c + 12 <= rec_end && &b[c..c + 2] == b"mh" {
                walk(b, c, rec_end, depth + 1, s, out)?;
            }
            return Ok(rec_end);
        }
        _ => {}
    }
    let mut p = o + hlen;
    while p + 12 <= rec_end && &b[p..p + 2] == b"mh" {
        p = walk(b, p, rec_end, depth + 1, s, out)?;
    }
    Ok(rec_end)
}

/// Parse an ArtworkDB; returns the summary and an indented outline.
pub fn dump_artwork_db(b: &[u8]) -> Result<(ArtworkDbSummary, Vec<String>)> {
    if b.len() < 12 || &b[..4] != b"mhfd" {
        bail!("not an ArtworkDB (no mhfd)");
    }
    let mut s = ArtworkDbSummary::default();
    let mut out = Vec::new();
    walk(b, 0, b.len(), 0, &mut s, &mut out)?;
    Ok((s, out))
}

/// Full phase A report on a mounted iPod: Artwork/ files, the ArtworkDB, its
/// consistency with the .ithmb files, and the iTunesDB's artwork links.
pub fn device_report(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let art = root.join(ARTWORK_DIR);
    let mut ithmb: BTreeMap<String, u64> = BTreeMap::new();
    match std::fs::read_dir(&art) {
        Err(_) => out.push(format!("{ARTWORK_DIR}: missing")),
        Ok(entries) => {
            let mut files: Vec<(String, u64)> = entries
                .flatten()
                .filter(|e| !e.file_name().to_string_lossy().starts_with("._"))
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        e.metadata().map(|m| m.len()).unwrap_or(0),
                    )
                })
                .collect();
            files.sort();
            out.push(format!("{ARTWORK_DIR}: {} files", files.len()));
            for (n, len) in &files {
                out.push(format!("  {n}  {len} bytes"));
                if n.ends_with(".ithmb") {
                    ithmb.insert(n.clone(), *len);
                }
            }
        }
    }
    match std::fs::read(art.join("ArtworkDB")) {
        Err(_) => out.push("ArtworkDB: none".into()),
        Ok(b) => match dump_artwork_db(&b) {
            Err(e) => out.push(format!("ArtworkDB: unreadable: {e}")),
            Ok((s, outline)) => {
                out.push(format!(
                    "ArtworkDB: {} images, {} album records, formats {:?}",
                    s.images.len(),
                    s.albums,
                    s.formats
                ));
                // Per format: images, and their distinct (width, height, size).
                type Shapes = std::collections::BTreeSet<(u16, u16, u32)>;
                let mut per_format: BTreeMap<u32, (usize, Shapes)> = BTreeMap::new();
                let mut bad = 0;
                for (_, _, _, thumbs) in &s.images {
                    for t in thumbs {
                        let e = per_format.entry(t.format).or_default();
                        e.0 += 1;
                        e.1.insert((t.width, t.height, t.size));
                        let name = t.file.trim_start_matches(':').to_string();
                        if ithmb
                            .get(&name)
                            .map(|len| (t.offset as u64 + t.size as u64) > *len)
                            .unwrap_or(true)
                        {
                            bad += 1;
                        }
                    }
                }
                for (f, (n, shapes)) in &per_format {
                    let shapes: Vec<String> = shapes
                        .iter()
                        .map(|(w, h, sz)| format!("{w}x{h}/{sz}B"))
                        .collect();
                    out.push(format!(
                        "  format {f}: {n} thumbnails, {}",
                        shapes.join(" ")
                    ));
                }
                out.push(format!("  thumbnails outside their .ithmb file: {bad}"));
                out.push("  outline (first images):".into());
                out.extend(outline.into_iter().map(|l| format!("    {l}")));
            }
        },
    }
    if let Ok(b) = std::fs::read(root.join("iPod_Control/iTunes/iTunesDB")) {
        if let Ok(db) = super::chunk::ITunesDb::from_bytes(&b) {
            let tracks = db.tracks();
            let linked = tracks.iter().filter(|m| m.get_u32(0x160) != 0).count();
            let ids: std::collections::BTreeSet<u32> = tracks
                .iter()
                .map(|m| m.get_u32(0x160))
                .filter(|&i| i != 0)
                .collect();
            out.push(format!(
                "iTunesDB: {} tracks, {} linked to artwork ({} distinct image ids)",
                tracks.len(),
                linked,
                ids.len()
            ));
        }
    }
    out
}

/// Print a report; for the ignored phase A tests.
pub fn print(lines: &[String]) -> String {
    let mut s = String::new();
    for l in lines {
        let _ = writeln!(s, "{l}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageOutputFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([20, 200, 30]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageOutputFormat::Jpeg(85))
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn folder_image_ranking() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::write(d.join("back.jpg"), vec![0u8; 900]).unwrap();
        fs::write(d.join("._cover.jpg"), vec![0u8; 10]).unwrap();
        fs::write(d.join("scan.png"), vec![0u8; 1000]).unwrap();
        assert_eq!(
            folder_image(d).unwrap().file_name().unwrap(),
            "scan.png",
            "largest when none is named"
        );
        fs::write(d.join("Folder.JPG"), vec![0u8; 10]).unwrap();
        assert_eq!(folder_image(d).unwrap().file_name().unwrap(), "Folder.JPG");
        fs::write(d.join("cover (front).jpg"), vec![0u8; 5]).unwrap();
        assert_eq!(
            folder_image(d).unwrap().file_name().unwrap(),
            "cover (front).jpg"
        );
        assert!(folder_image(&d.join("missing")).is_none());
    }

    #[test]
    fn image_kinds() {
        let k = image_kind(&jpeg(40, 30));
        assert_eq!(
            (k.format, k.width, k.height, k.components, k.decodes),
            ("jpeg", 40, 30, 3, true)
        );
        let k = image_kind(&png(12, 20));
        assert_eq!(
            (k.format, k.width, k.height, k.decodes),
            ("png", 12, 20, true)
        );
        let k = image_kind(b"RIFF\0\0\0\0WEBPVP8 ");
        assert_eq!((k.format, k.decodes), ("webp", false));
    }

    #[test]
    fn inventory_finds_sources() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = root.join("Artist/With Cover");
        let b = root.join("Artist/No Art");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let wav = crate::ipod::tests::wav(44_100, 16, 50);
        fs::write(a.join("01.wav"), &wav).unwrap();
        fs::write(a.join("cover.jpg"), jpeg(500, 500)).unwrap();
        fs::write(b.join("01.wav"), &wav).unwrap();
        fs::write(b.join("02.wav"), &wav).unwrap();
        let albums = inventory(root);
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0].dir, "Artist/No Art");
        assert!(albums[0].source().is_none());
        assert_eq!(albums[0].tracks, 2);
        assert_eq!(albums[1].folder.as_ref().unwrap().0, "cover.jpg");
        let report = inventory_report(&albums);
        assert!(report[0].contains("2 album folders, 3 tracks: 1 with a folder image, 0 with embedded art only, 1 with none"), "{report:?}");
        assert!(
            report.iter().any(|l| l == "  no art: Artist/No Art"),
            "{report:?}"
        );
    }

    /// A small ArtworkDB shaped like upstream's writer output: one image, two formats.
    fn sample_artwork_db() -> Vec<u8> {
        fn hdr(tag: &[u8; 4], hlen: usize) -> Vec<u8> {
            let mut h = vec![0u8; hlen];
            h[..4].copy_from_slice(tag);
            h[4..8].copy_from_slice(&(hlen as u32).to_le_bytes());
            h
        }
        fn set(h: &mut [u8], o: usize, v: u32) {
            h[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn mhni(fid: u32, off: u32, size: u32, w: u16, hgt: u16) -> Vec<u8> {
            let name: Vec<u8> = format!(":F{fid}_1.ithmb")
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            let mut s = hdr(b"mhod", 0x24);
            s[4..8].copy_from_slice(&0x18u32.to_le_bytes());
            set(&mut s, 8, (0x24 + name.len()) as u32);
            s[12] = 3;
            set(&mut s, 0x18, name.len() as u32);
            s[0x1C] = 2;
            s.extend(&name);
            let mut h = hdr(b"mhni", 0x4C);
            set(&mut h, 8, (0x4C + s.len()) as u32);
            set(&mut h, 0x10, fid);
            set(&mut h, 0x14, off);
            set(&mut h, 0x18, size);
            h[0x20..0x22].copy_from_slice(&hgt.to_le_bytes());
            h[0x22..0x24].copy_from_slice(&w.to_le_bytes());
            h.extend(s);
            let mut c = hdr(b"mhod", 0x18);
            set(&mut c, 8, (0x18 + h.len()) as u32);
            c[12] = 2;
            c.extend(h);
            c
        }
        let kids = [
            mhni(1061, 0, 6160, 55, 55),
            mhni(1055, 32768, 32768, 128, 128),
        ]
        .concat();
        let mut ii = hdr(b"mhii", 0x98);
        set(&mut ii, 8, (0x98 + kids.len()) as u32);
        set(&mut ii, 0x0C, 2);
        set(&mut ii, 0x10, 0x64);
        ii[0x14..0x1C].copy_from_slice(&0x1234u64.to_le_bytes());
        set(&mut ii, 0x30, 4417);
        ii.extend(kids);
        let mut li = hdr(b"mhli", 0x5C);
        set(&mut li, 8, 1);
        li.extend(ii);
        let mut sd = hdr(b"mhsd", 0x60);
        set(&mut sd, 8, (0x60 + li.len()) as u32);
        sd[12] = 1;
        sd.extend(li);
        let mut lf = hdr(b"mhlf", 0x5C);
        set(&mut lf, 8, 1);
        let mut f = hdr(b"mhif", 0x7C);
        set(&mut f, 8, 0x7C);
        set(&mut f, 0x10, 1061);
        set(&mut f, 0x14, 6160);
        lf.extend(f);
        let mut sd3 = hdr(b"mhsd", 0x60);
        set(&mut sd3, 8, (0x60 + lf.len()) as u32);
        sd3[12] = 3;
        sd3.extend(lf);
        let body = [sd, sd3].concat();
        let mut fd = hdr(b"mhfd", 0x84);
        set(&mut fd, 8, (0x84 + body.len()) as u32);
        set(&mut fd, 0x10, 6);
        fd.extend(body);
        fd
    }

    #[test]
    fn dump_parses_images_and_formats() {
        let (s, outline) = dump_artwork_db(&sample_artwork_db()).unwrap();
        assert_eq!(s.formats, vec![(1061, 6160)]);
        assert_eq!(s.images.len(), 1);
        let (id, dbid, src, thumbs) = &s.images[0];
        assert_eq!((*id, *dbid, *src), (0x64, 0x1234, 4417));
        assert_eq!(
            thumbs[0],
            Thumb {
                format: 1061,
                file: ":F1061_1.ithmb".into(),
                offset: 0,
                size: 6160,
                width: 55,
                height: 55
            }
        );
        assert_eq!(thumbs[1].format, 1055);
        assert_eq!(s.mhfd_header[0x10], 6);
        assert!(
            outline.iter().any(|l| l.contains("mhsd type 3")),
            "{outline:?}"
        );
        assert!(dump_artwork_db(b"mhbd").is_err());
    }

    #[test]
    fn device_report_checks_ithmb_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let art = dir.path().join(ARTWORK_DIR);
        fs::create_dir_all(&art).unwrap();
        fs::write(art.join("ArtworkDB"), sample_artwork_db()).unwrap();
        fs::write(art.join("F1061_1.ithmb"), vec![0u8; 6160]).unwrap();
        fs::write(art.join("F1055_1.ithmb"), vec![0u8; 100]).unwrap(); // truncated
        let r = device_report(dir.path());
        assert!(
            r.iter()
                .any(|l| l == "  thumbnails outside their .ithmb file: 1"),
            "{r:?}"
        );
        assert!(
            r.iter()
                .any(|l| l.contains("format 1061: 1 thumbnails, 55x55/6160B")),
            "{r:?}"
        );
    }

    /// Phase A on a real iPod:
    /// `MEDIA_FERRY_IPOD_ROOT=/Volumes/IPOD cargo test --lib artwork_phase_a -- --ignored --nocapture`
    /// Read-only. Set MEDIA_FERRY_ART_DIR instead to inventory a library folder.
    #[test]
    #[ignore]
    fn artwork_phase_a() {
        if let Ok(root) = std::env::var("MEDIA_FERRY_IPOD_ROOT") {
            let root = Path::new(&root);
            eprintln!("== device\n{}", print(&device_report(root)));
            eprintln!(
                "== Music/\n{}",
                print(&inventory_report(&inventory(&root.join("Music"))))
            );
        }
        if let Ok(dir) = std::env::var("MEDIA_FERRY_ART_DIR") {
            eprintln!(
                "== {dir}\n{}",
                print(&inventory_report(&inventory(Path::new(&dir))))
            );
        }
    }
}
