//! Dish pointing through the whole receiver: transponder I/Q with the two
//! beacons, the LNB off -> radio runtime (three NCOs, RIT) -> radio session
//! with its beacon lock -> level of the lower beacon.

use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use num_complex::{Complex32, Complex64};
use sdr_core::{DemodMode, RadioCommand, RadioTuning};
use sdr_dsp::beacon::BeaconSource;
use sdr_dsp::{RxChain, SsbRxChainConfig};
use sdr_radio::{RadioInit, RadioRuntime};
use v5_worker_base::beacon::{Activity, BeaconConfig};
use v5_worker_base::radio::{spawn_session, BeaconSetup, ListenPlan, RadioTuner, RadioUiCommand};
use v5_worker_base::RecordingSink;

const FS: u32 = 576_000;
const SKY: u64 = 10_489_750_000;
const LNB: u64 = 9_750_000_000;
/// The dial: 50 kHz over the middle beacon.
const DIAL_HZ: u64 = SKY - LNB + 50_000;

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

/// The dish off the satellite for 4 s, then on it. Levels of the last second
/// (dB) and the number of levels seen before the satellite.
fn point(lnb_error_hz: f64, snr_db: f64, lo_offset_hz: u64) -> (Vec<Option<f64>>, usize) {
    let lo = SKY - LNB + lo_offset_hz;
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
            ssb_bandwidth_hz: 2_700.0,
            audio_shift_hz: 0.0,
        },
    );
    let mut chain = RxChain::ssb(SsbRxChainConfig::new(FS, 2_700.0, 0.0, 0.0));
    let tuning = RadioTuning {
        dc_tunable: true,
        lo_offset_hz: 0.0,
        digital_window_hz: 200_000.0,
        dc_guard_hz: 0.0,
    };
    let mut tuner = RadioTuner::new(&tuning, lo, FS);
    tuner.pin_lo();
    rt.apply_command(tuner.tune_to(DIAL_HZ), &mut chain);

    let (audio_tx, audio_in) = mpsc::channel();
    let (control, commands) = mpsc::channel();
    let (ui, ui_rx) = mpsc::channel();
    let sink = Arc::new(RecordingSink::new());
    let setup = BeaconSetup {
        config: BeaconConfig {
            beacon_sky_hz: SKY,
            lnb_lo_hz: LNB,
            rit_hz: 0.0,
            input_rate_hz: FS,
        },
        lo_offset_hz,
        activity: Arc::new(Activity::default),
    };
    let listen = ListenPlan {
        mode: DemodMode::SsbUsb,
        audio_shift_hz: 0.0,
        ssb_bandwidth_hz: 2_700.0,
    };
    let (session, audio) = spawn_session(
        audio_in,
        telemetry,
        control,
        ui_rx,
        sink.clone(),
        tuner,
        Some(setup),
        listen,
    );
    ui.send(RadioUiCommand::SetPointing(true)).unwrap();

    let amp = |c_n0: f64| (c_n0 / f64::from(FS)).sqrt() as f32;
    let lower_amp = amp(10f64.powf(snr_db / 10.0) * 2_700.0);
    let middle_amp = amp(10f64.powf(4.2));
    let mut middle = BeaconSource::new(f64::from(FS));
    let (mut noise, mut keys) = (Noise(42), Noise(43));
    let (mut phase, mut mark) = (0.0f64, false);
    let mut lo_now = lo;
    let levels = || -> Vec<Option<f64>> {
        sink.events()
            .iter()
            .filter(|(n, _)| n == "radio_pointing")
            .map(|(_, v)| v["snr_db"].as_f64())
            .collect()
    };
    let (seconds, on_from) = (16, 4);
    let mut before = 0;
    let mut last = 0;
    for block in 0..seconds * 20 {
        while let Ok(cmd) = commands.try_recv() {
            if let RadioCommand::RetuneLo { lo_hz, .. } = cmd {
                lo_now = lo_hz;
            }
            rt.apply_command(cmd, &mut chain);
        }
        assert!(rt.displayed_rf_hz().abs_diff(DIAL_HZ) as f64 <= lnb_error_hz.abs() + 5.0);
        if block == on_from * 20 {
            before = levels().iter().flatten().count();
        }
        if block == (seconds - 1) * 20 {
            last = levels().len();
        }
        if block % 2 == 0 {
            mark = keys.u() < 0.5;
        }
        let on = block >= on_from * 20;
        let middle_hz = (SKY - LNB) as f64 + lnb_error_hz - lo_now as f64;
        let lower_hz = middle_hz - 250_000.0 + if mark { 400.0 } else { 0.0 };
        let iq: Vec<Complex32> = (0..FS as usize / 20)
            .map(|_| {
                let mut z = noise.next();
                if on {
                    phase += std::f64::consts::TAU * lower_hz / f64::from(FS);
                    phase %= std::f64::consts::TAU;
                    let c = Complex64::from_polar(1.0, phase);
                    z += Complex32::new(c.re as f32, c.im as f32) * lower_amp;
                    z += middle.next(middle_hz) * middle_amp;
                }
                z * 1e-3
            })
            .collect();
        rt.on_iq(&iq);
        // The session takes the telemetry when audio comes: the threads run
        // at their own pace, so each block waits for its audio to go through.
        audio_tx.send(chain.process(&iq)).unwrap();
        let start = Instant::now();
        audio.recv_timeout(Duration::from_secs(5)).unwrap();
        let pace = Duration::from_millis(8);
        std::thread::sleep(pace.saturating_sub(start.elapsed()));
    }
    std::thread::sleep(Duration::from_millis(100));
    let tail = levels().split_off(last);
    session.stop();
    (tail, before)
}

fn check(lnb_error_hz: f64, snr_db: f64, lo_offset_hz: u64) {
    let (tail, before) = point(lnb_error_hz, snr_db, lo_offset_hz);
    println!("{lnb_error_hz} Hz, {snr_db} dB: {tail:?}, {before} before");
    assert_eq!(before, 0, "a level without the satellite");
    assert!(tail.len() >= 4, "{tail:?}");
    for level in tail {
        let level = level.expect("beacon heard");
        assert!((level - snr_db).abs() < 1.2, "{level} for {snr_db} dB");
    }
}

#[test]
fn lnb_nearly_right() {
    check(1_500.0, 6.0, 0);
}

#[test]
fn lnb_far_off_zero_if_tuner() {
    check(-150_000.0, 12.0, 75_000);
}

#[test]
fn lnb_far_off_upwards() {
    check(180_000.0, 12.0, 0);
}
