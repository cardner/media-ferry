//! Pictures in the terminal, for the player artwork on the Devices screen.
//!
//! Terminals that can show images get each player's PNG itself:
//!
//! * the Kitty graphics protocol: kitty, Ghostty. Each picture is sent once
//!   with an id; afterwards only placements are added and removed.
//! * iTerm2 inline images: iTerm2, WezTerm. The picture is sent each time
//!   it is placed and sits in the text grid until those cells are redrawn.
//!
//! Other terminals, and tmux or screen (which don't pass images through),
//! get pixel sprites drawn in text instead. `MEDIA_FERRY_IMAGES` chooses by
//! hand: `kitty`, `iterm`, or `off`.

use std::io::{self, Write};

/// How the terminal shows pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Kitty,
    Iterm,
}

/// The picture protocol of the terminal we run in, from the environment.
pub fn detect() -> Option<Protocol> {
    detect_from(|name| std::env::var(name).ok())
}

fn detect_from(var: impl Fn(&str) -> Option<String>) -> Option<Protocol> {
    match var("MEDIA_FERRY_IMAGES")
        .or_else(|| var("WALKMAN_SYNC_IMAGES"))
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("kitty") => return Some(Protocol::Kitty),
        Some("iterm" | "iterm2") => return Some(Protocol::Iterm),
        Some("off" | "none" | "blocks" | "0") => return None,
        _ => {}
    }
    // Multiplexers swallow image escapes.
    if var("TMUX").is_some() || var("STY").is_some() {
        return None;
    }
    let term = var("TERM").unwrap_or_default();
    let program = var("TERM_PROGRAM").unwrap_or_default();
    if term.contains("kitty") || var("KITTY_WINDOW_ID").is_some() {
        return Some(Protocol::Kitty);
    }
    if term.contains("ghostty")
        || program.eq_ignore_ascii_case("ghostty")
        || var("GHOSTTY_RESOURCES_DIR").is_some()
    {
        return Some(Protocol::Kitty);
    }
    if program == "iTerm.app"
        || var("LC_TERMINAL").as_deref() == Some("iTerm2")
        || program == "WezTerm"
    {
        return Some(Protocol::Iterm);
    }
    None
}

/// A picture to show: `image` (a small id naming the picture), its PNG, and
/// the cells it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub image: u32,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

/// What the terminal is showing now, so a frame only sends what changed.
pub struct Images {
    protocol: Protocol,
    sent: std::collections::HashSet<u32>,
    shown: Vec<Placement>,
}

impl Images {
    pub fn new(protocol: Protocol) -> Images {
        Images {
            protocol,
            sent: Default::default(),
            shown: Vec::new(),
        }
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// True when `wanted` differs from what is on screen. With iTerm2 the
    /// caller must redraw the whole screen first, to wipe the old pictures
    /// out of the text grid.
    pub fn changed(&self, wanted: &[Placement]) -> bool {
        self.shown != wanted
    }

    /// True when every picture in `wanted` lies exactly where one is now, so
    /// each covers the old one and nothing has to be wiped out first.
    pub fn same_spots(&self, wanted: &[Placement]) -> bool {
        let spot = |p: &Placement| (p.x, p.y, p.cols, p.rows);
        self.shown.iter().map(spot).eq(wanted.iter().map(spot))
    }

    /// Show exactly `wanted`; `png(image)` gives a picture's bytes. Writes
    /// nothing when the screen already matches.
    pub fn show(
        &mut self,
        out: &mut impl Write,
        wanted: &[Placement],
        png: impl Fn(u32) -> std::sync::Arc<Vec<u8>>,
    ) -> io::Result<()> {
        if !self.changed(wanted) {
            return Ok(());
        }
        let mut buf = Vec::new();
        match self.protocol {
            Protocol::Kitty => {
                if !self.shown.is_empty() {
                    buf.extend_from_slice(KITTY_DELETE_ALL);
                }
                for (n, p) in wanted.iter().enumerate() {
                    if self.sent.insert(p.image) {
                        kitty_transmit(&mut buf, p.image, &png(p.image));
                    }
                    move_to(&mut buf, p.x, p.y);
                    // C=1: leave the cursor where it is; z=1: above text.
                    write!(
                        buf,
                        "\x1b_Ga=p,i={},p={},c={},r={},C=1,z=1,q=2\x1b\\",
                        p.image,
                        n + 1,
                        p.cols,
                        p.rows
                    )?;
                }
            }
            Protocol::Iterm => {
                for p in wanted {
                    let data = png(p.image);
                    move_to(&mut buf, p.x, p.y);
                    write!(
                        buf,
                        "\x1b]1337;File=inline=1;size={};width={};height={};preserveAspectRatio=1:",
                        data.len(),
                        p.cols,
                        p.rows
                    )?;
                    base64(&mut buf, &data);
                    buf.push(0x07);
                }
            }
        }
        out.write_all(&buf)?;
        out.flush()?;
        self.shown = wanted.to_vec();
        Ok(())
    }

    /// Take every picture off the screen (Kitty keeps them in memory until
    /// they are deleted, even across the alternate screen).
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.protocol == Protocol::Kitty {
            out.write_all(KITTY_DELETE_ALL)?;
            out.flush()?;
        }
        self.shown.clear();
        Ok(())
    }

    /// Forget what is on screen, after the terminal was cleared or resized.
    pub fn forget_shown(&mut self) {
        self.shown.clear();
    }
}

