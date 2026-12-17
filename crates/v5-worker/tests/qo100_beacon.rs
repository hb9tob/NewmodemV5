//! The whole QO-100 SDR receiver under a drifting LNB: transponder I/Q with
//! the beacon and a burst -> radio runtime (two NCOs, RIT) -> SSB chain ->
//! RX engine, the beacon lock closing the loop. Following the beacon must
//! never cost a codeword against a RIT left where it was.

use std::sync::{mpsc, Arc};

use num_complex::Complex32;
use sdr_core::{DemodMode, RadioCommand, RadioTelemetry};
use sdr_dsp::beacon::BeaconSource;
use sdr_dsp::{ssb_usb_iq, RxChain, Sideband, SsbRxChainConfig};
use sdr_radio::{RadioInit, RadioRuntime};
use v5_link::{prepare_burst, BurstSize, LinkTxOptions};
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::{build_burst, QO100_FAMILY};
use v5_worker::{AudioRing, RxConfig, RxEngine, RxEvent};
use v5_worker_base::beacon::{Activity, BeaconAction, BeaconConfig, BeaconLock, BeaconState};

const FS: u32 = 576_000;
const SKY: u64 = 10_489_750_000;
const LNB: u64 = 9_750_000_000;
/// Channel received, from the beacon (digimodes segment).
const CHANNEL_HZ: f64 = -120_000.0;
/// Time given to the lock before the burst (s).
const LEAD_S: f64 = 12.0;

/// Complex Gaussian noise, unit power.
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
        let r = (-(1.0 - self.u()).ln()).sqrt() as f32;
        Complex32::from_polar(r, std::f32::consts::TAU * self.u() as f32)
    }
}

struct Outcome {
    cw_ok: u64,
    files: usize,
    rit_start_hz: f64,
    rit_end_hz: f64,
}

