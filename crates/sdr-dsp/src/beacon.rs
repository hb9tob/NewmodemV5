//! QO-100 BPSK beacon measurement on raw I/Q.
//!
//! The middle beacon of the narrowband transponder is 400 Bd BPSK with
//! Manchester coding: two lobes at about +-300 Hz, a null at the carrier
//! and no residual carrier. Squaring the signal removes the modulation and
//! leaves a line at twice the carrier offset.
//!
//! - [`BeaconFinder`] searches a wide raw block: the spectrum gives the
//!   places that look like the beacon (two balanced lobes around a dip),
//!   the squared line measures one, its bits confirm it.
//! - [`SquaredLine`] measures the beacon in a narrow baseband already
//!   centred near it ([`beacon_ddc`]), for tracking.
//! - [`has_beacon_bits`] demodulates the bits: two narrow signals side by
//!   side (FT8, CW) have the shape and the squared line of the beacon, not
//!   its Manchester coding.
//!
//! Every decision is a ratio against a median or a neighbouring density.

use std::f64::consts::TAU;
use std::sync::Arc;

use num_complex::{Complex32, Complex64};
use rustfft::{Fft, FftPlanner};

use crate::decimator::kaiser_sinc_taps;
use crate::freq_xlating::FreqXlatingFir;

/// Baseband rate of the beacon NCO path (Hz): an integer divisor of every
/// capture rate, wide enough for the squared signal.
pub const BEACON_RATE_HZ: u32 = 4_800;

/// Bit rate of the beacon.
pub const BIT_RATE_HZ: u32 = 400;
/// Bit timings tried per half bit.
const TIMINGS: usize = 8;
/// Half-width of the band the beacon fills (Hz): first nulls at +-800 Hz.
const HALF_BAND_HZ: f64 = 1_100.0;
/// Inner and outer edge of each lobe measured (Hz from the carrier).
const LOBE_HZ: (f64, f64) = (150.0, 650.0);
/// Half-width of the dip at the carrier (Hz).
const DIP_HZ: f64 = 60.0;
/// A lobe stands at least this much over the noise floor (power ratio).
const LOBE_OVER_FLOOR: f64 = 1.5;
/// Band beyond each lobe (Hz from the carrier), in the beacon's guard band:
/// what separates it from the null between two sidelobes of another signal.
const OUTER_HZ: (f64, f64) = (900.0, 1_300.0);
/// The dip and the outer bands are at most this fraction of the weaker lobe.
const DIP_MAX: f64 = 0.65;
/// Largest power ratio between the two lobes.
const LOBE_BALANCE: f64 = 2.5;
/// Squared line over the median of the squared spectrum.
pub const LINE_MIN_RATIO: f32 = 15.0;
/// Least [`manchester`] contrast of the beacon: 0.55 at 34 dBHz and 0.78
/// without noise, at most 0.15 for groups of FT8, FT4 or CW signals.
const MANCHESTER_MIN: f64 = 0.35;
/// Places of the spectrum checked by squaring, best first.
const MAX_CANDIDATES: usize = 64;
/// Spectrum scan step, and half-width of the squared search around a place.
const SCAN_STEP_HZ: f64 = 35.0;
const REFINE_HZ: f64 = 150.0;

/// One measurement of the beacon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeaconFix {
    /// Carrier offset from the centre of the block (Hz).
    pub offset_hz: f64,
    /// Squared line over the median of its spectrum (power ratio).
    pub line_ratio: f32,
}

/// Segment length and zero-padded FFT size of [`SquaredLine`].
const SEG: usize = 512;
const SEG_FFT: usize = 2_048;

/// Squared-line estimator: the line at twice the carrier of a BPSK
/// baseband, averaged without phase over ~0.1 s segments so that LNB phase
/// noise and drift do not smear it.
pub struct SquaredLine {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex32>,
    power: Vec<f32>,
}

impl Default for SquaredLine {
    fn default() -> Self {
        Self::new()
    }
}

impl SquaredLine {
    pub fn new() -> Self {
        Self {
            fft: FftPlanner::new().plan_fft_forward(SEG_FFT),
            window: (0..SEG)
                .map(|i| 0.5 - 0.5 * (TAU * (i as f64 + 0.5) / SEG as f64).cos() as f32)
                .collect(),
            buf: vec![Complex32::default(); SEG_FFT],
            power: vec![0.0; SEG_FFT],
        }
    }

