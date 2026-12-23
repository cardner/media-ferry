//! A Windows Media Audio Lossless encoder: 16-bit PCM in, packets for
//! [`super::asf`] out. The one lossless format a Zune plays.
//!
//! Ported from `libavcodec/wmalosslessenc.c` in
//! <https://github.com/magicisinthehole/FFmpeg-with-WMA-Lossless-Enc>
//! (branch `wma-lossless-encoder`, 72e6589c0), Copyright (c) 2025 Andrew Moe,
//! LGPL-2.1-or-later. Only what a Zune needs is here: 16-bit, one or two
//! channels, up to 48 kHz.
//!
//! How it works, frame by frame (2,048 samples a channel):
//!
//! 1. a fixed first-order predictor takes off most of the low end;
//! 2. right becomes right − left, left becomes their middle;
//! 3. an adaptive filter (16 taps, sign LMS) predicts each sample from the
//!    ones before it;
//! 4. what is left is Rice coded, the parameter following a moving average.
//!
//! Every [`SEEK_INTERVAL`] samples the state starts afresh, so a player can
//! start there. Frames run on across packet ends.

/// Samples per channel in a frame, for 32–48 kHz.
pub const FRAME: usize = 2048;
/// Decoder flags in the stream header: 16 subframes at most, DRC byte,
/// extended ("V3 RTM") syntax, no frame length prefix.
pub const DECODE_FLAGS: u16 = 0x01A1;
/// Samples between frames a player can start at.
const SEEK_INTERVAL: u64 = 20_480;
const BITS: u32 = 16;

const LMS_ORDER: usize = 16;
const LMS_SCALING: u32 = 12;
const AC_SCALING: u32 = 6;
const AC_COEF: i32 = 61;
const MOVAVE: u32 = 5;

/// Bytes of one packet, by sample rate.
pub fn packet_size(rate: u32) -> usize {
    if rate % 48_000 == 0 {
        12_288
    } else {
        13_375
    }
}

/// One packet of encoded audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    /// Samples (per channel) finished before this packet, and in it.
    pub start: u64,
    pub samples: u32,
    /// Holds a frame a player can start at.
    pub key: bool,
}

/// Bits, most significant first.
#[derive(Default)]
struct Bits {
    buf: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u32, n: u32) {
        debug_assert!(n <= 32);
        if n == 0 {
            return;
        }
        let mask = (1u64 << n) - 1;
        self.acc = (self.acc << n) | (value as u64 & mask);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.buf.push((self.acc >> self.n) as u8);
        }
        self.acc &= (1u64 << self.n) - 1;
    }

    fn len(&self) -> usize {
        self.buf.len() * 8 + self.n as usize
    }

    /// The bytes, the last one filled up with zeros.
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
        self.buf
    }

    /// Appends `n` bits of `src` from bit `start`.
    fn copy(&mut self, src: &[u8], mut start: usize, mut n: usize) {
        while n > 0 {
            let off = start % 8;
            let take = (8 - off).min(n);
            let b = (src[start / 8] as u32) >> (8 - off - take);
            self.put(b, take as u32);
            start += take;
            n -= take;
        }
    }
}

/// The adaptive filter. The decoder runs the same one, so every wrap, shift
/// and clip here is part of the format.
struct Lms {
    coefs: [i16; LMS_ORDER],
    history: [i32; LMS_ORDER * 2],
    updates: [i16; LMS_ORDER * 2],
    recent: usize,
    speed: i16,
}

impl Lms {
    fn new() -> Self {
        Lms {
            coefs: [0; LMS_ORDER],
            history: [0; LMS_ORDER * 2],
            updates: [0; LMS_ORDER * 2],
            recent: LMS_ORDER,
            speed: 16,
        }
    }

    /// 16 in a frame that starts afresh, 8 in the others.
    fn set_speed(&mut self, speed: i16) {
        if self.speed == speed {
            return;
        }
        for u in &mut self.updates {
            *u = if speed == 16 {
                u.wrapping_mul(2)
            } else {
                *u / 2
            };
        }
        self.speed = speed;
    }

