//! The `.wma` (ASF) file around [`super::wmal`]'s packets, laid out as a Zune
//! needs it: one packet of audio in each ASF packet, 3 s of preroll, and an
//! index with an entry a second.
//!
//! Ported from `libavformat/asfenc.c` in
//! <https://github.com/magicisinthehole/FFmpeg-with-WMA-Lossless-Enc>
//! (branch `wma-lossless-encoder`, 72e6589c0), Copyright (c) 2000, 2001
//! Fabrice Bellard and the FFmpeg developers, LGPL-2.1-or-later. No tags or
//! cover go in: the Zune gets those over MTP.

use std::io::{self, Seek, SeekFrom, Write};

use super::wmal::{Encoder, Packet, DECODE_FLAGS};

const PREROLL_MS: u64 = 3000;
/// What an ASF packet adds to the audio packet in it.
const OVERHEAD: usize = 31;
/// Audio shorter than the ASF packet by this much or more goes in the
/// "multiple payloads" form, which says how long it is.
const MULTI_HEADERS: usize = 46;
/// Stated until the real rate is known; also in the stream's header.
const NOMINAL_BITRATE: u32 = 1_152_000;
const DATA_HEADER: u64 = 50;

const HEADER: [u8; 16] = *b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
const FILE: [u8; 16] = *b"\xA1\xDC\xAB\x8C\x47\xA9\xCF\x11\x8E\xE4\x00\xC0\x0C\x20\x53\x65";
const EXTENSION: [u8; 16] = *b"\xB5\x03\xBF\x5F\x2E\xA9\xCF\x11\x8E\xE3\x00\xC0\x0C\x20\x53\x65";
const EXTENSION_2: [u8; 16] = *b"\x11\xD2\xD3\xAB\xBA\xA9\xCF\x11\x8E\xE6\x00\xC0\x0C\x20\x53\x65";
const EXT_STREAM: [u8; 16] = *b"\xCB\xA5\xE6\x14\x72\xC6\x32\x43\x83\x99\xA9\x69\x52\x06\x5B\x5A";
const METADATA: [u8; 16] = *b"\xEA\xCB\xF8\xC5\xAF\x5B\x77\x48\x84\x67\xAA\x8C\x44\xFA\x4C\xCA";
const EXT_CONTENT: [u8; 16] = *b"\x40\xA4\xD0\xD2\x07\xE3\xD2\x11\x97\xF0\x00\xA0\xC9\x5E\xA8\x50";
const STREAM: [u8; 16] = *b"\x91\x07\xDC\xB7\xB7\xA9\xCF\x11\x8E\xE6\x00\xC0\x0C\x20\x53\x65";
const AUDIO: [u8; 16] = *b"\x40\x9E\x69\xF8\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
const AUDIO_SPREAD: [u8; 16] = *b"\x50\xCD\xC3\xBF\x8F\x61\xCF\x11\x8B\xB2\x00\xAA\x00\xB4\xE2\x20";
const CODECS: [u8; 16] = *b"\x40\x52\xD1\x86\x1D\x31\xD0\x11\xA3\xA4\x00\xA0\xC9\x03\x48\xF6";
const CODECS_2: [u8; 16] = *b"\x41\x52\xD1\x86\x1D\x31\xD0\x11\xA3\xA4\x00\xA0\xC9\x03\x48\xF6";
const BITRATES: [u8; 16] = *b"\xCE\x75\xF8\x7B\x8D\x46\xD1\x11\x8D\x82\x00\x60\x97\xC9\xA2\xB2";
const DATA: [u8; 16] = *b"\x36\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C";
const INDEX: [u8; 16] = *b"\x90\x08\x00\x33\xB1\xE5\xCF\x11\x89\xF4\x00\xA0\xC9\x03\x49\xCB";

/// Attribute value types.
const TEXT: u16 = 0;
const BYTES: u16 = 1;
const BOOL: u16 = 2;
const DWORD: u16 = 3;

/// Little-endian fields.
#[derive(Default)]
struct Buf(Vec<u8>);

