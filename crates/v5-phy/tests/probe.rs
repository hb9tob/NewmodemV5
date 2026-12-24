//! Probe of the connected mode, TX -> repeater-like channel -> RX.

mod common;

use common::{Channel, FS};
use v5_phy::connected::{burst_transmission_samples, BurstPlan};
use v5_phy::probe::probe_transmission_samples;
use v5_phy::rx::connected::BurstDecoder;
use v5_phy::rx::probe::{ProbeDecoder, SegmentMer};
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::{ShortKind, TxOptions, FM_FAMILY};

const HEAD: [u8; 36] = [0x5C; 36];

fn head_of(audio: &[f32]) -> ShortFrame {
    ShortDecoder::new(ShortKind::S)
        .decode(audio, 0, 0.0..f64::INFINITY)
        .into_iter()
        .find(|f| f.bytes.as_deref() == Some(&HEAD))
        .expect("S frame")
}

fn measure(ch: &Channel, tx: &[f32]) -> Vec<SegmentMer> {
    let audio = ch.run(&silence(), tx);
    let head = head_of(&audio);
    let d = ProbeDecoder::new();
    assert!(d.ready_at(&head) as usize <= audio.len());
    d.measure(&audio, 0, &head)
}

fn mers(s: &SegmentMer) -> Vec<f64> {
    s.bands.iter().map(|b| b.mer_db).collect()
}

/// MER of a burst of `profile` in the noise `noise`.
fn burst_mer_db(ch: &Channel, profile: &str, noise: &[f32]) -> f64 {
    let p = FM_FAMILY.profile_by_name(profile).unwrap();
    let plan = BurstPlan::new(p, 1, 0, 0, p.n_cw() / 2);
    let packets: Vec<Vec<u8>> = (0..plan.n_codewords())
        .map(|i| (0..p.k_bytes()).map(|j| (i * 31 + j * 7) as u8).collect())
        .collect();
    let tx = burst_transmission_samples(0.2, &[HEAD], &plan, &packets, &TxOptions::default());
    let (clean, _) = ch.parts(&silence(), &tx);
    let audio: Vec<f32> = clean
        .iter()
        .zip(noise.iter().cycle())
        .map(|(v, n)| v + n)
        .collect();
    let audio = ch.drift(&audio);
    let head = head_of(&audio);
    -BurstDecoder::new(plan).decode_all(&audio, 0, &head)[0].evm_db
}

fn silence() -> Vec<f32> {
    vec![0.0; (0.4 * FS) as usize]
}

#[test]
fn mer_follows_the_level_and_the_clock_does_not_matter() {
    let tx = probe_transmission_samples(0.2, &[HEAD], &TxOptions::default());
    for (hops, drift_ppm) in [(1, 0.0), (2, -105.0), (2, 200.0)] {
        let ch = Channel {
            snr_db: 12.0,
            drift_ppm,
            seed: 5,
            hops,
        };
        let s = measure(&ch, &tx);
        println!(
            "{hops} hops {drift_ppm} ppm: {:.1?}",
            s.iter().map(mers).collect::<Vec<_>>()
        );
        assert_eq!(s.len(), 5);
        for w in s.windows(2) {
            assert_eq!(w[1].level_db - w[0].level_db, 3.0);
            for (a, b) in mers(&w[0]).iter().zip(mers(&w[1])) {
                assert!((1.5..4.5).contains(&(b - a)), "step {}", b - a);
            }
        }
    }
}

/// The figure of the 0 dB segment is the MER that a burst then has.
#[test]
fn predicts_the_mer_of_a_burst() {
    let tx = probe_transmission_samples(0.2, &[HEAD], &TxOptions::default());
    for (hops, snr_db) in [(1, 14.0), (2, 14.0), (2, 20.0)] {
        let ch = Channel {
            snr_db,
            drift_ppm: -60.0,
            seed: 9,
            hops,
        };
        let present = mers(&measure(&ch, &tx)[3]);
        let (_, noise) = ch.parts(&silence(), &tx);
        for (band, profile) in ["HIGH8", "TURBO8", "INSANE8"].into_iter().enumerate() {
            let got = burst_mer_db(&ch, profile, &noise);
            println!(
                "{hops} hops {snr_db} dB {profile}: probe {:.1}, burst {got:.1}",
                present[band]
            );
            assert!((present[band] - got).abs() < 2.0, "{profile}");
        }
    }
}

/// A transmitter that saturates makes the higher levels worse, not better.
#[test]
fn saturation_counts_as_noise() {
    let mut tx = probe_transmission_samples(0.2, &[HEAD], &TxOptions::default());
    let limit = 0.12;
    for v in &mut tx {
        *v = v.clamp(-limit, limit);
    }
    let ch = Channel {
        snr_db: 30.0,
        drift_ppm: 0.0,
        seed: 3,
        hops: 1,
    };
    let s = measure(&ch, &tx);
    println!("{:.1?}", s.iter().map(mers).collect::<Vec<_>>());
    for band in 0..3 {
        let m: Vec<f64> = s.iter().map(|s| mers(s)[band]).collect();
        let best = (0..5).max_by(|&a, &b| m[a].total_cmp(&m[b])).unwrap();
        assert!(best < 3 && m[4] < m[best] - 6.0, "{m:.1?}");
    }
}
