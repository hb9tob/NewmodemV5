//! State of a followed burst (spec section 8, "Following"): where and about
//! which carrier its next superframe is expected. Pure bookkeeping, the
//! analysis is [`RxEngine`](crate::RxEngine)'s.

use v5_phy::ctrl::{CtrlPayload, FLAG_META};
use v5_phy::rx::window::{CwKind, SfResult};
use v5_phy::Profile;

use crate::rx_worker::EARLY_MARGIN_S;
use crate::tracker::len_at;
use crate::FS;

/// Estimates of one superframe (absolute start).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    pub start: f64,
    pub sfo_ppm: f64,
    pub cfo_hz: f64,
}

/// A superframe that was missed or not fully decoded, tried once more when
/// the next one is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pending {
    pub counter: i64,
    /// Start predicted, or found.
    pub start: f64,
    /// The superframe before it, when it was decoded.
    pub before: Option<Estimate>,
}

impl Pending {
    /// Estimates from the neighbours: this SF's end is the start of `next`.
    /// Midway between both neighbours; the start from the one before only
    /// when a transmission gap separates them (they disagree by more than
    /// half a symbol).
    pub fn between(&self, p: &Profile, next: &Estimate) -> Estimate {
        let sfo_ppm = self
            .before
            .map_or(next.sfo_ppm, |b| 0.5 * (b.sfo_ppm + next.sfo_ppm));
        let cfo_hz = self
            .before
            .map_or(next.cfo_hz, |b| 0.5 * (b.cfo_hz + next.cfo_hz));
        let t = p.sps as f64 * (1.0 + sfo_ppm * 1e-6);
        let back = next.start - len_at(p, self.counter) as f64 * t;
        let start = match self.before {
            None => back,
            Some(b) => {
                let fwd = b.start + len_at(p, self.counter - 1) as f64 * t;
                if (fwd - back).abs() <= 0.5 * t {
                    0.5 * (fwd + back)
                } else {
                    fwd
                }
            }
        };
        Estimate {
            start,
            sfo_ppm,
            cfo_hz,
        }
    }
}

/// What following did: counts over the stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FollowStats {
    /// Superframes analysed at their predicted place, and those not found.
    pub sfs: u64,
    pub missed: u64,
    /// Bursts lost (too many superframes missed in a row).
    pub lost: u64,
    /// Further attempts (coarse CFO; from the neighbours) and the codewords
    /// they recovered.
    pub retries: [u64; 2],
    pub recovered: [u64; 2],
}

/// The followed burst.
#[derive(Clone, Debug)]
pub struct Follow {
    pub profile: &'static Profile,
    /// Next superframe: start (absolute sample) and sf_counter.
    pub start: f64,
    pub counter: i64,
    /// That superframe was found later than predicted, cut by the end of
    /// its span: the next analysis waits for all of it.
    pub delayed: bool,
    /// The superframe just before it, if decoded.
    pub last: Option<Estimate>,
    /// Centre (absolute sample) of the superframe the CFO was read on.
    pub cfo_at: f64,
    /// Rate of the carrier there (Hz/s).
    pub drift_hz_per_s: f64,
    /// Superframes missed in a row.
    pub missed: usize,
    /// Audio received up to there: the search resumes there if the burst
    /// is lost.
    pub resume: u64,
    pub pending: Option<Pending>,
}

impl Follow {
    /// From a superframe of a search window with its CTRL `c`: it is the
    /// next one to analyse when the window cut it, the one before
    /// otherwise.
    pub fn new(sf: &SfResult, c: &CtrlPayload) -> Self {
        let mut f = Self {
            profile: sf.profile,
            start: sf.start,
            counter: i64::from(c.sf_counter),
            delayed: false,
            last: None,
            cfo_at: centre(sf),
            drift_hz_per_s: sf.drift_hz_per_s,
            missed: 0,
            resume: sf.start.max(0.0) as u64,
            pending: None,
        };
        if !sf.partial {
            let here = Estimate {
                start: sf.start,
                sfo_ppm: sf.sfo_ppm,
                cfo_hz: sf.cfo_hz,
            };
            f.advance(
                sf,
                Some(here),
                sf.profile.sps as f64 * (1.0 + sf.sfo_ppm * 1e-6),
            );
        }
        f
    }

    /// Length (symbols) of superframe `counter`.
    pub fn len_of(&self, counter: i64) -> usize {
        len_at(self.profile, counter)
    }

    /// Absolute sample from which the next superframe is whole.
    pub fn due(&self) -> u64 {
        let len = self.len_of(self.counter) * self.profile.sps;
        (self.start + len as f64 + EARLY_MARGIN_S * FS) as u64
    }

    /// Past the superframe `sf` just found; `here`: its estimates, when
    /// something of it decoded (its predicted start is kept otherwise).
    /// `period`: received symbol period (samples).
    pub fn advance(&mut self, sf: &SfResult, here: Option<Estimate>, period: f64) {
        let start = here.map_or(self.start, |e| e.start);
        let len = match sf.ctrl {
            Some(c) if c.has_flag(FLAG_META) => self.profile.l_sf_meta(),
            Some(_) => self.profile.l_sf(),
            None => self.len_of(self.counter),
        };
        self.resume = received_to(sf, start, len, period);
        self.start = start + len as f64 * period;
        self.counter += 1;
        self.delayed = false;
        self.last = here;
        self.missed = 0;
        if here.is_some() {
            self.cfo_at = centre(sf);
            self.drift_hz_per_s = sf.drift_hz_per_s;
        }
    }

    /// Carrier (Hz) at the centre of the next superframe, from the CFO
    /// `cfo_hz` read at `cfo_at`.
    pub fn predicted_cfo(&self, cfo_hz: f64) -> f64 {
        let centre = self.start + half_sf(self.profile);
        cfo_hz + self.drift_hz_per_s * (centre - self.cfo_at) / FS
    }

    /// Past the superframe just missed.
    pub fn skip(&mut self, period: f64) {
        self.start += self.len_of(self.counter) as f64 * period;
        self.counter += 1;
        self.delayed = false;
        self.last = None;
    }
}

fn centre(sf: &SfResult) -> f64 {
    sf.start + half_sf(sf.profile)
}

fn half_sf(p: &Profile) -> f64 {
    0.5 * (p.l_sf() * p.sps) as f64
}

/// Absolute sample up to which `sf` was received: its end, or the end of
/// the last codeword decoded (another signal may have cut it there).
fn received_to(sf: &SfResult, start: f64, len: usize, period: f64) -> u64 {
    let p = sf.profile;
    let data_ok = |k: &CwKind| match *k {
        CwKind::Data { index, .. } => usize::from(index) + 1,
        CwKind::Meta => 0,
    };
    let read = sf.cws.iter().map(|c| data_ok(&c.kind));
    let read = read.chain(sf.skipped.iter().map(data_ok)).max();
    let missing = p.n_cw() - read.unwrap_or(0);
    let symbols = len - missing * p.l_cw();
    (start + symbols as f64 * period).max(0.0) as u64
}