/// Delete every placement, keeping the pictures' data for reuse.
const KITTY_DELETE_ALL: &[u8] = b"\x1b_Ga=d,d=a,q=2\x1b\\";

/// Send a PNG under `id`, in chunks of at most 4096 base64 bytes.
fn kitty_transmit(buf: &mut Vec<u8>, id: u32, png: &[u8]) {
    let mut data = Vec::with_capacity(png.len() * 4 / 3 + 4);
    base64(&mut data, png);
    let chunks: Vec<&[u8]> = data.chunks(4096).collect();
    for (n, chunk) in chunks.iter().enumerate() {
        let more = u8::from(n + 1 < chunks.len());
        if n == 0 {
            let _ = write!(buf, "\x1b_Ga=t,f=100,t=d,i={id},q=2,m={more};");
        } else {
            let _ = write!(buf, "\x1b_Gm={more};");
        }
        buf.extend_from_slice(chunk);
        buf.extend_from_slice(b"\x1b\\");
    }
}

fn move_to(buf: &mut Vec<u8>, x: u16, y: u16) {
    let _ = write!(buf, "\x1b[{};{}H", y + 1, x + 1);
}

pub(crate) fn base64(out: &mut Vec<u8>, data: &[u8]) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63]);
        out.push(TABLE[(n >> 12) as usize & 63]);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63]
        } else {
            b'='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63]
        } else {
            b'='
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn detects_picture_terminals() {
        assert_eq!(
            detect_from(env(&[("TERM", "xterm-kitty")])),
            Some(Protocol::Kitty)
        );
        assert_eq!(
            detect_from(env(&[("TERM_PROGRAM", "ghostty")])),
            Some(Protocol::Kitty)
        );
        assert_eq!(
            detect_from(env(&[("TERM_PROGRAM", "iTerm.app")])),
            Some(Protocol::Iterm)
        );
        assert_eq!(
            detect_from(env(&[("TERM_PROGRAM", "WezTerm")])),
            Some(Protocol::Iterm)
        );
        assert_eq!(
            detect_from(env(&[("TERM_PROGRAM", "Apple_Terminal")])),
            None
        );
        assert_eq!(detect_from(env(&[("TERM", "xterm-256color")])), None);
        // tmux swallows the escapes; the override wins over everything.
        assert_eq!(
            detect_from(env(&[("TERM_PROGRAM", "iTerm.app"), ("TMUX", "1")])),
            None
        );
        assert_eq!(
            detect_from(env(&[
                ("TERM_PROGRAM", "iTerm.app"),
                ("MEDIA_FERRY_IMAGES", "off")
            ])),
            None
        );
        assert_eq!(
            detect_from(env(&[("MEDIA_FERRY_IMAGES", "Kitty")])),
            Some(Protocol::Kitty)
        );
    }

    #[test]
    fn base64_matches_the_standard() {
        let enc = |s: &[u8]| {
            let mut out = Vec::new();
            base64(&mut out, s);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(enc(b""), "");
        assert_eq!(enc(b"f"), "Zg==");
        assert_eq!(enc(b"fo"), "Zm8=");
        assert_eq!(enc(b"foo"), "Zm9v");
        assert_eq!(enc(b"foobar"), "Zm9vYmFy");
    }

    fn place(image: u32, x: u16) -> Placement {
        Placement {
            image,
            x,
            y: 2,
            cols: 20,
            rows: 16,
        }
    }

    #[test]
    fn kitty_sends_each_picture_once_and_only_redraws_changes() {
        let png = |_: u32| Arc::new(vec![7u8; 5000]);
        let mut images = Images::new(Protocol::Kitty);
        let mut out = Vec::new();
        images
            .show(&mut out, &[place(1, 0), place(2, 30)], png)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("a=t,").count(), 2, "both pictures sent");
        assert!(text.contains("m=1;"), "big pictures are chunked");
        assert!(text.contains("\x1b[3;1H\x1b_Ga=p,i=1,p=1,c=20,r=16"));
        assert!(!text.contains("a=d"), "nothing to delete yet");

        let mut out = Vec::new();
        images
            .show(&mut out, &[place(1, 0), place(2, 30)], png)
            .unwrap();
        assert!(out.is_empty(), "same screen: nothing written");

        assert!(images.same_spots(&[place(5, 0), place(6, 30)]));
        assert!(!images.same_spots(&[place(1, 0)]));
        assert!(!images.same_spots(&[place(1, 1), place(2, 30)]));

        let mut out = Vec::new();
        images.show(&mut out, &[place(2, 0)], png).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b_Ga=d,d=a"), "old placements removed");
        assert!(!text.contains("a=t,"), "picture 2 is not sent again");

        let mut out = Vec::new();
        images.clear(&mut out).unwrap();
        assert_eq!(out, KITTY_DELETE_ALL);
    }

    #[test]
    fn iterm_sends_the_picture_inline_at_the_card() {
        let png = |_: u32| Arc::new(b"PNGDATA".to_vec());
        let mut images = Images::new(Protocol::Iterm);
        let mut out = Vec::new();
        images.show(&mut out, &[place(1, 4)], png).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b[3;5H\x1b]1337;File=inline=1;size=7;width=20;height=16;"));
        assert!(text.ends_with("UE5HREFUQQ==\x07"));
    }
}