impl Buf {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    fn raw(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    /// An object: its id, its whole length, its body.
    fn object(&mut self, id: &[u8; 16], body: &Buf) -> &mut Self {
        self.raw(id).u64(24 + body.0.len() as u64).raw(&body.0)
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Rates that change once the whole song is written.
struct Rates {
    average: u32,
    peak: u32,
    average_buffer_ms: u32,
    peak_buffer_ms: u32,
}

/// Writes a `.wma` as packets come: a header with blanks, the packets, then
/// (in [`Self::finish`]) the index and the header again, filled in.
pub struct Writer<W: Write + Seek> {
    out: W,
    rate: u32,
    channels: usize,
    block: usize,
    packets: u32,
    /// When each packet starts, in ms.
    times: Vec<u64>,
    end_ms: u64,
    header_len: u64,
    /// Per second: the last packet before it a player can start at.
    index: Vec<u32>,
    last_key: u32,
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(out: W, rate: u32, channels: usize) -> io::Result<Self> {
        let mut w = Writer {
            out,
            rate,
            channels,
            block: super::wmal::packet_size(rate),
            packets: 0,
            times: Vec::new(),
            end_ms: 0,
            header_len: 0,
            index: Vec::new(),
            last_key: 0,
        };
        let head = w.header(0, 0, 0);
        w.header_len = head.len() as u64;
        w.out.write_all(&head)?;
        Ok(w)
    }

    /// Bytes of each ASF packet.
    fn packet_len(&self) -> usize {
        self.block + OVERHEAD
    }

    fn ms(&self, samples: u64) -> u64 {
        (samples * 1000 + self.rate as u64 / 2) / self.rate as u64
    }

    pub fn packet(&mut self, p: &Packet) -> io::Result<()> {
        let start = self.ms(p.start);
        let length = self.ms(p.samples as u64);
        let size = self.packet_len();
        let len = p.data.len();
        let multi = len < size - MULTI_HEADERS;

        let mut b = Buf::default();
        b.raw(&[0x82, 0, 0]); // error correction data: none
        if multi {
            b.u8(0x01 | 0x10); // several payloads; padding length in 2 bytes
        } else {
            b.u8(0x08); // padding length in 1 byte
        }
        b.u8(0x5D); // sizes of the payload header's fields
        let head = if multi { 11 + 2 + 1 + 17 } else { 11 + 1 + 15 };
        let padding = size - head - len;
        if multi {
            b.u16(padding as u16);
        } else {
            b.u8(padding as u8);
        }
        b.u32(start as u32).u16(length as u16);
        if multi {
            b.u8(0x80 | 1);
        }
        b.u8(1 | if p.key { 0x80 } else { 0 });
        b.u8((self.packets + 1) as u8);
        b.u32(0).u8(8).u32(len as u32);
        b.u32((start + PREROLL_MS) as u32);
        if multi {
            b.u16(len as u16);
        }
        b.raw(&p.data);
        b.0.resize(size, 0);
        self.out.write_all(&b.0)?;

        if p.key {
            let second = (start + PREROLL_MS).div_ceil(1000) as usize;
            if self.index.is_empty() {
                self.last_key = self.packets;
            }
            if second > self.index.len() {
                self.index.resize(second, self.last_key);
            }
            self.last_key = self.packets;
        }
        self.end_ms = self.end_ms.max(start + length);
        self.times.push(start);
        self.packets += 1;
        Ok(())
    }

    /// Writes the index and the final header. `peak` and `loudness` (RMS × √2)
    /// are the song's, for players that even out loudness.
    pub fn finish(mut self, peak: u32, loudness: u32) -> io::Result<W> {
        let last = self
            .times
            .last()
            .map_or(0, |t| (t + PREROLL_MS).div_ceil(1000) as usize + 1);
        if last > self.index.len() {
            self.index.resize(last, self.last_key);
        }
        let mut b = Buf::default();
        b.raw(&[0; 16]).u64(10_000_000);
        b.u32(1).u32(self.index.len() as u32);
        for &p in &self.index {
            b.u32(p).u16(1);
        }
        let mut o = Buf::default();
        o.object(&INDEX, &b);
        self.out.write_all(&o.0)?;
        let size = self.out.stream_position()?;
        let head = self.header(size, peak, loudness);
        debug_assert_eq!(head.len() as u64, self.header_len);
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&head)?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn rates(&self) -> Rates {
        let packet = self.packet_len() as u64;
        if self.packets < 2 || self.end_ms == 0 {
            return Rates {
                average: NOMINAL_BITRATE,
                peak: NOMINAL_BITRATE,
                average_buffer_ms: 5000,
                peak_buffer_ms: 5000,
            };
        }
        let average = (self.packets as u64 * packet * 8000 / self.end_ms) as u32;
        // the busiest 5 seconds
        let (mut peak, mut j) = (average as u64, 0);
        for i in 1..self.times.len() {
            while j + 1 < i && self.times[i] - self.times[j + 1] >= 5000 {
                j += 1;
            }
            let ms = self.times[i] - self.times[j];
            if ms > 0 {
                peak = peak.max((i - j) as u64 * packet * 8000 / ms);
            }
        }
        // the most a buffer drained at the average rate ever holds
        let (mut level, mut most, mut before) = (0i64, 0i64, self.times[0]);
        for &t in &self.times {
            level = (level - (average as u64 * (t - before) / 8000) as i64).max(0);
            level += self.block as i64;
            most = most.max(level);
            before = t;
        }
        Rates {
            average,
            peak: peak.min(i32::MAX as u64) as u32,
            average_buffer_ms: (most as u64 * 8000 / average as u64 + 1).max(1000) as u32,
            peak_buffer_ms: 1570,
        }
    }

    /// How long to buffer when reading at `bps`.
    fn buffer_ms(&self, bps: u64) -> u32 {
        let packet = self.packet_len() as u64;
        let short = self
            .times
            .iter()
            .enumerate()
            .map(|(i, t)| (i as u64 * packet).saturating_sub(bps * t / 8000))
            .max()
            .unwrap_or(0);
        (short.max(packet) * 8000 / bps) as u32
    }

    /// The header and the start of the data object. Always the same length.
    fn header(&self, file_size: u64, peak: u32, loudness: u32) -> Vec<u8> {
        let r = self.rates();
        let packet = self.packet_len() as u32;
        let duration = self.end_ms * 10_000;
        let full = duration + PREROLL_MS * 10_000;

        let mut file = Buf::default();
        file.raw(&[0; 16]).u64(file_size);
        // made: fixed (2009-09-15), so the same song always gives the same file
        file.u64(128_974_464_000_000_000);
        file.u64(self.packets as u64).u64(full).u64(duration);
        file.u64(PREROLL_MS)
            .u32(2)
            .u32(packet)
            .u32(packet)
            .u32(r.peak);

        let mut stream = Buf::default();
        stream.u64(0).u64(0);
        stream.u32(r.average).u32(r.average_buffer_ms).u32(0);
        stream
            .u32(r.peak / 5000 * 5000)
            .u32(r.peak_buffer_ms)
            .u32(0);
        stream.u32(self.block as u32).u32(2).u16(1).u16(0);
        stream.u64(full / (self.packets as u64).max(1));
        stream.u16(0).u16(0);

        let mut meta = Buf::default();
        meta.u16(6);
        let mut attr = |name: &str, kind: u16, value: &[u8]| {
            let name = utf16(name);
            meta.u16(0).u16(1).u16(name.len() as u16).u16(kind);
            meta.u32(value.len() as u32).raw(&name).raw(value);
        };
        attr("IsVBR", BOOL, &1u16.to_le_bytes());
        attr("DeviceConformanceTemplate", TEXT, &utf16("N1"));
        attr("WM/WMADRCPeakReference", DWORD, &peak.to_le_bytes());
        attr("WM/WMADRCPeakTarget", DWORD, &peak.to_le_bytes());
        attr("WM/WMADRCAverageReference", DWORD, &loudness.to_le_bytes());
        attr("WM/WMADRCAverageTarget", DWORD, &loudness.to_le_bytes());

        let mut inner = Buf::default();
        inner.object(&EXT_STREAM, &stream).object(&METADATA, &meta);
        let mut ext = Buf::default();
        ext.raw(&EXTENSION_2).u16(6);
        ext.u32(inner.0.len() as u32).raw(&inner.0);

        let mut content = Buf::default();
        content.u16(7);
        let mut tag = |name: &str, kind: u16, value: &[u8]| {
            let name = utf16(name);
            content.u16(name.len() as u16).raw(&name);
            content.u16(kind).u16(value.len() as u16).raw(value);
        };
        tag("WMFSDKNeeded", TEXT, &utf16("0.0.0.0000"));
        tag("DeviceConformanceTemplate", TEXT, &utf16("N1"));
        tag("WMFSDKVersion", TEXT, &utf16("12.0.18362.778"));
        tag("IsVBR", BOOL, &1u32.to_le_bytes());
        tag("WM/ToolName", TEXT, &utf16("Media Ferry"));
        tag("WM/ToolVersion", TEXT, &utf16("1"));
        let mut buckets = Buf::default();
        buckets.u16(0);
        for bps in [
            24_000, 30_000, 45_000, 58_000, 115_200, 240_000, 350_000, 500_000, 730_000, 1_000_000,
            1_400_000, 2_100_000, 5_000_000, 10_000_000,
        ] {
            buckets.u32(bps).u32(self.buffer_ms(bps as u64));
        }
        tag("ASFLeakyBucketPairs", BYTES, &buckets.0);

        let mut audio = Buf::default();
        audio.raw(&AUDIO).raw(&AUDIO_SPREAD).u64(0);
        audio.u32(18 + 18).u32(8).u16(1).u32(0);
        // WAVEFORMATEX, then the codec's own 18 bytes
        audio.u16(0x0163).u16(self.channels as u16).u32(self.rate);
        audio
            .u32(NOMINAL_BITRATE / 8)
            .u16(self.block as u16)
            .u16(16);
        audio.u16(18).u16(16);
        audio.u32(if self.channels == 2 { 3 } else { 4 });
        audio.u64(0).u16(DECODE_FLAGS).u16(0);
        audio.u8(1).u16(self.block as u16).u16(self.block as u16);
        audio.u16(1).u8(0);

        let mut codec = Buf::default();
        codec.raw(&CODECS_2).u32(1).u16(2);
        for text in [
            "Windows Media Audio 9.2 Lossless".to_string(),
            format!(
                "VBR Quality 100, {} kHz, {} channel 16 bit 1-pass VBR",
                self.rate / 1000,
                self.channels
            ),
        ] {
            let text = utf16(&text);
            codec.u16((text.len() / 2) as u16).raw(&text);
        }
        codec.u16(2).u16(0x0163);

        let mut rates = Buf::default();
        rates.u16(1).u16(1).u32(r.peak);

        let mut body = Buf::default();
        body.u32(6).u8(1).u8(2);
        body.object(&FILE, &file)
            .object(&EXTENSION, &ext)
            .object(&EXT_CONTENT, &content)
            .object(&STREAM, &audio)
            .object(&CODECS, &codec)
            .object(&BITRATES, &rates);
        let mut out = Buf::default();
        out.object(&HEADER, &body);
        out.raw(&DATA);
        out.u64(DATA_HEADER + self.packets as u64 * packet as u64);
        out.raw(&[0; 16]).u64(self.packets as u64).u8(1).u8(1);
        out.0
    }
}

/// A whole song: interleaved 16-bit PCM read from `pcm` to a `.wma` in `out`.
/// Returns the samples (per channel) written.
pub fn encode<R: io::Read, W: Write + Seek>(
    mut pcm: R,
    out: W,
    rate: u32,
    channels: usize,
) -> io::Result<u64> {
    let mut enc = Encoder::new(rate, channels);
    let mut file = Writer::new(out, rate, channels)?;
    let (mut packets, mut samples) = (Vec::new(), 0u64);
    let whole = 2 * channels;
    let mut buf = vec![0u8; 1 << 16];
    let mut held = 0; // bytes of a sample cut in two by a read
    loop {
        let n = match pcm.read(&mut buf[held..]) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            break;
        }
        let have = held + n;
        let used = have - have % whole;
        let part: Vec<i16> = buf[..used]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        samples += (used / whole) as u64;
        enc.push(&part, &mut packets);
        for p in packets.drain(..) {
            file.packet(&p)?;
        }
        buf.copy_within(used..have, 0);
        held = have - used;
    }
    enc.finish(&mut packets);
    for p in packets.drain(..) {
        file.packet(&p)?;
    }
    let values = (samples * channels as u64).max(1);
    let rms = (enc.square_sum as f64 / values as f64).sqrt();
    file.finish(enc.peak as u32, (rms * std::f64::consts::SQRT_2) as u32)?;
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Something like music: tones that come and go, with some noise.
    fn song(samples: usize, channels: usize) -> Vec<i16> {
        let mut x = 7u32;
        (0..samples * channels)
            .map(|i| {
                let (t, c) = ((i / channels) as f64 / 44_100.0, i % channels);
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((x >> 16) as i16) as f64 * 0.01;
                let swell = (t * 1.7).sin() * 12_000.0;
                ((t * 2765.0 * (1.0 + c as f64 * 0.01)).sin() * swell + noise) as i16
            })
            .collect()
    }

    fn bytes(pcm: &[i16]) -> Vec<u8> {
        pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    fn wma(pcm: &[i16], rate: u32, channels: usize) -> Vec<u8> {
        let mut out = io::Cursor::new(Vec::new());
        encode(&bytes(pcm)[..], &mut out, rate, channels).unwrap();
        out.into_inner()
    }

    #[test]
    fn the_header_agrees_with_the_file() {
        let f = wma(&song(100_000, 2), 44_100, 2);
        assert_eq!(&f[..16], &HEADER);
        let head = u64::from_le_bytes(f[16..24].try_into().unwrap()) as usize;
        assert_eq!(&f[head..head + 16], &DATA);
        let data = u64::from_le_bytes(f[head + 16..head + 24].try_into().unwrap()) as usize;
        assert_eq!((data - 50) % 13_406, 0, "whole packets");
        assert_eq!(&f[head + data..head + data + 16], &INDEX);
        // file properties come first: id, length, id, then the file's size
        assert_eq!(&f[30..46], &FILE);
        assert_eq!(
            u64::from_le_bytes(f[70..78].try_into().unwrap()),
            f.len() as u64
        );
    }

    /// The check that matters: ffmpeg's decoder, written by other people from
    /// Microsoft's own files, gives back every sample.
    #[test]
    fn ffmpeg_decodes_exactly_what_went_in() {
        let Ok(ff) = crate::zune::convert::find("") else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let loud: Vec<i16> = (0..60_000)
            .map(|i| {
                if (i / 2 / 50) % 2 == 0 {
                    i16::MAX
                } else {
                    i16::MIN
                }
            })
            .collect();
        let mut x = 3u32;
        let noise: Vec<i16> = (0..200_000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 16) as i16
            })
            .collect();
        // opposite channels: the widest difference there is
        let apart: Vec<i16> = (0..80_000)
            .map(|i| match (i % 2, (i / 2 / 700) % 2) {
                (0, 0) | (1, 1) => i16::MAX,
                _ => i16::MIN,
            })
            .collect();
        // near silence, then a burst: the longest codes
        let burst: Vec<i16> = (0..100_000)
            .map(|i| if i > 50_000 { noise[i] } else { 0 })
            .collect();
        let cases: [(&str, Vec<i16>, u32, usize); 10] = [
            ("song", song(300_000, 2), 44_100, 2),
            ("48k", song(300_000, 2), 48_000, 2),
            ("mono", song(100_000, 1), 44_100, 1),
            ("whole frames", song(2048 * 30, 2), 44_100, 2),
            ("short", song(10, 2), 44_100, 2),
            ("silence", vec![0; 200_000], 44_100, 2),
            ("loud", loud, 44_100, 2),
            ("noise", noise.clone(), 44_100, 2),
            ("apart", apart, 44_100, 2),
            ("burst", burst, 44_100, 2),
        ];
        for (name, pcm, rate, channels) in cases {
            let path = tmp.path().join("t.wma");
            std::fs::write(&path, wma(&pcm, rate, channels)).unwrap();
            let out = Command::new(&ff.path)
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(&path)
                .args(["-f", "s16le", "-"])
                .output()
                .unwrap();
            // Its stderr isn't checked: times are in whole ms, which its raw
            // output grumbles about, and when the last packet holds only the
            // end of a frame it tries the padding after it as one more.
            assert!(out.status.success(), "{name}: {out:?}");
            let got: Vec<i16> = out
                .stdout
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            assert_eq!(got.len(), pcm.len(), "{name}: length");
            let wrong = got.iter().zip(&pcm).position(|(a, b)| a != b);
            assert_eq!(wrong, None, "{name}: first wrong sample");
        }
    }
}