    fn residue(&mut self, sample: i32) -> i32 {
        const N: usize = LMS_ORDER;
        let r = self.recent;
        let mut pred = 1i32 << (LMS_SCALING - 1);
        for (c, h) in self.coefs.iter().zip(&self.history[r..r + N]) {
            pred = pred.wrapping_add((*c as i32).wrapping_mul(*h));
        }
        let residue = sample.wrapping_sub(pred >> LMS_SCALING);
        let sign = residue.signum() as i16;
        if sign != 0 {
            for (c, u) in self.coefs.iter_mut().zip(&self.updates[r..r + N]) {
                *c = c.wrapping_add(sign.wrapping_mul(*u));
            }
        }
        let r = if r > 0 {
            r - 1
        } else {
            self.history.copy_within(0..N, N);
            self.updates.copy_within(0..N, N);
            N - 1
        };
        self.history[r] = sample.clamp(i16::MIN as i32, i16::MAX as i32);
        self.updates[r] = sample.signum() as i16 * self.speed;
        self.updates[r + (N >> 4)] >>= 2;
        self.updates[r + (N >> 3)] >>= 1;
        self.updates[r + N..].fill(0);
        self.recent = r;
        residue
    }
}

struct Channel {
    lms: Lms,
    /// The predictor's last input.
    last: i32,
    /// Running sum behind the Rice parameter.
    sum: u32,
}

