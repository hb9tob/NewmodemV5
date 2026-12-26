//! Two link workers joined by memory in real time, without a sound card.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use v5_arq::frame::{Callsign, MaxRate, Reason};
use v5_arq::station::{Config, Doing, End, Progress};
use v5_phy::pn::Xorshift64Star;
use v5_worker::link_worker::LINK_RING;
use v5_worker::{spawn_link_worker, Air, AudioRing, LinkEvent, LinkRequest};
use v5_worker_base::WorkerHandle;

/// Block of the simulated sound card (samples): 10 ms.
const BLOCK: usize = 480;

/// One direction: what is sent comes out of the peer's ring in real time.
#[derive(Clone, Default)]
struct Cable(Arc<Mutex<VecDeque<f32>>>, Arc<Mutex<Option<f64>>>);

impl Air for Cable {
    fn send(&mut self, samples: Vec<f32>) {
        let mut samples = samples;
        // The start of the first long transmission is not heard.
        let mut cut = self.1.lock().unwrap();
        if samples.len() > 5 * 48_000 {
            if let Some(s) = cut.take() {
                samples[..(s * 48e3) as usize].fill(0.0);
            }
        }
        self.0.lock().unwrap().extend(samples);
    }
    fn is_over(&mut self) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().is_empty())
    }
}

struct Side {
    requests: Sender<LinkRequest>,
    events: Receiver<LinkEvent>,
    /// Log lines seen so far.
    logs: RefCell<Vec<String>>,
    _worker: WorkerHandle,
}

