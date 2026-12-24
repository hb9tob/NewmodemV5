//! FM acquisition fingerprint: one fixed capture per FM profile (one burst
//! of two superframes, linear channel, clock offset, noise), acquired in
//! one window; every field of every detection is hashed. The golden value
//! was taken from the FM acquisition before the carrier policy of the
//! channel families (spec section 8) went into `rx::acquire`: the FM path
//! (CFO = 0, coherent metric, clock hypotheses) must not move.
//!
//! Values are rounded before hashing (positions to 2^-20 sample, ppm and
//! metrics to 2^-30) so that last-bit FFT differences between platforms do
//! not move the hash, while any real change does. Run with `--nocapture`
//! to print the detections in full (exact `{:?}` values, for a bit-level
//! comparison on one machine).

mod common;

use common::{random_burst, Channel, Gauss, FS};
use v5_phy::rx::acquire::{Acquirer, Detection};
use v5_phy::FM_FAMILY;

/// FNV-1a 64 over a stream of i64.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn push(&mut self, v: i64) {
        for b in v.to_le_bytes() {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn push_f(&mut self, v: f64, scale: f64) {
        self.push((v * scale).round() as i64);
    }
}

fn hash_detection(h: &mut Fnv, d: &Detection) {
    h.push(d.profile.index as i64);
    h.push_f(d.start, (1u64 << 20) as f64);
    h.push_f(d.sfo_ppm, (1u64 << 30) as f64);
    h.push_f(d.ratio, (1u64 << 30) as f64);
    h.push_f(d.rho, (1u64 << 30) as f64);
    h.push_f(d.fit_residual, (1u64 << 30) as f64);
    h.push(d.blocks_used as i64);
    h.push(d.template_inside as i64);
    match d.ctrl {
        Some(c) => {
            h.push(1);
            h.push(c.profile_index as i64);
            h.push(c.session_id as i64);
            h.push(c.base_esi as i64);
            h.push(c.sf_counter as i64);
            h.push(c.flags as i64);
        }
        None => h.push(0),
    }
}

/// Golden hash of the FM acquisition (see the module doc). Retaken when
/// HIGH128 / HIGH256 joined the table: the hash of the first 15 profiles,
/// acquired with all 17 templates, still gave the previous value
/// 0x162e_7f7f_2ba8_a82e. Retaken again for TURBO / INSANE 128 / 256: the
/// first 17 profiles give the same detections (count, profile, CTRL), with
/// last-digit changes only (start < 1e-7 sample, ratio < 2e-6 relative)
/// because the TURBO128 template is the longest and enlarges the FFT.
const GOLDEN: u64 = 0xac4f_4c1b_9a47_2063;
/// The same hash continued over profiles 21..24 (QPSK 3/4).
const GOLDEN_QPSK34: u64 = 0xc8c5_cb78_8830_2962;

#[test]
fn fm_acquisition_unchanged() {
    let acq = Acquirer::new(FM_FAMILY.profiles);
    let mut h = Fnv::new();
    for (i, p) in FM_FAMILY.profiles.iter().enumerate() {
        let ch = Channel {
            hops: 1,
            snr_db: 12.0,
            drift_ppm: [-150.0, -40.0, 0.0, 75.0, 190.0][i % 5],
            seed: 4000 + i as u64,
        };
        let burst = random_burst(p, 2, ch.seed);
        let prefix: Vec<f32> = Gauss::new(ch.seed + 1)
            .vec((0.7 * FS) as usize)
            .iter()
            .map(|x| x * 1e-3)
            .collect();
        let cap = ch.capture(p, &burst, &prefix);
        let dets = acq.acquire(&cap.audio);
        println!("{} ({} dets)", p.name, dets.len());
        for d in &dets {
            println!("  {d:?}");
            hash_detection(&mut h, d);
        }
        if p.index == 20 {
            assert_eq!(h.0, GOLDEN, "FM acquisition changed");
        }
    }
    assert_eq!(h.0, GOLDEN_QPSK34, "FM acquisition changed ({:#018x})", h.0);
}
