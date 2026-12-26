//! An object of the connected mode started in one profile and completed in
//! another, TX -> NBFM-like channel -> RX, every step of the receiver
//! included.

#[path = "../../v5-phy/tests/common/mod.rs"]
mod common;

use std::ops::Range;

use common::{Channel, FS};
use v5_link::object::{object_packets, ObjectInfo, ObjectReceiver, ObjectState};
use v5_phy::connected::{burst_transmission_samples, BurstPlan};
use v5_phy::modulate::TxOptions;
use v5_phy::rx::connected::BurstDecoder;
use v5_phy::rx::short::ShortDecoder;
use v5_phy::rx::window::CwKind;
use v5_phy::{ShortKind, FM_FAMILY};

/// Sends packets `first_esi ..+ count` in `profile`; every codeword that
/// decodes goes into `rx`. The carrier is lost over `dropout` (shares of the
/// transmission).
fn transfer(
    rx: &mut ObjectReceiver,
    bytes: &[u8],
    profile: &str,
    first_esi: u32,
    count: u32,
    dropout: Range<f64>,
) {
    let p = FM_FAMILY.profile_by_name(profile).expect("profile");
    let plan = BurstPlan::new(p, 0x1234, 7, first_esi, count as usize);
    let head = [first_esi as u8; 36];
    let packets = object_packets(bytes, first_esi, count);
    let mut tx = burst_transmission_samples(0.2, &[head], &plan, &packets, &TxOptions::default());
    let at = |share: f64| (share * tx.len() as f64) as usize;
    let lost = at(dropout.start)..at(dropout.end);
    tx[lost].fill(0.0);
    let ch = Channel {
        snr_db: 20.0,
        drift_ppm: -105.0,
        seed: 40 + first_esi as u64,
        hops: 2,
    };
    let audio = ch.run(&vec![0.0; (0.5 * FS) as usize], &tx);
    let s = ShortDecoder::new(ShortKind::S)
        .decode(&audio, 0, 0.0..f64::INFINITY)
        .into_iter()
        .find(|f| f.bytes.as_deref() == Some(&head))
        .expect("S frame");
    for cw in BurstDecoder::new(plan)
        .decode_all(&audio, 0, &s)
        .into_iter()
        .flat_map(|sf| sf.cws)
    {
        let CwKind::Data { esi: Some(esi), .. } = cw.kind else {
            panic!("codeword without ESI");
        };
        rx.insert(esi, cw.bytes);
    }
}

#[test]
fn object_started_in_high_plus_and_completed_in_high4() {
    let bytes: Vec<u8> = (0..5000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 9) as u8)
        .collect();
    let info = ObjectInfo::of(&bytes);
    assert_eq!(info.k(), 24);
    let mut rx = ObjectReceiver::new(info);

    // A dropout in the HIGH+ burst: part of its codewords only.
    transfer(&mut rx, &bytes, "HIGH+", 0, 26, 0.45..0.7);
    let got = rx.received();
    assert!((1..24).contains(&got), "{got} packets in HIGH+");
    let ObjectState::Needs(n) = rx.state() else {
        panic!("complete too early");
    };
    assert_eq!(n, 24 - got);

    // The rest and two more packets, in HIGH4.
    transfer(&mut rx, &bytes, "HIGH4", 26, n as u32 + 2, 0.0..0.0);
    assert_eq!(rx.state(), ObjectState::Complete(bytes));
}
