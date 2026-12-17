//! Rest state of the TX side of each Pluto, between transmissions.
//!
//! While this program receives from a Pluto, its TX LO follows the dial, so
//! a transmission finds it already tuned. One transmission at a time goes on
//! the air; the TX LO is never moved under it, a dial turned meanwhile is
//! applied when it ends. The RIT, the LNB LO and the RX LO are no concern of
//! this module: it is only given the TX frequency.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::device;
use crate::error::PlutoError;

/// The LO is written once the dial has been still for this long.
const DIAL_SETTLE: Duration = Duration::from_millis(100);

/// Longest wait for the end of the previous transmission.
const PREVIOUS_TX_WAIT: Duration = Duration::from_secs(3);

static UPLINKS: LazyLock<Mutex<HashMap<String, Arc<Uplink>>>> = LazyLock::new(Mutex::default);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The uplink of the Pluto at `uri`.
pub(crate) fn of(uri: &str) -> Arc<Uplink> {
    let target = uri.to_string();
    Arc::clone(lock(&UPLINKS).entry(uri.to_string()).or_insert_with(|| {
        Arc::new(Uplink::new(move |hz| {
            device::write_tx_lo_at_rest(&target, hz)
        }))
    }))
}

/// The operator dialed `tx_hz` as the TX frequency of the Pluto at `uri`.
/// Returns at once; does nothing unless this program receives from it.
pub fn follow_tx_dial(uri: &str, tx_hz: u64) {
    of(uri).dialed(tx_hz);
}

type WriteLo = dyn Fn(u64) -> Result<(), PlutoError> + Send + Sync;

pub(crate) struct Uplink {
    /// Held while the LO is written and while a transmission takes or
    /// leaves the air, so the two never mix.
    on_air: Mutex<bool>,
    dial: Mutex<Dial>,
    write_lo: Box<WriteLo>,
}

struct Dial {
    /// RX streams of this program on the Pluto.
    receivers: usize,
    wanted_hz: Option<u64>,
    /// Last frequency given to the chip, `None` when unknown.
    written_hz: Option<u64>,
    moved: Instant,
    /// A writer thread is running.
    writer: bool,
}

impl Uplink {
    fn new(write_lo: impl Fn(u64) -> Result<(), PlutoError> + Send + Sync + 'static) -> Self {
        Self {
            on_air: Mutex::new(false),
            dial: Mutex::new(Dial {
                receivers: 0,
                wanted_hz: None,
                written_hz: None,
                moved: Instant::now(),
                writer: false,
            }),
            write_lo: Box::new(write_lo),
        }
    }

    pub(crate) fn is_on_air(&self) -> bool {
        *lock(&self.on_air)
    }

    /// An RX stream starts; the dial is followed until the guard is dropped.
    pub(crate) fn receiving(self: &Arc<Self>) -> Receiving {
        lock(&self.dial).receivers += 1;
        Receiving(Arc::clone(self))
    }

    fn dialed(self: &Arc<Self>, hz: u64) {
        {
            let mut dial = lock(&self.dial);
            if dial.receivers == 0 || dial.wanted_hz == Some(hz) {
                return;
            }
            dial.wanted_hz = Some(hz);
            dial.moved = Instant::now();
        }
        self.start_writer();
    }

    /// The chip was given `hz` by the opening of a stream or of a burst.
    pub(crate) fn lo_written(&self, hz: u64) {
        lock(&self.dial).written_hz = Some(hz);
    }

