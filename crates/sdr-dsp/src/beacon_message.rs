//! Text messages of the QO-100 BPSK beacon.
//!
//! The middle beacon sends blocks of 8 lines of 64 characters in the uncoded
//! AO-40 format: 400 Bd differential BPSK with Manchester coding, a 32-bit
//! sync word, 512 bytes, then their CRC-16. Between them it sends blocks with
//! error correction, in another format, which are left out here.
//!
//! [`MessageReader`] takes the baseband of the tracking path
//! ([`crate::beacon::BEACON_RATE_HZ`], the beacon within a few tens of hertz
//! of zero) and gives the blocks whose CRC is right.

use std::collections::VecDeque;
use std::f64::consts::TAU;

use num_complex::{Complex32, Complex64};

use crate::beacon::{BEACON_RATE_HZ, BIT_RATE_HZ};

/// Characters per line.
pub const LINE_CHARS: usize = 64;
const SYNC: u32 = 0x3915_ED30;
/// Wrong bits accepted in the sync word: the CRC decides.
const SYNC_ERRORS_MAX: u32 = 3;
const TEXT_BYTES: usize = 8 * LINE_CHARS;
/// Sync word, text, CRC.
const BLOCK_BITS: usize = 32 + 8 * (TEXT_BYTES + 2);
/// Samples per bit.
const SPS: usize = (BEACON_RATE_HZ / BIT_RATE_HZ) as usize;
/// Memory of the bit timing (bits).
const TIMING_BITS: f64 = 100.0;

/// CRC-16 with polynomial 0x1021, start 0xFFFF, most significant bit first.
pub fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xFFFF, |crc, &b| {
        (0..8).fold(crc ^ (u16::from(b) << 8), |c, _| {
            (c << 1) ^ if c & 0x8000 != 0 { 0x1021 } else { 0 }
        })
    })
}

/// Demodulator of the beacon's bits and search for its text blocks.
pub struct MessageReader {
    /// Phase of the carrier removed so far (turns of TAU).
    phase: f64,
    /// Last bit of samples, oldest first.
    taps: VecDeque<Complex64>,
    /// Mean energy of the matched filter at each of the [`SPS`] timings.
    energy: [f64; SPS],
    /// Timing of the sample under way, and samples left before the next bit.
    at: usize,
    wait: usize,
    last: Complex64,
    /// Last [`BLOCK_BITS`] bits, and the 32 oldest of them.
    bits: VecDeque<bool>,
    oldest: u32,
}

impl Default for MessageReader {
    fn default() -> Self {
        Self::new()
    }
}

impl MessageReader {
    pub fn new() -> Self {
        Self {
            phase: 0.0,
            taps: VecDeque::from(vec![Complex64::default(); SPS]),
            energy: [0.0; SPS],
            at: 0,
            wait: SPS,
            last: Complex64::default(),
            bits: VecDeque::with_capacity(BLOCK_BITS + 1),
            oldest: 0,
        }
    }

    /// Next samples, the carrier at `offset_hz`; the lines of the blocks that
    /// end there.
    pub fn push(&mut self, z: &[Complex32], offset_hz: f64) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        let turn = TAU * offset_hz / f64::from(BEACON_RATE_HZ);
        for x in z {
            self.phase = (self.phase - turn) % TAU;
            let x = Complex64::new(f64::from(x.re), f64::from(x.im))
                * Complex64::from_polar(1.0, self.phase);
            self.taps.pop_front();
            self.taps.push_back(x);
            // Manchester matched filter: first half minus second half.
            let half = |r: std::ops::Range<usize>| self.taps.range(r).sum::<Complex64>();
            let symbol = half(0..SPS / 2) - half(SPS / 2..SPS);
            self.energy[self.at] += (symbol.norm_sqr() - self.energy[self.at]) / TIMING_BITS;
            self.wait -= 1;
            if self.wait == 0 {
                // The clocks drift apart: one sample towards the best timing.
                let best = (0..SPS)
                    .max_by(|&a, &b| self.energy[a].total_cmp(&self.energy[b]))
                    .unwrap_or(self.at);
                self.wait = match (best + SPS - self.at) % SPS {
                    0 => SPS,
                    ahead if ahead <= SPS / 2 => SPS + 1,
                    _ => SPS - 1,
                };
                let flipped = (symbol * self.last.conj()).re < 0.0;
                self.last = symbol;
                out.extend(self.bit(flipped));
            }
            self.at = (self.at + 1) % SPS;
        }
        out
    }

    /// One more bit; the text of the block it ends, whichever way the phase
    /// flips are read.
    fn bit(&mut self, bit: bool) -> Option<Vec<String>> {
        self.bits.push_back(bit);
        if self.bits.len() > BLOCK_BITS {
            self.bits.pop_front();
            self.oldest = (self.oldest << 1) | u32::from(self.bits[31]);
        } else {
            if self.bits.len() <= 32 {
                self.oldest = (self.oldest << 1) | u32::from(bit);
            }
            if self.bits.len() < BLOCK_BITS {
                return None;
            }
        }
        let wrong = (self.oldest ^ SYNC).count_ones();
        let inverted = wrong >= 32 - SYNC_ERRORS_MAX;
        if wrong > SYNC_ERRORS_MAX && !inverted {
            return None;
        }
        let mut bits = self.bits.range(32..);
        let bytes: Vec<u8> = (0..TEXT_BYTES + 2)
            .map(|_| {
                bits.by_ref()
                    .take(8)
                    .fold(0, |b, &x| (b << 1) | u8::from(x != inverted))
            })
            .collect();
        let (text, crc) = bytes.split_at(TEXT_BYTES);
        (crc16(text).to_be_bytes() == crc).then(|| lines(text))
    }
}