fn zigzag(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Encodes one song. Feed interleaved samples with [`Self::push`], then call
/// [`Self::finish`]; packets come out of `out` as they fill.
pub struct Encoder {
    channels: usize,
    packet_bytes: usize,
    len_bits: u32,
    chans: Vec<Channel>,
    /// Interleaved samples not encoded yet.
    pending: Vec<i16>,
    /// Samples (per channel) encoded, and where the last fresh start was.
    encoded: u64,
    last_key: u64,
    // the packet being filled
    seq: u32,
    /// Whole packet but its header: the header's fields are known at its end.
    body: Bits,
    /// Bits at its start that belong to a frame begun in the packet before.
    carried: usize,
    key: bool,
    finished: u64,
    samples: u32,
    /// Loudest sample and the sum of squares, for the file's header.
    pub peak: i32,
    pub square_sum: u64,
}

impl Encoder {
    /// `channels` is 1 or 2.
    pub fn new(rate: u32, channels: usize) -> Self {
        assert!((1..=2).contains(&channels) && (32_000..=48_000).contains(&rate));
        let packet_bytes = packet_size(rate);
        Encoder {
            channels,
            packet_bytes,
            len_bits: packet_bytes.ilog2() + 4,
            chans: (0..channels)
                .map(|_| Channel {
                    lms: Lms::new(),
                    last: 0,
                    sum: 0,
                })
                .collect(),
            pending: Vec::new(),
            encoded: 0,
            last_key: 0,
            seq: 0,
            body: Bits::default(),
            carried: 0,
            key: true,
            finished: 0,
            samples: 0,
            peak: 0,
            square_sum: 0,
        }
    }

    /// Bits a packet holds after its header.
    fn room(&self) -> usize {
        self.packet_bytes * 8 - 6 - self.len_bits as usize
    }

    /// Takes interleaved samples. A whole frame is held back until more come,
    /// as the last one is marked.
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<Packet>) {
        self.pending.extend_from_slice(pcm);
        let frame = FRAME * self.channels;
        let mut at = 0;
        while self.pending.len() - at > frame {
            let samples: Vec<i16> = self.pending[at..at + frame].to_vec();
            self.frame(&samples, false, out);
            at += frame;
        }
        self.pending.drain(..at);
    }

    /// Encodes what is left and closes the last packet.
    pub fn finish(&mut self, out: &mut Vec<Packet>) {
        let left = std::mem::take(&mut self.pending);
        if !left.is_empty() {
            self.frame(&left, true, out);
        }
        if self.body.len() > 0 {
            self.close(out);
        }
    }

    fn frame(&mut self, pcm: &[i16], last: bool, out: &mut Vec<Packet>) {
        let n = pcm.len() / self.channels;
        for &s in pcm {
            self.peak = self.peak.max((s as i32).abs());
            self.square_sum += (s as i64 * s as i64) as u64;
        }
        let key = self.encoded == 0 || self.encoded - self.last_key >= SEEK_INTERVAL;
        if key {
            self.last_key = self.encoded;
            self.key = true;
        }
        self.encoded += n as u64;
        let bits = self.frame_bits(pcm, n, key);
        let len = bits.len();
        let bytes = bits.finish();

        // the frame, then one bit saying whether another follows in the packet
        let mut at = 0;
        while at < len {
            let take = (self.room() - self.body.len()).min(len - at);
            self.body.copy(&bytes, at, take);
            at += take;
            if self.body.len() == self.room() {
                // the frame's own trailing bit is still to come
                self.close(out);
                self.carried = (len - at + 1).min(self.room());
                self.key = key;
            }
        }
        let more = !last && self.body.len() + 1 < self.room();
        self.body.put(more as u32, 1);
        self.samples += n as u32;
        if self.body.len() == self.room() {
            self.close(out);
        }
    }

    /// Ends the packet being filled.
    fn close(&mut self, out: &mut Vec<Packet>) {
        let body = std::mem::take(&mut self.body);
        let len = body.len();
        let bytes = body.finish();
        let mut p = Bits::default();
        p.put(self.seq & 0xF, 4);
        p.put(self.key as u32, 1);
        p.put(0, 1);
        p.put(self.carried as u32, self.len_bits);
        p.copy(&bytes, 0, len);
        out.push(Packet {
            data: p.finish(),
            start: self.finished,
            samples: self.samples,
            key: self.key,
        });
        self.finished += self.samples as u64;
        self.seq += 1;
        self.carried = 0;
        self.key = false;
        self.samples = 0;
    }

    fn frame_bits(&mut self, pcm: &[i16], n: usize, key: bool) -> Bits {
        let mut b = Bits::default();
        // one subframe for all channels, as long as the frame
        b.put(0, 1);
        if self.channels > 1 {
            b.put(0b11, 2);
        }
        b.put(15, 4);
        b.put(0, 8); // DRC
        if n < FRAME {
            // samples to leave out at the end
            b.put(0b101, 3);
            b.put((FRAME - n) as u32, (FRAME as u32 * 2).ilog2());
        } else {
            b.put(0, 1);
        }

        let stereo = self.channels == 2;
        b.put(key as u32, 1);
        if key {
            b.put(0, 1); // no arithmetic coding
            b.put(1, 1); // the fixed predictor
            b.put(stereo as u32, 1);
            b.put(0, 1); // no filter across channels
            b.put(0, 4); // predictor: order 1
            b.put(AC_SCALING, 4);
            b.put(AC_COEF as u32 - 1, AC_SCALING);
            b.put(0, 1); // filters start from zero
            for _ in 0..self.channels {
                b.put(0, 3); // one filter
                b.put(LMS_ORDER as u32 / 8 - 1, 7);
                b.put(LMS_SCALING, 4);
            }
            b.put(MOVAVE, 3);
            b.put(0, 8); // no quantising
            for c in &mut self.chans {
                c.lms = Lms::new();
                c.last = 0;
            }
        }
        b.put(0, 1); // not raw PCM
        for _ in 0..self.channels {
            b.put(1, 1); // the channel is coded
        }
        b.put(0, 1); // no LPC
        b.put(0, 1); // no zero low bits

        // the predictor, then mid/side
        let mut data: Vec<Vec<i32>> = (0..self.channels)
            .map(|c| {
                let last = &mut self.chans[c].last;
                let mut v: Vec<i32> = pcm
                    .iter()
                    .skip(c)
                    .step_by(self.channels)
                    .map(|&s| s as i32)
                    .collect();
                // a short last frame is filled with silence, which is coded too
                v.resize(FRAME, 0);
                for s in &mut v {
                    let now = *s;
                    *s = now - ((AC_COEF * *last) >> AC_SCALING);
                    *last = now;
                }
                v
            })
            .collect();
        if stereo {
            let (l, r) = data.split_at_mut(1);
            for (l, r) in l[0].iter_mut().zip(r[0].iter_mut()) {
                let side = *r - *l;
                *l += side >> 1;
                *r = side;
            }
        }
        for (c, v) in self.chans.iter_mut().zip(&mut data) {
            c.lms.set_speed(if key { 16 } else { 8 });
            for s in v.iter_mut() {
                *s = c.lms.residue(*s);
            }
            c.write(&mut b, v, key, stereo);
        }
        b
    }
}

