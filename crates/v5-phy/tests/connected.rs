//! Burst of the connected mode, TX -> repeater channel -> RX: the S frame
//! is found, its timing places the burst, every superframe (the short last
//! one included) decodes.

mod common;

use common::{parallel, Channel, Gauss, FS};
use v5_phy::connected::{burst_transmission_samples, BurstPlan, N_MIN};
use v5_phy::modulate::TxOptions;
use v5_phy::profile::Profile;
use v5_phy::rx::connected::BurstDecoder;
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::rx::window::{CwKind, Prior, SfResult, WindowDecoder};
use v5_phy::{ShortKind, FM_FAMILY};

const HEAD: [u8; 36] = [0x5C; 36];
const FIRST_ESI: u32 = 1000;

/// The transfer profiles (LDPC 3/4).
fn transfer_set() -> Vec<&'static Profile> {
    let set: Vec<_> = FM_FAMILY
        .profiles
        .iter()
        .filter(|p| p.k_bytes() == 216)
        .collect();
    assert_eq!(set.len(), 13);
    set
}

fn packets(p: &Profile, n: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| (0..p.k_bytes()).map(|j| (i * 31 + j * 7) as u8).collect())
        .collect()
}

/// `n` codewords of `p` through the channel, after 0.6 s of noise.
fn receive(p: &'static Profile, n: usize, ch: &Channel) -> (BurstPlan, Vec<f32>) {
    let plan = BurstPlan::new(p, 0xA55A, 3, FIRST_ESI, n);
    let tx = burst_transmission_samples(0.1, &HEAD, &plan, &packets(p, n), &TxOptions::default());
    let prefix: Vec<f32> = Gauss::new(ch.seed + 9)
        .vec((0.6 * FS) as usize)
        .iter()
        .map(|x| x * 1e-3)
        .collect();
    (plan, ch.run(&prefix, &tx))
}

fn head(audio: &[f32]) -> ShortFrame {
    let found = ShortDecoder::new(ShortKind::S).decode(audio, 0, 0.0..f64::INFINITY);
    found
        .into_iter()
        .find(|f| f.bytes.as_deref() == Some(&HEAD))
        .expect("S frame")
}

/// (ESI, bytes) of the codewords decoded.
fn decoded(sfs: &[SfResult]) -> Vec<(u32, Vec<u8>)> {
    sfs.iter()
        .flat_map(|sf| &sf.cws)
        .map(|c| match c.kind {
            CwKind::Data { esi: Some(e), .. } => (e, c.bytes.clone()),
            k => panic!("unexpected codeword {k:?}"),
        })
        .collect()
}

fn sent(p: &Profile, n: usize) -> Vec<(u32, Vec<u8>)> {
    (FIRST_ESI..).zip(packets(p, n)).collect()
}

#[test]
fn every_transfer_profile_with_a_short_last_superframe() {
    let set = transfer_set();
    let cases: Vec<(usize, f64)> = (0..set.len())
        .flat_map(|i| [(i, -105.0), (i, 200.0)])
        .collect();
    let bad: Vec<String> = parallel(&cases, 8, |&(i, drift_ppm)| {
        let p = set[i];
        // One full superframe, then the shortest one.
        let n = p.n_cw() + N_MIN;
        let ch = Channel {
            snr_db: 28.0,
            drift_ppm,
            seed: 70 + i as u64,
            hops: 1,
        };
        let (plan, audio) = receive(p, n, &ch);
        assert_eq!(plan.sizes, [p.n_cw(), N_MIN]);
        let got = decoded(&BurstDecoder::new(plan).decode_all(&audio, 0, &head(&audio)));
        (got != sent(p, n)).then(|| format!("{} at {drift_ppm} ppm: {}/{n}", p.name, got.len()))
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(bad.is_empty(), "{bad:?}");
}

/// A burst of one superframe, shorter or longer than the broadcast one,
/// through the repeater.
#[test]
fn single_superframe_of_any_size() {
    let p = FM_FAMILY.profile_by_name("HIGH4").unwrap();
    for n in N_MIN..p.n_cw() + N_MIN {
        let ch = Channel {
            snr_db: 15.0,
            drift_ppm: 60.0,
            seed: 90 + n as u64,
            hops: 2,
        };
        let (plan, audio) = receive(p, n, &ch);
        assert_eq!(plan.sizes, [n]);
        let got = decoded(&BurstDecoder::new(plan).decode_all(&audio, 0, &head(&audio)));
        assert_eq!(got, sent(p, n), "{n} codewords");
    }
}

/// Each superframe decodes from the audio received by `ready_at`, and is
/// partial when the window ends before its last codeword.
#[test]
fn superframes_decode_as_soon_as_they_are_complete() {
    let p = FM_FAMILY.profile_by_name("HIGH+").unwrap();
    let ch = Channel {
        snr_db: 28.0,
        drift_ppm: -50.0,
        seed: 5,
        hops: 1,
    };
    let (plan, audio) = receive(p, 20, &ch);
    let sizes = plan.sizes.clone();
    let dec = BurstDecoder::new(plan);
    let mut at = dec.first(&head(&audio));
    for (i, &n) in sizes.iter().enumerate() {
        let ready = dec.ready_at(i, at) as usize;
        // From a window that starts inside the transmission.
        let a = at.start as usize - 4000;
        let res = dec.decode(i, &audio[a..ready], a as u64, at, None);
        assert_eq!(res.sfs[0].cws.len(), n, "superframe {i}");
        assert!(
            (res.sfs[0].start - at.start).abs() < 12.0,
            "{} vs {}",
            res.sfs[0].start,
            at.start
        );
        let cut = dec.decode(i, &audio[a..ready - 1000], a as u64, at, None);
        assert!(cut.sfs.iter().all(|s| s.partial && s.cws.is_empty()));
        at = dec.next(i, at, res.sfs.first());
    }
}

/// The two receivers ignore each other's superframes.
#[test]
fn broadcast_and_connected_superframes_do_not_mix() {
    let p = FM_FAMILY.profile_by_name("HIGH8").unwrap();
    let ch = Channel {
        snr_db: 25.0,
        drift_ppm: 0.0,
        seed: 12,
        hops: 1,
    };
    let (plan, audio) = receive(p, 2 * p.n_cw(), &ch);
    let broadcast = WindowDecoder::new([p]).decode(&audio, 0, &Prior::default(), &[]);
    assert!(broadcast.sfs.iter().all(|s| s.cws.is_empty()));

    let cap = ch.capture(p, &common::random_burst(p, 2, 3), &[0.0; 9600]);
    let dec = BurstDecoder::new(plan);
    let at = v5_phy::rx::connected::Place {
        start: cap.sf_starts[1],
        sfo_ppm: 0.0,
    };
    assert!(dec.decode(0, &cap.audio, 0, at, None).sfs.is_empty());
}
