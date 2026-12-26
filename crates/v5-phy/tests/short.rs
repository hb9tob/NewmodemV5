//! Short frames of the connected mode through the repeater channel:
//! TX -> linear NBFM stand-in -> continuous reception.

mod common;

use common::{prefix, s7, Channel, Gauss, Scenario, FS, S1, S4, S9};
use v5_phy::modulate::{symbol0_sample, TxOptions};
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::short::{short_transmission_samples, GAP_S};
use v5_phy::ShortKind;

const LEAD_IN_S: f64 = 0.15;

fn payload(kind: ShortKind, seed: u64) -> Vec<u8> {
    let mut g = v5_phy::pn::Xorshift64Star::from_state(seed | 1);
    (0..kind.k_bytes()).map(|_| g.next_u64() as u8).collect()
}

/// Every frame of a capture, received in `hop_s` steps from a sliding
/// window, as the stations do.
fn receive(dec: &ShortDecoder, audio: &[f32], hop_s: f64) -> Vec<ShortFrame> {
    let hop = (hop_s * FS) as usize;
    let (before, after) = dec.reach();
    let window = before + after + (0.7 * FS) as usize;
    let mut out = Vec::new();
    let mut done = 0.0;
    let mut end = hop;
    while end <= audio.len() {
        let a = end.saturating_sub(window);
        let limit = end as f64 - after as f64;
        if limit > done {
            out.extend(dec.decode(&audio[a..end], a as u64, done..limit));
            done = limit;
        }
        end += hop;
    }
    out
}

/// S frame then two L frames; every frame decodes once, at its place.
fn check(sc: &Scenario, snr_db: f64, seed: u64) {
    let head = payload(ShortKind::S, seed);
    let texts = vec![
        payload(ShortKind::L, seed + 1),
        payload(ShortKind::L, seed + 2),
    ];
    let mut tx = short_transmission_samples(LEAD_IN_S, &[&head], &texts, &TxOptions::default());
    // The stream goes on after the transmission.
    tx.resize(tx.len() + (0.1 * FS) as usize, 0.0);
    let before = prefix(sc, seed);
    let ch = Channel {
        snr_db,
        drift_ppm: sc.drift_ppm,
        seed,
        hops: sc.hops,
    };
    let audio = ch.run(&before, &tx);
    let at = |s: f64| {
        let w = ShortKind::S.waveform();
        ch.landmark(before.len() as f64 + symbol0_sample(w) as f64 + s * FS)
    };
    let s_at = LEAD_IN_S;
    let l_at = s_at + ShortKind::S.duration_s() + GAP_S;
    let expected = [
        (ShortKind::S, vec![(at(s_at), &head)]),
        (
            ShortKind::L,
            vec![
                (at(l_at), &texts[0]),
                (at(l_at + ShortKind::L.duration_s()), &texts[1]),
            ],
        ),
    ];
    for (kind, want) in expected {
        let got = receive(&ShortDecoder::new(kind), &audio, 0.05);
        let got: Vec<&ShortFrame> = got.iter().filter(|f| f.bytes.is_some()).collect();
        assert_eq!(got.len(), want.len(), "{} {kind:?} {snr_db} dB", sc.name);
        for (g, (start, bytes)) in got.iter().zip(want) {
            assert_eq!(g.bytes.as_ref(), Some(bytes), "{} {kind:?}", sc.name);
            let err = g.start - start;
            assert!(err.abs() < 8.0, "{} {kind:?}: start off by {err}", sc.name);
            assert!(g.mer_db > snr_db - 6.0, "MER {} at {snr_db}", g.mer_db);
        }
    }
}

#[test]
fn direct_and_repeater() {
    check(&S1, 10.0, 11);
    check(&S4, 10.0, 12);
    check(&S9, 10.0, 13);
}

#[test]
fn clock_offsets() {
    check(&s7(200.0), 15.0, 21);
    check(&s7(-200.0), 15.0, 22);
}

#[test]
fn no_frame_in_silence_noise_or_speech() {
    let noise = Gauss::new(3).vec((4.0 * FS) as usize);
    let speech = common::speech_like((4.0 * FS) as usize, 4);
    let silence = vec![0.0f32; (2.0 * FS) as usize];
    for kind in ShortKind::ALL {
        let dec = ShortDecoder::new(kind);
        for x in [&noise, &speech, &silence] {
            assert!(receive(&dec, x, 0.1).iter().all(|f| f.bytes.is_none()));
        }
        assert!(receive(&dec, &silence, 0.1).is_empty());
    }
}

#[test]
fn a_cut_frame_is_not_reported() {
    let head = payload(ShortKind::S, 5);
    let mut tx = short_transmission_samples(0.5, &[&head], &[], &TxOptions::default());
    let end = tx.len();
    tx.resize(end + 480, 0.0);
    let dec = ShortDecoder::new(ShortKind::S);
    let whole = dec.decode(&tx, 1000, 0.0..f64::INFINITY);
    assert_eq!(whole.len(), 1);
    assert_eq!(whole[0].bytes.as_ref(), Some(&head));
    let cut = &tx[..end - (0.05 * FS) as usize];
    assert!(dec.decode(cut, 1000, 0.0..f64::INFINITY).is_empty());
    // Outside the starts asked for: not reported either.
    assert!(dec.decode(&tx, 1000, 0.0..whole[0].start).is_empty());
}

/// The part of the lead-in that a slow radio swallows is measured.
#[test]
fn lead_in_heard_after_a_cut() {
    let dec = ShortDecoder::new(ShortKind::S);
    let head = payload(ShortKind::S, 70);
    for (sent, cut) in [
        (1.5, 0.0),
        (1.5, 0.9),
        (0.6, 0.0),
        (0.6, 0.43),
        (0.6, 0.59),
        (0.25, 0.1),
        (0.06, 0.02),
        (0.0, 0.0),
    ] {
        for (hops, drift_ppm, snr_db) in [(1, 0.0, 20.0), (2, -105.0, 8.0)] {
            let mut tx = short_transmission_samples(sent, &[&head], &[], &TxOptions::default());
            let w = ShortKind::S.waveform();
            tx[..symbol0_sample(w) + (cut * FS) as usize].fill(0.0);
            tx.resize(tx.len() + (0.1 * FS) as usize, 0.0);
            let ch = Channel {
                snr_db,
                drift_ppm,
                seed: 71,
                hops,
            };
            let audio = ch.run(&vec![0.0; (0.3 * FS) as usize], &tx);
            let f = dec.decode(&audio, 0, 0.0..f64::INFINITY);
            let f = f.iter().find(|f| f.bytes.is_some()).expect("S frame");
            let heard = dec.lead_in_heard(&audio, 0, f);
            println!("sent {sent}, cut {cut}, {hops} hops: heard {heard:.2}");
            assert!(
                (heard - (sent - cut)).abs() <= 0.021,
                "{sent} {cut}: {heard}"
            );
        }
    }
}