/// Lines of a text block; what is no printable ASCII becomes a space.
fn lines(text: &[u8]) -> Vec<String> {
    text.chunks(LINE_CHARS)
        .map(|line| {
            let line: String = line
                .iter()
                .map(|&b| match b {
                    b' '..=b'~' => char::from(b),
                    _ => ' ',
                })
                .collect();
            line.trim_end().to_string()
        })
        .collect()
}

/// Bits of the block of `text`, padded with spaces, for the tests of this
/// crate and of the layers above.
pub fn block_bits(text: &[&str]) -> Vec<bool> {
    let mut body: Vec<u8> = text
        .iter()
        .flat_map(|l| format!("{l:<LINE_CHARS$}").into_bytes())
        .collect();
    body.resize(TEXT_BYTES, b' ');
    let crc = crc16(&body).to_be_bytes();
    let sync = SYNC.to_be_bytes();
    sync.iter()
        .chain(&body)
        .chain(&crc)
        .flat_map(|&b| (0..8).rev().map(move |i| b >> i & 1 == 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beacon::BeaconSource;

    const TEXT: [&str; 3] = ["L HI de QO-100 (DL50AMSAT BOCHUM)", "", "TEMP: 56 C"];

    #[test]
    fn crc_check_value() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    /// Filler, the block of `TEXT` twice, filler; clock of the beacon off by
    /// `ppm`, carrier at `hz`, white noise at `cn0_db` (dBHz).
    fn signal(cn0_db: f64, ppm: f64, hz: f64, inverted: bool) -> Vec<Complex32> {
        let filler = |n: usize, seed: usize| (0..n).map(move |i| (i * i + seed) % 7 < 3);
        let block: Vec<bool> = block_bits(&TEXT).iter().map(|b| b ^ inverted).collect();
        let bits: Vec<bool> = filler(333, 1)
            .chain(block.iter().copied())
            .chain(filler(700, 2))
            .chain(block.iter().copied())
            .chain(filler(100, 3))
            .collect();
        let fs = f64::from(BEACON_RATE_HZ);
        let n = bits.len() * SPS;
        let mut tx = BeaconSource::with_bits(fs * (1.0 + ppm * 1e-6), bits);
        let sigma = (fs / 10f64.powf(cn0_db / 10.0)).sqrt();
        let mut state = 0x1234_5678_9ABC_DEF1u64;
        let mut uniform = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..n)
            .map(|_| {
                let r = sigma * (-(1.0 - uniform()).ln()).sqrt();
                let noise = Complex64::from_polar(r, TAU * uniform());
                tx.next(hz) + Complex32::new(noise.re as f32, noise.im as f32)
            })
            .collect()
    }

    fn read(z: &[Complex32], offset_hz: f64) -> Vec<Vec<String>> {
        let mut reader = MessageReader::new();
        z.chunks(1_024)
            .flat_map(|c| reader.push(c, offset_hz))
            .collect()
    }

    #[test]
    fn reads_every_block() {
        for (cn0, ppm, hz, offset, inverted) in [
            (60.0, 0.0, 0.0, 0.0, false),
            (40.0, 50.0, 12.0, 10.0, false),
            (40.0, -50.0, -35.0, -30.0, true),
        ] {
            let got = read(&signal(cn0, ppm, hz, inverted), offset);
            assert_eq!(got.len(), 2, "{cn0} dBHz, {ppm} ppm");
            for block in got {
                assert_eq!(block.len(), 8);
                assert_eq!(block[..3], TEXT);
                assert!(block[3..].iter().all(String::is_empty));
            }
        }
    }

    #[test]
    fn nothing_out_of_a_damaged_block_or_noise() {
        let mut z = signal(60.0, 0.0, 0.0, false);
        // Half a second lost in each block.
        for t in [5.0, 17.0] {
            let at = (t * f64::from(BEACON_RATE_HZ)) as usize;
            z[at..at + 2_400].fill(Complex32::default());
        }
        assert!(read(&z, 0.0).is_empty());
        assert!(read(&signal(10.0, 0.0, 0.0, false), 0.0).is_empty());
    }
}