/// `noise`: amplitude of the noise received; 0 gives digital silence between
/// transmissions, as a virtual cable does.
fn pair(noise: f32, cuts: [Option<f64>; 2]) -> [Side; 2] {
    let cables = [Cable::default(), Cable::default()];
    for (c, cut) in cables.iter().zip(cuts) {
        *c.1.lock().unwrap() = cut;
    }
    let rings = [0, 1].map(|_| Arc::new(AudioRing::new(LINK_RING)));
    let sides = [0, 1].map(|i| {
        let config = Config {
            max_rate: MaxRate::Bd2667,
            max_keydown_s: 30,
            opening_s: 0,
            level_dbfs: -8.0,
        };
        let (requests, r) = channel();
        let (e, events) = channel();
        let (air, name) = (cables[i].clone(), ["A", "  B"][i]);
        let start = Instant::now();
        let worker = spawn_link_worker(
            config,
            false,
            Arc::clone(&rings[i]),
            move || Ok(air),
            r,
            move |event| {
                if let LinkEvent::Log(l) = &event {
                    println!("{:7.2} {name} {l}", start.elapsed().as_secs_f64());
                }
                let _ = e.send(event);
            },
        );
        Side {
            requests,
            events,
            logs: RefCell::default(),
            _worker: worker,
        }
    });
    let rings = rings.map(|r| Arc::downgrade(&r));
    std::thread::spawn(move || {
        let mut g = Xorshift64Star::from_state(5);
        let start = Instant::now();
        for n in 1.. {
            for (i, cable) in cables.iter().enumerate() {
                let Some(ring) = rings[1 - i].upgrade() else {
                    return;
                };
                let block: Vec<f32> = {
                    let mut c = cable.0.lock().unwrap();
                    let n = c.len().min(BLOCK);
                    c.drain(..n).collect()
                };
                let block: Vec<f32> = (0..BLOCK)
                    .map(|k| {
                        let u = (g.next_u64() >> 40) as f32 / (1u64 << 23) as f32 - 1.0;
                        block.get(k).unwrap_or(&0.0) + noise * u
                    })
                    .collect();
                ring.push(&block);
            }
            let due = start + Duration::from_millis(10 * n);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
    });
    sides
}

impl Side {
    fn ask(&self, r: LinkRequest) {
        self.requests.send(r).unwrap();
    }

    /// Events until `last`, that one included.
    fn until(&self, last: impl Fn(&LinkEvent) -> bool) -> Vec<LinkEvent> {
        let mut got = Vec::new();
        loop {
            let e = self.events.recv_timeout(Duration::from_secs(40)).unwrap();
            let end = last(&e);
            if let LinkEvent::Log(l) = &e {
                self.logs.borrow_mut().push(l.clone());
            }
            if !matches!(
                e,
                LinkEvent::Log(_)
                    | LinkEvent::Ptt(_)
                    | LinkEvent::Busy(_)
                    | LinkEvent::Status(_)
                    | LinkEvent::Progress(_)
                    | LinkEvent::Scope(_)
                    | LinkEvent::InputPeak(_)
            ) {
                got.push(e);
            }
            if end {
                return got;
            }
        }
    }
}

fn session(noise: f32) {
    let c: [Callsign; 2] = ["HB9TOB".parse().unwrap(), "HB9TOB-2".parse().unwrap()];
    let [a, b] = pair(noise, [None, None]);
    b.ask(LinkRequest::Listen(vec![c[1]]));
    a.ask(LinkRequest::Connect {
        from: c[0],
        to: c[1],
    });
    let up = LinkEvent::Connected {
        caller: c[0],
        called: c[1],
    };
    assert_eq!(a.until(|e| *e == up).len(), 1);
    assert_eq!(b.until(|e| *e == up)[0], LinkEvent::Called(c[0]));

    let object = |n: usize| (0..n).map(|i| ((i * i) >> 3) as u8).collect::<Vec<u8>>();
    let deliver = |n| move |e: &LinkEvent| *e == LinkEvent::Deliver(object(n));
    let shown = RefCell::new(Vec::new());
    for (from, to, n) in [(&b, &a, 60), (&a, &b, 6000), (&b, &a, 5), (&b, &a, 900)] {
        from.ask(LinkRequest::Send(object(n)));
        to.until(|e| {
            if let LinkEvent::Scope(s) = e {
                shown.borrow_mut().push(s.clone());
            }
            deliver(n)(e)
        });
        from.until(|e| *e == LinkEvent::Confirmed(n));
    }
    // The 6000 bytes at least went in superframes.
    let shown = shown.into_inner();
    assert!(shown.iter().any(|s| s.profile.is_some()));
    assert!(shown.iter().any(|s| s.profile.is_none()));
    assert!(shown
        .iter()
        .all(|s| s.mer_db > 10.0 && s.symbols.len() > 100));
    a.ask(LinkRequest::Disconnect);
    let end = LinkEvent::Ended(End::Disconnected(Reason::Normal));
    b.until(|e| *e == end);
    a.until(|e| *e == end);
}

#[test]
fn session_with_digital_silence() {
    session(0.0);
}

#[test]
fn session_with_noise() {
    session(0.02);
}

/// The peer does not listen; nor does a dead capture go unnoticed.
#[test]
fn no_answer() {
    let c: [Callsign; 2] = ["HB9TOB".parse().unwrap(), "HB9TOB-2".parse().unwrap()];
    let [a, b] = pair(0.0, [None, None]);
    a.ask(LinkRequest::Connect {
        from: c[0],
        to: c[1],
    });
    let got = a.until(|e| matches!(e, LinkEvent::Ended(_)));
    assert_eq!(got, [LinkEvent::Ended(End::NoAnswer)]);
    assert!(b.events.try_iter().all(|e| match e {
        LinkEvent::Status(s) => s.doing == Doing::Idle,
        LinkEvent::Scope(s) => s.profile.is_none(),
        LinkEvent::Log(_) | LinkEvent::Busy(_) | LinkEvent::InputPeak(_) => true,
        _ => false,
    }));
}

/// Both operators see a burst go by, codeword after codeword.
#[test]
fn progress_during_a_burst() {
    let c: [Callsign; 2] = ["HB9TOB".parse().unwrap(), "HB9TOB-2".parse().unwrap()];
    let [a, b] = pair(0.02, [None, None]);
    b.ask(LinkRequest::Listen(vec![c[1]]));
    a.ask(LinkRequest::Connect {
        from: c[0],
        to: c[1],
    });
    a.until(|e| matches!(e, LinkEvent::Connected { .. }));
    let object: Vec<u8> = (0..12_000u32).map(|i| ((i * i) >> 3) as u8).collect();
    let k = object.len().div_ceil(216);
    a.ask(LinkRequest::Send(object.clone()));
    let watch = |side: &Side, last: LinkEvent| {
        let seen: RefCell<Vec<Progress>> = RefCell::default();
        side.until(|e| {
            if let LinkEvent::Progress(p) = e {
                seen.borrow_mut().push(*p);
            }
            *e == last
        });
        seen.into_inner()
    };
    let sent = watch(&a, LinkEvent::Confirmed(object.len()));
    let got = watch(&b, LinkEvent::Deliver(object));
    let steps: Vec<usize> = sent.iter().map(|p| p.sent).collect();
    assert!(steps.is_sorted() && steps.len() > 20, "{steps:?}");
    assert!(sent.iter().all(|p| p.to_send == k && p.confirmed == 0));
    // One superframe at least before the end of the burst.
    let part = |p: &Progress| p.received > 0 && p.received < k && p.to_receive == Some(k);
    assert!(got.iter().any(part), "{got:?}");
}

#[test]
fn a_dead_capture_is_reported() {
    let (_keep, r) = channel();
    let (e, events) = channel();
    let config = Config {
        max_rate: MaxRate::Bd2667,
        max_keydown_s: 30,
        opening_s: 0,
        level_dbfs: -8.0,
    };
    let ring = Arc::new(AudioRing::new(LINK_RING));
    let _w = spawn_link_worker(
        config,
        false,
        ring,
        || Ok(Cable::default()),
        r,
        move |x| {
            let _ = e.send(x);
        },
    );
    let next = || events.recv_timeout(Duration::from_secs(6)).unwrap();
    assert!(matches!(next(), LinkEvent::Status(s) if s.doing == Doing::Idle));
    assert!(matches!(next(), LinkEvent::Failed(_)));
}

/// The start of a burst is lost: the S frame alone, then the first superframe
/// too. The station that missed it does not key over it, and only what is
/// missing is sent again.
#[test]
fn a_burst_without_its_s_frame() {
    let c: [Callsign; 2] = ["HB9TOB".parse().unwrap(), "HB9TOB-2".parse().unwrap()];
    let [a, b] = pair(0.02, [Some(0.31), Some(0.36)]);
    b.ask(LinkRequest::Listen(vec![c[1]]));
    a.ask(LinkRequest::Connect {
        from: c[0],
        to: c[1],
    });
    let up = LinkEvent::Connected {
        caller: c[0],
        called: c[1],
    };
    a.until(|e| *e == up);
    b.until(|e| *e == up);
    let object: Vec<u8> = (0..12_000u32).map(|i| ((i * i) >> 3) as u8).collect();
    let mut bursts = Vec::new();
    for (from, to) in [(&a, &b), (&b, &a)] {
        from.ask(LinkRequest::Send(object.clone()));
        to.until(|e| *e == LinkEvent::Deliver(object.clone()));
        from.until(|e| *e == LinkEvent::Confirmed(object.len()));
        let logs = from.logs.borrow();
        let sizes: Vec<usize> = logs
            .iter()
            .filter_map(|l| {
                l.split_once(" x INSANE")?
                    .0
                    .rsplit(' ')
                    .next()?
                    .parse()
                    .ok()
            })
            .collect();
        bursts.push(sizes);
    }
    // K = 56, and 3 of repair; superframes of 24.
    assert_eq!(bursts[0], [59]);
    assert_eq!(bursts[1], [59, 56 - 35 + 2]);
}