    /// Take the air, waiting for the end of the previous transmission.
    pub(crate) fn go_on_air(self: &Arc<Self>) -> Result<OnAir, PlutoError> {
        let deadline = Instant::now() + PREVIOUS_TX_WAIT;
        loop {
            {
                let mut on_air = lock(&self.on_air);
                if !*on_air {
                    *on_air = true;
                    return Ok(OnAir(Arc::clone(self)));
                }
            }
            if Instant::now() >= deadline {
                return Err(PlutoError::Stream(
                    "the Pluto is already transmitting".into(),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_writer(self: &Arc<Self>) {
        {
            let mut dial = lock(&self.dial);
            if dial.writer || dial.settled() {
                return;
            }
            dial.writer = true;
        }
        let uplink = Arc::clone(self);
        thread::spawn(move || uplink.follow_dial());
    }

    fn follow_dial(&self) {
        loop {
            let wait = DIAL_SETTLE.saturating_sub(lock(&self.dial).moved.elapsed());
            if !wait.is_zero() {
                thread::sleep(wait);
                continue;
            }
            let on_air = lock(&self.on_air);
            let hz = {
                let mut dial = lock(&self.dial);
                match dial.wanted_hz {
                    Some(hz) if !*on_air && !dial.settled() => hz,
                    // `on_air` is still held: a transmission that ends now
                    // sees `writer` false and starts the next writer.
                    _ => {
                        dial.writer = false;
                        return;
                    }
                }
            };
            let written = (self.write_lo)(hz);
            let mut dial = lock(&self.dial);
            match written {
                Ok(()) => dial.written_hz = Some(hz),
                Err(e) => {
                    // The next transmission checks the chip anyway.
                    eprintln!("[pluto] TX LO to {hz} Hz: {e}");
                    dial.written_hz = None;
                    if dial.wanted_hz == Some(hz) {
                        dial.wanted_hz = None;
                    }
                }
            }
        }
    }
}

impl Dial {
    fn settled(&self) -> bool {
        self.wanted_hz.is_none() || self.wanted_hz == self.written_hz
    }
}

/// An RX stream of this program on a Pluto.
pub(crate) struct Receiving(Arc<Uplink>);

impl Drop for Receiving {
    fn drop(&mut self) {
        let mut dial = lock(&self.0.dial);
        dial.receivers -= 1;
        if dial.receivers == 0 {
            dial.wanted_hz = None;
        }
    }
}

/// The right to transmit. Dropped once the PA is released.
pub(crate) struct OnAir(Arc<Uplink>);

impl Drop for OnAir {
    fn drop(&mut self) {
        *lock(&self.0.on_air) = false;
        self.0.start_writer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> (Arc<Uplink>, Arc<Mutex<Vec<u64>>>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&written);
        let uplink = Arc::new(Uplink::new(move |hz| {
            lock(&log).push(hz);
            Ok(())
        }));
        (uplink, written)
    }

    /// Wait for the writer to end, at most 5 s.
    fn settle(uplink: &Uplink) {
        for _ in 0..500 {
            if !lock(&uplink.dial).writer {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the writer does not end");
    }

    #[test]
    fn a_turning_dial_is_written_once_where_it_stops() {
        let (uplink, written) = recorder();
        let _rx = uplink.receiving();
        for hz in [10, 20, 30] {
            uplink.dialed(hz);
        }
        settle(&uplink);
        assert_eq!(*lock(&written), [30]);
        // Settings saved again, dial unmoved.
        uplink.dialed(30);
        settle(&uplink);
        assert_eq!(*lock(&written), [30]);
    }

    #[test]
    fn the_lo_never_moves_under_a_transmission() {
        let (uplink, written) = recorder();
        let _rx = uplink.receiving();
        let tx = uplink.go_on_air().unwrap();
        uplink.lo_written(10);
        uplink.dialed(20);
        settle(&uplink);
        assert!(lock(&written).is_empty());
        drop(tx);
        settle(&uplink);
        assert_eq!(*lock(&written), [20]);
    }

    #[test]
    fn without_reception_the_dial_is_not_followed() {
        let (uplink, written) = recorder();
        uplink.dialed(10);
        drop(uplink.receiving());
        uplink.dialed(20);
        settle(&uplink);
        assert!(lock(&written).is_empty());
    }

    #[test]
    fn one_transmission_at_a_time() {
        let (uplink, _) = recorder();
        let first = uplink.go_on_air().unwrap();
        assert!(uplink.is_on_air());
        let next = {
            let uplink = Arc::clone(&uplink);
            thread::spawn(move || uplink.go_on_air().is_ok())
        };
        thread::sleep(Duration::from_millis(50));
        assert!(!next.is_finished());
        drop(first);
        assert!(next.join().unwrap());
    }
}