/// Receive one burst of `mode` at `snr_db` (2.7 kHz); LNB error 2 kHz,
/// drifting by `drift` Hz/s. `follow`: the lock keeps running under the
/// burst, else the RIT stays where it was at its start.
fn receive(mode: &str, snr_db: f64, drift: f64, follow: bool) -> Outcome {
    let p = QO100_FAMILY.profile_by_name(mode).unwrap();
    let content: Vec<u8> = (0..6_000u32).map(|i| (i * 167 + i / 251) as u8).collect();
    let opts = LinkTxOptions {
        filename: "b.bin".into(),
        callsign: "HB9TST".into(),
        size: BurstSize::Repair(20),
        ..LinkTxOptions::default()
    };
    let prep = prepare_burst(p, &content, &opts).unwrap();
    let burst = build_burst(p, &prep.content());
    let mut audio = modulate_symbols(p, &burst.symbols, &TxOptions::default());
    audio.extend(std::iter::repeat_n(0.0, 48_000));
    let tx = ssb_usb_iq(&audio, FS, 2_700.0, Sideband::Usb);
    let on = &tx[..tx.len() - FS as usize];
    let power = on.iter().map(|z| f64::from(z.norm_sqr())).sum::<f64>() / on.len() as f64;
    // Noise of unit density: S = snr * 2700, beacon 45 dBHz.
    let gain = (10f64.powf(snr_db / 10.0) * 2_700.0 / power).sqrt() as f32;
    let beacon_gain = 10f64.powf(4.5 / 2.0) as f32;
    let noise_gain = f64::from(FS).sqrt() as f32;
    let scale = 1e-4f32;

    let lo = SKY - LNB;
    let (telemetry_tx, telemetry) = mpsc::channel();
    let mut rt = RadioRuntime::new(
        telemetry_tx,
        RadioInit {
            input_rate_hz: FS,
            lo_hz: lo,
            digital_offset_hz: 0.0,
            lo_offset_hz: 0.0,
            max_deviation_hz: 5_000.0,
            dc_tunable: true,
            demod_mode: DemodMode::SsbUsb,
            ssb_bandwidth_hz: 5_500.0,
            audio_shift_hz: 1_300.0,
        },
    );
    let mut chain = RxChain::ssb(SsbRxChainConfig::new(FS, 5_500.0, 0.0, 1_300.0));
    rt.apply_command(
        RadioCommand::SetDigitalOffset(CHANNEL_HZ as f32),
        &mut chain,
    );
    let mut lock = BeaconLock::new(BeaconConfig {
        beacon_sky_hz: SKY,
        lnb_lo_hz: LNB,
        rit_hz: 0.0,
        input_rate_hz: FS,
    });
    let cfg = RxConfig {
        audio_shift_hz: 1_300.0,
        profiles: vec![p],
        ..RxConfig::new(&QO100_FAMILY)
    };
    let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
    let mut engine = RxEngine::new(cfg, Arc::clone(&ring));

    let apply = |actions: Vec<BeaconAction>, rt: &mut RadioRuntime, chain: &mut RxChain| {
        for a in actions {
            match a {
                BeaconAction::Rit(hz) => rt.apply_command(RadioCommand::SetRit(hz), chain),
                BeaconAction::Tap(t) => rt.apply_command(RadioCommand::SetBeaconTap(t), chain),
                BeaconAction::Lnb { .. } => panic!("no LO correction expected"),
                BeaconAction::Status(_) | BeaconAction::Message(_) => {}
            }
        }
    };
    apply(lock.start(), &mut rt, &mut chain);

    let lead = (LEAD_S * f64::from(FS)) as usize;
    let mut beacon = BeaconSource::new(f64::from(FS));
    let mut noise = Noise(42);
    let mut phase = 0.0f64;
    let mut rit_start_hz = None;
    let mut events = Vec::new();
    let total = lead + tx.len();
    let mut n = 0;
    while n < total {
        let len = 28_800.min(total - n);
        let iq: Vec<Complex32> = (n..n + len)
            .map(|i| {
                let error = 2_000.0 + drift * i as f64 / f64::from(FS);
                let hz = CHANNEL_HZ + error;
                phase =
                    (phase + std::f64::consts::TAU * hz / f64::from(FS)) % std::f64::consts::TAU;
                let mut z = noise.next() * noise_gain + beacon.next(error) * beacon_gain;
                if i >= lead {
                    z += tx[i - lead] * gain * Complex32::from_polar(1.0, phase as f32);
                }
                z * scale
            })
            .collect();
        let in_burst = n >= lead;
        if in_burst && rit_start_hz.is_none() {
            assert_eq!(lock.state(), BeaconState::Locked);
            rit_start_hz = Some(lock.rit_hz());
        }
        n += len;
        rt.on_iq(&iq);
        ring.push(&chain.process(&iq));
        while let Some(e) = engine.step() {
            events.extend(e);
        }
        let activity = Activity {
            rx_burst: in_burst,
            tx: false,
        };
        while let Ok(t) = telemetry.try_recv() {
            if let (RadioTelemetry::BeaconIq(b), true) = (t, follow || !in_burst) {
                apply(lock.on_iq(&b, activity), &mut rt, &mut chain);
            }
        }
        assert_eq!(
            rt.displayed_rf_hz() as f64,
            lo as f64 + CHANNEL_HZ,
            "the dial does not move"
        );
    }
    events.extend(engine.finish());
    let cw_ok = events
        .iter()
        .filter(|e| matches!(e, RxEvent::CwDecoded { .. }))
        .count() as u64;
    let files = events
        .iter()
        .filter(|e| matches!(e, RxEvent::FileComplete { .. }))
        .count();
    let o = Outcome {
        cw_ok,
        files,
        rit_start_hz: rit_start_hz.unwrap(),
        rit_end_hz: lock.rit_hz(),
    };
    println!(
        "{mode} {snr_db} dB, {drift} Hz/s, follow {follow}: {} CW, {} file, RIT {:.1} -> {:.1} Hz, burst {:.1} s",
        o.cw_ok,
        o.files,
        o.rit_start_hz,
        o.rit_end_hz,
        tx.len() as f64 / f64::from(FS)
    );
    o
}

fn following_costs_nothing(mode: &str, snr_db: f64) {
    for drift in [0.0, 0.3] {
        let held = receive(mode, snr_db, drift, false);
        let followed = receive(mode, snr_db, drift, true);
        assert_eq!(followed.files, 1, "{mode}");
        assert!(
            followed.cw_ok >= held.cw_ok,
            "{mode}, {drift} Hz/s: {} CW following, {} held",
            followed.cw_ok,
            held.cw_ok
        );
    }
}

#[test]
fn following_the_beacon_costs_nothing_8apsk() {
    following_costs_nothing("HIGH", 14.0);
}

#[test]
fn following_the_beacon_costs_nothing_64apsk() {
    following_costs_nothing("TURBO++", 22.0);
}

/// An LNB drifting faster than a burst can be followed (0.5 Hz/s): received
/// thanks to the RIT.
#[test]
fn fast_lnb_drift_is_taken_out() {
    let o = receive("HIGH", 14.0, 4.0, true);
    assert_eq!(o.files, 1);
    assert!(o.rit_end_hz - o.rit_start_hz > 20.0);
}