    /// Strongest squared line of `z` (rate `rate_hz`) for a carrier within
    /// +-`half_range_hz`, whatever its ratio. `None` when `z` is shorter
    /// than a segment or silent.
    pub fn measure(
        &mut self,
        z: &[Complex32],
        rate_hz: f64,
        half_range_hz: f64,
    ) -> Option<BeaconFix> {
        if z.len() < SEG {
            return None;
        }
        self.power.fill(0.0);
        for start in (0..=z.len() - SEG).step_by(SEG / 2) {
            self.buf.fill(Complex32::default());
            for ((b, &x), &w) in self.buf.iter_mut().zip(&z[start..]).zip(&self.window) {
                *b = x * x * w;
            }
            self.fft.process(&mut self.buf);
            for (p, b) in self.power.iter_mut().zip(&self.buf) {
                *p += b.norm_sqr();
            }
        }
        let mut sorted = self.power.clone();
        let mid = sorted.len() / 2;
        let median = *sorted.select_nth_unstable_by(mid, f32::total_cmp).1;
        if median.is_nan() || median <= 0.0 {
            return None;
        }
        let bin_hz = rate_hz / SEG_FFT as f64;
        let reach = ((2.0 * half_range_hz / bin_hz) as i64).min(SEG_FFT as i64 / 2 - 2);
        let at = |k: i64| self.power[k.rem_euclid(SEG_FFT as i64) as usize];
        let k = (-reach..=reach).max_by(|&a, &b| at(a).total_cmp(&at(b)))?;
        // Parabola on the log power of the zero-padded peak.
        let l = |k: i64| f64::from(at(k).max(median * 1e-6)).ln();
        let (a, b, c) = (l(k - 1), l(k), l(k + 1));
        let curve = a - 2.0 * b + c;
        let frac = if curve < 0.0 {
            (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        Some(BeaconFix {
            offset_hz: (k as f64 + frac) * bin_hz / 2.0,
            line_ratio: at(k) / median,
        })
    }
}

/// The beacon NCO: brings `center_hz` (from the capture centre) to DC and
/// decimates to [`BEACON_RATE_HZ`]. `input_rate_hz` must be a multiple.
pub fn beacon_ddc(input_rate_hz: u32, center_hz: f32) -> FreqXlatingFir {
    let fs = input_rate_hz as f32;
    FreqXlatingFir::new(
        (input_rate_hz / BEACON_RATE_HZ) as usize,
        kaiser_sinc_taps(fs, 850.0, 1_700.0, 60.0),
        center_hz,
        fs,
    )
}

/// Whether `z` carries the bits of the beacon, its carrier at `offset_hz`.
/// Needs a few tens of bits (0.2 s or more).
pub fn has_beacon_bits(z: &[Complex32], rate_hz: f64, offset_hz: f64) -> bool {
    manchester(z, rate_hz, offset_hz) >= MANCHESTER_MIN
}

/// Bits demodulated at [`BIT_RATE_HZ`] in `z`, carrier at `offset_hz`: how much
/// more often the phase flips in the middle of a bit than between two bits,
/// at the best bit timing. Manchester coding always flips in the middle, the
/// data decide between bits: near 1 for the beacon with random data. Two
/// tones flip alike at both places, and other signals have no such clock.
fn manchester(z: &[Complex32], rate_hz: f64, offset_hz: f64) -> f64 {
    // Running integral, read between samples.
    let mut integral = Vec::with_capacity(z.len() + 1);
    let mut sum = Complex64::default();
    integral.push(sum);
    for (i, x) in z.iter().enumerate() {
        let turn = Complex64::from_polar(1.0, -TAU * offset_hz * i as f64 / rate_hz);
        sum += Complex64::new(f64::from(x.re), f64::from(x.im)) * turn;
        integral.push(sum);
    }
    let at = |t: f64| {
        let i = (t as usize).min(z.len() - 1);
        integral[i] + (integral[i + 1] - integral[i]) * (t - i as f64)
    };
    let half = rate_hz / f64::from(BIT_RATE_HZ) / 2.0;
    let bits = (z.len() as f64 / (2.0 * half)) as usize - 1;
    // Flips between the two halves of the bits that start at `t0`: -1 to 1.
    let flips = |t0: f64| {
        let (mut cross, mut power) = (0.0, 0.0);
        for k in 0..bits {
            let t = t0 + 2.0 * half * k as f64;
            let (a, m, b) = (at(t), at(t + half), at(t + 2.0 * half));
            let (first, second) = (m - a, b - m);
            cross -= (first * second.conj()).re;
            power += 0.5 * (first.norm_sqr() + second.norm_sqr());
        }
        cross / power.max(f64::MIN_POSITIVE)
    };
    let by_timing: Vec<f64> = (0..2 * TIMINGS)
        .map(|i| flips(half * i as f64 / TIMINGS as f64))
        .collect();
    (0..2 * TIMINGS)
        .map(|i| by_timing[i] - by_timing[(i + TIMINGS) % (2 * TIMINGS)].abs())
        .fold(f64::MIN, f64::max)
}

/// Remove a steady tone at `hz` from `z`: the DC spike of a zero-IF tuner,
/// seen at minus the NCO frequency after the down-conversion.
pub fn remove_tone(z: &mut [Complex32], rate_hz: f64, hz: f64) {
    if z.is_empty() {
        return;
    }
    let tone = |i: usize| Complex64::from_polar(1.0, TAU * hz * i as f64 / rate_hz);
    let sum: Complex64 = z
        .iter()
        .enumerate()
        .map(|(i, x)| Complex64::new(f64::from(x.re), f64::from(x.im)) * tone(i).conj())
        .sum();
    let amp = sum / z.len() as f64;
    for (i, x) in z.iter_mut().enumerate() {
        let t = amp * tone(i);
        *x -= Complex32::new(t.re as f32, t.im as f32);
    }
}

/// Baseband length of a candidate taken out of the block spectrum.
const CAND_LEN: usize = 4_096;

/// Wide search for the beacon in a raw I/Q block of [`Self::block_len`]
/// samples (about 0.9 s).
pub struct BeaconFinder {
    rate_hz: f64,
    len: usize,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    spectrum: Vec<Complex32>,
    /// Running sum of the bin powers, lowest frequency first.
    cumul: Vec<f64>,
    line: SquaredLine,
}

impl BeaconFinder {
    pub fn new(input_rate_hz: u32) -> Self {
        // 2^19 samples at 576 kHz; the same duration at a multiple of it.
        let len = (input_rate_hz as usize).div_ceil(576_000).max(1) * (1 << 19);
        let mut planner = FftPlanner::new();
        Self {
            rate_hz: f64::from(input_rate_hz),
            len,
            fft: planner.plan_fft_forward(len),
            ifft: planner.plan_fft_inverse(CAND_LEN),
            spectrum: Vec::new(),
            cumul: Vec::new(),
            line: SquaredLine::new(),
        }
    }

    /// Samples [`Self::find`] needs.
    pub fn block_len(&self) -> usize {
        self.len
    }

    fn bin_hz(&self) -> f64 {
        self.rate_hz / self.len as f64
    }

    /// Mean power per bin between two offsets from the block centre.
    fn density(&self, lo_hz: f64, hi_hz: f64) -> f64 {
        let at = |hz: f64| {
            let k = (hz / self.bin_hz()).round() as i64 + self.len as i64 / 2;
            k.clamp(0, self.len as i64) as usize
        };
        let (a, b) = (at(lo_hz), at(hi_hz));
        if b <= a {
            return 0.0;
        }
        (self.cumul[b] - self.cumul[a]) / (b - a) as f64
    }

    /// Weaker lobe at `hz` when the spectrum there has the beacon's shape.
    fn shape(&self, hz: f64, floor: f64) -> Option<f64> {
        let below = self.density(hz - LOBE_HZ.1, hz - LOBE_HZ.0);
        let above = self.density(hz + LOBE_HZ.0, hz + LOBE_HZ.1);
        let weak = below.min(above);
        let fits = weak > LOBE_OVER_FLOOR * floor
            && below.max(above) < LOBE_BALANCE * weak
            && self.density(hz - DIP_HZ, hz + DIP_HZ) < DIP_MAX * weak
            && self.density(hz - OUTER_HZ.1, hz - OUTER_HZ.0) < DIP_MAX * weak
            && self.density(hz + OUTER_HZ.0, hz + OUTER_HZ.1) < DIP_MAX * weak;
        fits.then_some(weak)
    }

    /// Baseband of +-[`HALF_BAND_HZ`] around bin `center`, and its rate.
    fn baseband(&self, center: i64) -> (Vec<Complex32>, f64) {
        let half = (HALF_BAND_HZ / self.bin_hz()) as i64;
        let mut z = vec![Complex32::default(); CAND_LEN];
        for k in -half..=half {
            let src = (center + k).rem_euclid(self.len as i64) as usize;
            z[k.rem_euclid(CAND_LEN as i64) as usize] = self.spectrum[src];
        }
        self.ifft.process(&mut z);
        (z, self.bin_hz() * CAND_LEN as f64)
    }

    /// The beacon in the first [`Self::block_len`] samples of `iq`, its
    /// carrier between `lo_hz` and `hi_hz` from the block centre.
    pub fn find(&mut self, iq: &[Complex32], lo_hz: f64, hi_hz: f64) -> Option<BeaconFix> {
        if iq.len() < self.len {
            return None;
        }
        self.spectrum.clear();
        self.spectrum.extend_from_slice(&iq[..self.len]);
        self.fft.process(&mut self.spectrum);
        // The DC spike of the tuner sits on the beacon when the LO does.
        for k in [0, 1, 2, self.len - 2, self.len - 1] {
            self.spectrum[k] = Complex32::default();
        }
        self.cumul.clear();
        self.cumul.push(0.0);
        let mut sum = 0.0f64;
        for k in 0..self.len {
            sum += f64::from(self.spectrum[(k + self.len / 2) % self.len].norm_sqr());
            self.cumul.push(sum);
        }

        let edge = 0.48 * self.rate_hz - HALF_BAND_HZ;
        let (lo, hi) = (lo_hz.max(-edge), hi_hz.min(edge));
        if lo >= hi {
            return None;
        }
        // Noise floor: low quantile of 1 kHz cells over a wide part of the
        // band, so a busy transponder does not raise it.
        let (flo, fhi) = ((lo - 50e3).max(-edge), (hi + 50e3).min(edge));
        let mut cells: Vec<f64> = (0..((fhi - flo) / 1e3) as usize)
            .map(|i| self.density(flo + i as f64 * 1e3, flo + (i + 1) as f64 * 1e3))
            .collect();
        let q = cells.len() * 3 / 10;
        let floor = *cells.select_nth_unstable_by(q, f64::total_cmp).1;
        if floor.is_nan() || floor <= 0.0 {
            return None;
        }

        let steps = ((hi - lo) / SCAN_STEP_HZ) as usize;
        let mut places: Vec<(f64, f64)> = (0..=steps)
            .map(|i| lo + i as f64 * SCAN_STEP_HZ)
            .filter_map(|hz| self.shape(hz, floor).map(|s| (hz, s)))
            .collect();
        places.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut kept: Vec<f64> = Vec::new();
        for (hz, _) in places {
            if kept.iter().all(|k| (k - hz).abs() > REFINE_HZ) {
                kept.push(hz);
                if kept.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }

        let mut best: Option<BeaconFix> = None;
        for hz in kept {
            let bin = (hz / self.bin_hz()).round() as i64;
            let (z, rate) = self.baseband(bin);
            let Some(m) = self.line.measure(&z, rate, REFINE_HZ) else {
                continue;
            };
            let offset_hz = bin as f64 * self.bin_hz() + m.offset_hz;
            if m.line_ratio >= LINE_MIN_RATIO
                && (lo..=hi).contains(&offset_hz)
                && self.shape(offset_hz, floor).is_some()
                && best.is_none_or(|b| m.line_ratio > b.line_ratio)
                && has_beacon_bits(&z, rate, m.offset_hz)
            {
                best = Some(BeaconFix {
                    offset_hz,
                    line_ratio: m.line_ratio,
                });
            }
        }
        best
    }
}

/// Synthetic beacon (rectangular 400 Bd Manchester BPSK, random data or given
/// bits sent as phase flips), for the tests of this crate and of the layers
/// above.
pub struct BeaconSource {
    rate_hz: f64,
    phase: f64,
    n: u64,
    rng: u64,
    half: i64,
    sign: f64,
    data: f64,
    bits: std::vec::IntoIter<bool>,
}

impl BeaconSource {
    pub fn new(rate_hz: f64) -> Self {
        Self {
            rate_hz,
            phase: 0.0,
            n: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
            half: -1,
            sign: 1.0,
            data: 1.0,
            bits: Vec::new().into_iter(),
        }
    }

    /// `bits` first, a phase flip for each `true`, then random data.
    pub fn with_bits(rate_hz: f64, bits: Vec<bool>) -> Self {
        Self {
            bits: bits.into_iter(),
            ..Self::new(rate_hz)
        }
    }

    /// Next unit-amplitude sample with the carrier at `hz`.
    pub fn next(&mut self, hz: f64) -> Complex32 {
        let half = (self.n as f64 * 800.0 / self.rate_hz) as i64;
        if half != self.half {
            self.half = half;
            if half % 2 == 0 {
                let flip = self.bits.next().unwrap_or_else(|| {
                    self.rng ^= self.rng << 13;
                    self.rng ^= self.rng >> 7;
                    self.rng ^= self.rng << 17;
                    self.rng >> 63 == 1
                });
                if flip {
                    self.data = -self.data;
                }
                self.sign = self.data;
            } else {
                self.sign = -self.data;
            }
        }
        self.n += 1;
        self.phase = (self.phase + TAU * hz / self.rate_hz) % TAU;
        let z = Complex64::from_polar(self.sign, self.phase);
        Complex32::new(z.re as f32, z.im as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: u32 = 576_000;

    /// Gaussian complex noise of unit power.
    struct Noise(u64);
    impl Noise {
        fn u(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn next(&mut self) -> Complex32 {
            let r = (-(1.0 - self.u()).ln()).sqrt();
            let z = Complex64::from_polar(r, TAU * self.u());
            Complex32::new(z.re as f32, z.im as f32)
        }
    }

    /// Amplitude of a signal of `cn0_db` (dBHz) in unit noise at `fs`.
    fn amp(cn0_db: f64, fs: f64) -> f32 {
        (10f64.powf(cn0_db / 10.0) / fs).sqrt() as f32
    }

    fn noise_block(n: usize, seed: u64) -> Vec<Complex32> {
        let mut noise = Noise(seed);
        (0..n).map(|_| noise.next()).collect()
    }

    fn add_beacon(iq: &mut [Complex32], cn0_db: f64, hz: f64, rate_hz_s: f64) {
        let fs = f64::from(FS);
        let a = amp(cn0_db, fs);
        let mut b = BeaconSource::new(fs);
        for (i, x) in iq.iter_mut().enumerate() {
            *x += b.next(hz + rate_hz_s * i as f64 / fs) * a;
        }
    }

    #[test]
    fn finds_the_beacon_anywhere_in_the_search_range() {
        let mut f = BeaconFinder::new(FS);
        for (i, (hz, cn0)) in [
            (-199_000.0, 45.0),
            (-4_321.0, 38.0),
            (0.3, 45.0),
            (87_654.0, 38.0),
            (199_500.0, 45.0),
        ]
        .into_iter()
        .enumerate()
        {
            let mut iq = noise_block(f.block_len(), i as u64);
            add_beacon(&mut iq, cn0, hz, 0.0);
            // DC spike of a zero-IF tuner, far over the beacon.
            iq.iter_mut().for_each(|x| *x += Complex32::new(0.5, 0.2));
            let fix = f.find(&iq, -200e3, 200e3).expect("beacon found");
            println!("{hz} Hz, {cn0} dBHz: {fix:?}");
            assert!((fix.offset_hz - hz).abs() < 2.0, "{hz}: {fix:?}");
        }
    }

    #[test]
    fn follows_a_fast_drift() {
        let mut f = BeaconFinder::new(FS);
        let mut iq = noise_block(f.block_len(), 7);
        add_beacon(&mut iq, 42.0, 30_000.0, 10.0);
        let fix = f.find(&iq, -200e3, 200e3).expect("beacon found");
        println!("{fix:?}");
        // Anywhere on the path of the block (0..9 Hz) is right.
        assert!((fix.offset_hz - 30_004.5).abs() < 6.0, "{fix:?}");
    }

    #[test]
    fn noise_alone_is_no_beacon() {
        let mut f = BeaconFinder::new(FS);
        for seed in 100..112 {
            let iq = noise_block(f.block_len(), seed);
            assert_eq!(f.find(&iq, -200e3, 200e3), None, "seed {seed}");
        }
    }

    /// Strong signals that are not the beacon: a carrier, keyed CW, plain
    /// BPSK at 400 Bd, QPSK noise-like bands of SSB width.
    #[test]
    fn other_signals_are_no_beacon() {
        let mut f = BeaconFinder::new(FS);
        let fs = f64::from(FS);
        let n = f.block_len();
        for seed in 0..4u64 {
            let mut iq = noise_block(n, 200 + seed);
            let a = amp(55.0, fs);
            let mut rng = Noise(300 + seed);
            let (mut bpsk, mut qpsk) = (1.0f32, Complex32::new(1.0, 0.0));
            for (i, x) in iq.iter_mut().enumerate() {
                let t = i as f64 / fs;
                let osc = |hz: f64| {
                    let z = Complex64::from_polar(1.0, TAU * hz * t);
                    Complex32::new(z.re as f32, z.im as f32)
                };
                if i % 1_440 == 0 {
                    bpsk = if rng.u() < 0.5 { 1.0 } else { -1.0 };
                }
                if i % 240 == 0 {
                    qpsk = Complex32::from_polar(
                        1.0,
                        (rng.u() * 4.0).floor() as f32 * std::f32::consts::FRAC_PI_2,
                    );
                }
                let keyed = if (t * 16.0) as i64 % 2 == 0 { 1.0 } else { 0.0 };
                *x += osc(-50_000.0) * a
                    + osc(-20_000.0) * a * keyed
                    + osc(10_000.0) * a * bpsk
                    + osc(60_000.0) * a * qpsk;
            }
            assert_eq!(f.find(&iq, -200e3, 200e3), None, "seed {seed}");
            // And they do not hide it.
            add_beacon(&mut iq, 45.0, 33_333.0, 0.0);
            let fix = f.find(&iq, -200e3, 200e3).expect("beacon found");
            assert!((fix.offset_hz - 33_333.0).abs() < 2.0, "{fix:?}");
        }
    }

    /// Amateur digimodes of `tones` tones at `baud` (spacing = baud), one per
    /// entry of `at_hz`.
    fn add_fsk(iq: &mut [Complex32], cn0_db: f64, at_hz: &[f64], tones: f64, baud: f64, seed: u64) {
        let fs = f64::from(FS);
        let a = amp(cn0_db, fs);
        for (k, &hz) in at_hz.iter().enumerate() {
            let mut rng = Noise(seed * 64 + k as u64);
            let (mut phase, mut tone, mut sym) = (TAU * rng.u(), 0.0, -1);
            let late = rng.u();
            for (i, x) in iq.iter_mut().enumerate() {
                let s = (i as f64 / fs * baud + late) as i64;
                if s != sym {
                    sym = s;
                    tone = (rng.u() * tones).floor() * baud;
                }
                phase = (phase + TAU * (hz + tone) / fs) % TAU;
                let z = Complex64::from_polar(1.0, phase);
                *x += Complex32::new(z.re as f32, z.im as f32) * a;
            }
        }
    }

    /// Two or more narrow signals side by side look like the two lobes of
    /// the beacon and leave a squared line half-way between them.
    #[test]
    fn digimodes_side_by_side_are_no_beacon() {
        let mut f = BeaconFinder::new(FS);
        for (name, tones, baud) in [("FT8", 8.0, 6.25), ("FT4", 4.0, 20.833), ("CW", 1.0, 1.0)] {
            for n in [2usize, 3, 5, 10, 20] {
                for seed in 0..4u64 {
                    let mut rng = Noise(1_000 + seed);
                    let at: Vec<f64> = if n == 2 {
                        vec![20_000.0, 20_500.0 + 100.0 * seed as f64]
                    } else {
                        (0..n).map(|_| 20_000.0 + 2_700.0 * rng.u()).collect()
                    };
                    let mut iq = noise_block(f.block_len(), seed);
                    add_fsk(&mut iq, 50.0, &at, tones, baud, seed);
                    let fix = f.find(&iq, -200e3, 200e3);
                    assert_eq!(fix, None, "{n} {name}, seed {seed}");
                    // And they do not hide it.
                    add_beacon(&mut iq, 38.0, -15_000.0, 0.0);
                    let fix = f.find(&iq, -200e3, 200e3).expect("beacon found");
                    assert!((fix.offset_hz + 15_000.0).abs() < 2.0, "{fix:?}");
                }
            }
        }
    }

    /// The same on the tracking path, so that a wrong lock does not last.
    #[test]
    fn narrow_path_tells_the_beacon_from_digimodes() {
        let rate = f64::from(BEACON_RATE_HZ);
        let windows = |iq: &[Complex32]| {
            let z = beacon_ddc(FS, 20_300.0).process(iq);
            let mut line = SquaredLine::new();
            let bits: Vec<bool> = z[200..]
                .chunks_exact(2_048)
                .map(|w| has_beacon_bits(w, rate, line.measure(w, rate, 300.0).unwrap().offset_hz))
                .collect();
            assert!(bits.len() >= 4);
            bits
        };
        for seed in 0..4 {
            let mut iq = noise_block(2 * FS as usize, 20 + seed);
            add_fsk(&mut iq, 50.0, &[20_000.0, 20_600.0], 8.0, 6.25, seed);
            assert!(windows(&iq).iter().all(|b| !b), "FT8, seed {seed}");
            let mut iq = noise_block(2 * FS as usize, 30 + seed);
            add_beacon(&mut iq, 38.0, 20_250.0, 5.0);
            assert!(windows(&iq).iter().all(|&b| b), "beacon, seed {seed}");
        }
    }

    #[test]
    fn narrow_path_measures_the_residual() {
        let fs = f64::from(FS);
        let mut iq = noise_block(FS as usize, 9);
        add_beacon(&mut iq, 40.0, 120_037.0, 0.0);
        iq.iter_mut().for_each(|x| *x += Complex32::new(0.5, 0.2));
        let mut ddc = beacon_ddc(FS, 120_000.0);
        let z = ddc.process(&iq);
        let mut line = SquaredLine::new();
        for w in z[200..].chunks_exact(2_048) {
            let fix = line.measure(w, f64::from(BEACON_RATE_HZ), 300.0).unwrap();
            println!("{fix:?}");
            assert!(fix.line_ratio > LINE_MIN_RATIO, "{fix:?}");
            assert!((fix.offset_hz - 37.0).abs() < 2.0, "{fix:?}");
        }
        // Noise alone stays under the threshold.
        let z = beacon_ddc(FS, 0.0).process(&noise_block(fs as usize * 8, 10));
        let worst = z[200..]
            .chunks_exact(2_048)
            .map(|w| line.measure(w, f64::from(BEACON_RATE_HZ), 300.0).unwrap())
            .fold(0.0f32, |m, f| m.max(f.line_ratio));
        println!("noise: worst ratio {worst}");
        assert!(worst < LINE_MIN_RATIO, "{worst}");
    }

    #[test]
    fn dc_spike_next_to_the_beacon_is_removed() {
        // LO on the beacon, 40 Hz off: the spike falls inside the beacon.
        let mut iq = noise_block(FS as usize / 2, 11);
        add_beacon(&mut iq, 42.0, 40.0, 0.0);
        iq.iter_mut().for_each(|x| *x += Complex32::new(0.5, 0.2));
        let z = beacon_ddc(FS, 30.0).process(&iq);
        let rate = f64::from(BEACON_RATE_HZ);
        let mut w = z[200..2_248].to_vec();
        remove_tone(&mut w, rate, -30.0);
        let fix = SquaredLine::new().measure(&w, rate, 300.0).unwrap();
        assert!((fix.offset_hz - 10.0).abs() < 2.0, "{fix:?}");
    }
}
