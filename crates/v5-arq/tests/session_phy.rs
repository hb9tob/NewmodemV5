//! Whole sessions over the real physical layer: call, probe, objects both
//! ways with a dropout, disconnection. Every transmission is modulated, goes
//! through the repeater-like channel, and is decoded from its samples.

#[path = "../../v5-phy/tests/common/mod.rs"]
mod common;

use std::collections::VecDeque;

use common::{convolve, response_fir, Channel, Gauss, FS, RESPONSE_TAPS};
use v5_arq::frame::{Callsign, MaxRate, Reason};
use v5_arq::outgoing::Elements;
use v5_arq::station::{Action, Config, End, Expect, Input, Received, Station, Time};
use v5_phy::rx::connected::BurstDecoder;
use v5_phy::rx::probe::ProbeDecoder;
use v5_phy::rx::short::{ShortDecoder, ShortFrame};
use v5_phy::rx::window::CwKind;
use v5_phy::short::short_transmission_samples;
use v5_phy::{ShortKind, TxOptions};

/// End of reception to PTT, decoding included (ms).
const REACTION: Time = 200;

struct Receiver {
    s: ShortDecoder,
    l: ShortDecoder,
    probe: ProbeDecoder,
}

impl Receiver {
    fn elements(&self, e: Expect, audio: &[f32], head: &ShortFrame) -> Received {
        match e {
            Expect::Probe => Received::Probe(self.probe.measure(audio, 0, head)),
            Expect::Frames(_) => Received::Frames(
                self.l
                    .decode(audio, 0, head.start..f64::INFINITY)
                    .into_iter()
                    .filter_map(|f| Some((f.bytes?, f.mer_db)))
                    .collect(),
            ),
            Expect::Burst(plan) => {
                let sfs = BurstDecoder::new(plan).decode_all(audio, 0, head);
                let mer_db = sfs.iter().rev().find(|s| !s.partial).map(|s| -s.evm_db);
                let codewords = sfs
                    .into_iter()
                    .flat_map(|s| s.cws)
                    .filter_map(|c| match c.kind {
                        CwKind::Data { esi: Some(esi), .. } => Some((esi, c.bytes)),
                        _ => None,
                    })
                    .collect();
                Received::Burst { codewords, mer_db }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Link {
    hops: u32,
    /// Start of each transmission lost by the radios (s).
    cut_s: f64,
    /// SNR of a transmission at the starting level (dB).
    snr_db: f64,
    /// The transmitter clips at this amplitude.
    clip: f32,
    /// Transmission number whose second half is lost.
    dropout: Option<usize>,
}

struct Outcome {
    got: [Vec<u8>; 2],
    ended: [Option<End>; 2],
    log: Vec<String>,
    leads: Vec<f64>,
}

/// Runs a session where each host sends its objects once connected, one after
/// the other, and the caller then ends it.
fn run(link: Link, objects: [Vec<Vec<u8>>; 2]) -> Outcome {
    let calls: [Callsign; 2] = ["HB9TOB".parse().unwrap(), "HB9MM".parse().unwrap()];
    let mut st = calls.map(|_| {
        Station::new(Config {
            max_rate: MaxRate::Bd2667,
            max_keydown_s: 30,
            opening_s: 0,
            level_dbfs: -8.0,
        })
    });
    let rx = Receiver {
        s: ShortDecoder::new(ShortKind::S),
        l: ShortDecoder::new(ShortKind::L),
        probe: ProbeDecoder::new(),
    };
    let sent: [usize; 2] = [0, 1].map(|i| objects[i].iter().map(Vec::len).sum());
    let mut out = Outcome {
        got: [Vec::new(), Vec::new()],
        ended: [None, None],
        log: Vec::new(),
        leads: Vec::new(),
    };
    // Noise of the receivers: that of the SNR asked for, on a reference
    // transmission at the starting level.
    let fir = response_fir();
    let noise_gain = {
        let ch = Channel {
            snr_db: link.snr_db,
            drift_ppm: 0.0,
            seed: 1,
            hops: link.hops,
        };
        let x = short_transmission_samples(0.5, &[[7u8; 36]], &[], &TxOptions::default());
        let (_, n) = ch.parts(&[], &x);
        let unit = convolve(&Gauss::new(1).vec(n.len()), &fir);
        let p = |v: &[f32]| v.iter().map(|x| (x * x) as f64).sum::<f64>();
        (p(&n) / p(&unit)).sqrt() as f32
    };

    let mut now: Time = 0;
    let mut todo: VecDeque<(usize, Action)> = VecDeque::new();
    let give = |st: &mut [Station; 2], todo: &mut VecDeque<_>, t, who: usize, i| {
        todo.extend(st[who].handle(t, i).into_iter().map(|a| (who, a)));
    };
    give(&mut st, &mut todo, now, 1, Input::Listen(vec![calls[1]]));
    let connect = Input::Connect {
        from: calls[0],
        to: calls[1],
        tag: 0x5EA1,
    };
    give(&mut st, &mut todo, now, 0, connect);
    let mut closing = false;
    for _ in 0..400 {
        let Some((who, action)) = todo.pop_front() else {
            let due = (0..2).filter_map(|i| Some((st[i].deadline()?, i))).min();
            let Some((t, who)) = due else { break };
            now = now.max(t);
            give(&mut st, &mut todo, now, who, Input::Tick);
            continue;
        };
        match action {
            Action::Connected { caller, called } => {
                assert_eq!([caller, called], calls);
                for o in &objects[who] {
                    give(&mut st, &mut todo, now, who, Input::Send(o.clone()));
                }
            }
            Action::Deliver(b) => out.got[who].extend(b),
            Action::Ended(e) => out.ended[who] = Some(e),
            Action::Confirmed(_) => {}
            Action::Called(c) => assert_eq!(c, calls[0]),
            Action::Missed => {}
            Action::Expect(_) | Action::OtherVersion(_) => panic!("{action:?}"),
            Action::Transmit(t) => {
                let n = out.log.len();
                let mut x = t.samples();
                out.leads.push(t.lead_in_s);
                x[..(link.cut_s * FS) as usize].fill(0.0);
                if link.dropout == Some(n) {
                    let half = x.len() / 2;
                    x[half..].fill(0.0);
                }
                for v in &mut x {
                    *v = v.clamp(-link.clip, link.clip);
                }
                now += REACTION;
                let other = 1 - who;
                let ch = Channel {
                    snr_db: 200.0,
                    drift_ppm: [-70.0, 70.0][who],
                    seed: 1,
                    hops: link.hops,
                };
                let quiet = vec![0.0; (0.7 * FS) as usize];
                x.extend(vec![0.0; (0.1 * FS) as usize]);
                let (clean, _) = ch.parts(&quiet, &x);
                let noise = Gauss::new(100 + n as u64).vec(clean.len() + RESPONSE_TAPS);
                let noise = convolve(&noise, &fir);
                let audio: Vec<f32> = clean
                    .iter()
                    .zip(&noise[RESPONSE_TAPS..])
                    .map(|(s, n)| s + noise_gain * n)
                    .collect();
                let audio = ch.drift(&audio);
                let end = now + (t.duration_s() * 1000.0) as Time;

                // Receiver: the first S frames, then what they announce.
                // The S frames are in the first seconds.
                let start = &audio[..audio.len().min((2.5 * FS) as usize)];
                let heads: Vec<ShortFrame> =
                    rx.s.decode(start, 0, 0.0..f64::INFINITY)
                        .into_iter()
                        .filter(|f| f.bytes.is_some())
                        .collect();
                let mut line = format!("{} {:6.2} s ", ["A", "  B"][who], now as f64 / 1e3);
                line += &t.to_string();
                let mut expected = None;
                let mut later = Vec::new();
                for (i, h) in heads.iter().enumerate() {
                    let heard = rx.s.lead_in_heard(&audio, 0, h);
                    let input = Input::Head {
                        bytes: h.bytes.clone().unwrap(),
                        mer_db: h.mer_db,
                        lead_in: (i == 0).then_some((heard * 100.0).round() as u8),
                    };
                    let done = if t.elements == Elements::None {
                        end
                    } else {
                        now + 1000
                    };
                    for a in st[other].handle(done, input) {
                        match a {
                            Action::Expect(e) => expected = Some((e, h)),
                            a => later.push((other, a)),
                        }
                    }
                }
                now = end;
                give(&mut st, &mut todo, now, who, Input::Sent);
                if let Some((e, h)) = expected {
                    let got = rx.elements(e, &audio, h);
                    line += &match &got {
                        Received::Probe(p) => format!("; {} segments", p.len()),
                        Received::Frames(f) => format!("; {} decoded", f.len()),
                        Received::Burst { codewords, mer_db } => {
                            format!(
                                "; {} decoded, {:.1} dB",
                                codewords.len(),
                                mer_db.unwrap_or(0.0)
                            )
                        }
                    };
                    give(&mut st, &mut todo, now, other, Input::Elements(got));
                }
                todo.extend(later);
                println!("{line}");
                out.log.push(line);
            }
        }
        let all = (0..2).all(|i| out.got[1 - i].len() == sent[i]);
        if all && !closing {
            closing = true;
            give(&mut st, &mut todo, now, 0, Input::Disconnect);
        }
    }
    out
}

fn object(n: usize, seed: u32) -> Vec<u8> {
    (0..n as u32)
        .map(|i| ((i + seed).wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect()
}

fn check(link: Link, objects: [Vec<Vec<u8>>; 2]) -> Outcome {
    let o = run(link, objects.clone());
    for i in 0..2 {
        assert!(o.got[1 - i] == objects[i].concat(), "bytes of {i}");
        assert_eq!(o.ended[i], Some(End::Disconnected(Reason::Normal)));
    }
    o
}

/// Winlink-like: short texts and one message each way, the second half of
/// the caller's burst lost.
#[test]
fn session_through_a_repeater_with_a_dropout() {
    let objects = [
        vec![object(150, 1), object(6000, 2)],
        vec![object(60, 3), object(9, 4), object(3000, 5)],
    ];
    let link = Link {
        hops: 2,
        cut_s: 0.2,
        snr_db: 22.0,
        clip: 1.0,
        dropout: None,
    };
    let clean = check(link, objects.clone());
    // The caller's first burst of the 6000-byte object.
    let burst = clean
        .log
        .iter()
        .position(|l| l.starts_with('A') && l.contains(" x ") && !l.contains("+ 6 x"))
        .expect("a burst");
    println!("-- dropout in transmission {burst}");
    let link = Link {
        dropout: Some(burst),
        ..link
    };
    let lossy = check(link, objects);
    assert!(lossy.log.len() > clean.log.len());
    // A dropout does not end in slices.
    let slow = |l: &String| l.starts_with('A') && l.contains(" L;");
    assert!(!lossy.log.iter().any(slow));
    // The lead-in shrank to the part lost plus 150 ms.
    let last = clean.leads[clean.leads.len() - 3];
    assert!((0.34..=0.39).contains(&last), "{last}");
}

/// A radio that clips far below the starting level of both stations: a second
/// probe finds a level where the fast profiles work. Clipping lower still,
/// the call is given up.
#[test]
fn session_with_a_radio_set_too_loud() {
    let link = Link {
        hops: 1,
        cut_s: 0.03,
        snr_db: 60.0,
        clip: 0.03,
        dropout: None,
    };
    let objects = [vec![object(6000, 8)], vec![object(100, 9)]];
    let o = check(link, objects.clone());
    assert!(o.log.iter().any(|l| l.contains("round 1")));
    assert!(!o.log.iter().any(|l| l.contains("round 4")));
    assert!(o.log.iter().any(|l| l.contains(" x INSANE++")));

    let o = run(
        Link {
            clip: 0.003,
            ..link
        },
        objects,
    );
    // The called station was never connected.
    assert_eq!(o.ended[0], Some(End::TooLoud), "{:?}", o.log);
}

/// The fastest profile of a weak path is slow, and the session works.
#[test]
fn session_on_a_weak_path() {
    let link = Link {
        hops: 1,
        cut_s: 0.03,
        snr_db: 5.0,
        clip: 1.0,
        dropout: None,
    };
    let o = check(link, [vec![object(2500, 6)], vec![object(100, 7)]]);
    assert!(!o.log.iter().any(|l| l.contains("++")));
}