impl Channel {
    fn write(&mut self, b: &mut Bits, residues: &[i32], key: bool, stereo: bool) {
        b.put(0, 1); // no change of transient area
        let mut rest = residues;
        if key {
            // the average starts from the first samples', and the first sample
            // goes as it is
            let window = &residues[..128.min(residues.len())];
            let sum: u64 = window.iter().map(|&r| zigzag(r) as u64).sum();
            let mut mean = (sum / window.len() as u64) as u32;
            if self.sum > 0 {
                mean = (mean * 3 + (self.sum >> (MOVAVE + 1))) / 4;
            }
            let mean = mean.min(1 << (BITS - 1));
            b.put(mean, BITS);
            self.sum = mean << (MOVAVE + 1);
            b.put(residues[0] as u32, BITS + stereo as u32);
            rest = &residues[1..];
        }
        for &r in rest {
            let v = zigzag(r);
            let mean = (self.sum + (1 << MOVAVE)) >> (MOVAVE + 1);
            let k = if mean <= 1 { 0 } else { (mean - 1).ilog2() + 1 };
            let q = v >> k;
            if q < 32 {
                // q ones and a zero
                b.put(((1u64 << (q + 1)) - 2) as u32, q + 1);
            } else {
                b.put(u32::MAX, 32);
                b.put(0, 1);
                let ext = q - 32;
                let bits = if ext == 0 { 1 } else { ext.ilog2() + 1 };
                b.put(bits - 1, 5);
                b.put(ext, bits);
            }
            b.put(v & ((1u32 << k) - 1), k);
            self.sum = v.wrapping_add(self.sum).wrapping_sub(self.sum >> MOVAVE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_go_most_significant_first_and_copy_from_any_bit() {
        let mut b = Bits::default();
        b.put(0b101, 3);
        b.put(0xFFFF_FFFF, 32);
        b.put(0, 5);
        assert_eq!(b.len(), 40);
        let bytes = b.finish();
        assert_eq!(bytes, [0xBF, 0xFF, 0xFF, 0xFF, 0xE0]);
        let mut c = Bits::default();
        c.put(1, 1);
        c.copy(&bytes, 2, 9);
        assert_eq!(c.len(), 10);
        assert_eq!(c.finish(), [0xFF, 0xC0]);
    }

    #[test]
    fn packets_are_full_but_the_last_and_count_every_sample() {
        // noise: the hardest to press together, so many packets
        let mut x = 1u32;
        let pcm: Vec<i16> = (0..2 * 50_001)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 16) as i16
            })
            .collect();
        let (mut e, mut out) = (Encoder::new(44_100, 2), Vec::new());
        for part in pcm.chunks(1234) {
            e.push(part, &mut out);
        }
        e.finish(&mut out);
        let (last, full) = out.split_last().unwrap();
        assert!(full.len() > 10 && full.iter().all(|p| p.data.len() == 13_375));
        assert!(!last.data.is_empty() && last.data.len() <= 13_375);
        assert_eq!(out.iter().map(|p| p.samples).sum::<u32>(), 50_001);
        assert!(out[0].key);
        for (i, p) in out.iter().enumerate() {
            assert_eq!(p.data[0] >> 4, (i % 16) as u8, "numbered in turn");
            assert_eq!(p.data[0] & 8 != 0, p.key);
        }
    }

    #[test]
    fn nothing_in_nothing_out() {
        let (mut e, mut out) = (Encoder::new(48_000, 2), Vec::new());
        e.push(&[], &mut out);
        e.finish(&mut out);
        assert!(out.is_empty());
    }
}
