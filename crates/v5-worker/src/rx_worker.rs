//! RX worker: capture ring -> overlapping analysis windows -> stateless
//! window decoder -> SF tracker -> session store -> events.
//!
//! - Windows. Length `W = L_max + H + 0.5 s` (`L_max` = longest SF with
//!   META of the enabled profiles), hop `H` (1 s nominal): every SF lies
//!   fully inside at least one window, also when the CPU guard lengthens
//!   the hop. Window `n` covers `[a_n, a_n + W)` with `a_{n+1} = a_n + H`;
//!   it is decoded as soon as its last sample is captured. When a window
//!   sees a new SF cut by its end, an extra window ending
//!   [`EARLY_MARGIN_S`] after that SF's predicted end is decoded too, so
//!   the first codewords do not wait for the hop grid (entry latency).
//! - Hints passed to each window: the median SFO of recent SFs, the CFO of
//!   the last one, the predicted next SF starts and the codewords already
//!   decoded ([`Tracker`]); windows stay independent (CLAUDE.md rule 5).
//! - Following (families whose carrier is not tied to the clock, spec
//!   section 8). The first CTRL decoded in a window, also of an SF cut by
//!   its end, stops the windows: from then on each SF of the burst is
//!   analysed once, [`EARLY_MARGIN_S`] after its predicted end, on its own
//!   span of audio ([`Follow`]), with further attempts when it does not
//!   decode. The windows resume after the end of the burst, or from the
//!   last SF received when the burst is lost; they never reach back before
//!   that point.
//! - Audio. The capture thread writes into an [`AudioRing`] of capacity
//!   `W_max + 10 s` and never blocks. If the worker falls behind by more
//!   than that, the oldest audio is overwritten; the worker resumes at the
//!   oldest sample left and reports the gap with a `Backlog` event.
//! - CPU guard. The wall time of each window over the hop (smoothed) is the
//!   duty. Above [`DUTY_HIGH`] the hop grows by [`HOP_STEP_S`] up to
//!   [`HOP_MAX_S`]; below [`DUTY_LOW`] it shrinks back to the nominal hop.
//!   Every window reports it in `Stats`. Audio is never skipped silently.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use v5_framing::app_header::decode_meta_payload;
use v5_phy::ctrl::{FLAG_EOT, FLAG_LAST_SF, FLAG_META};
use v5_phy::family::{family, CarrierPolicy};
use v5_phy::rx::acquire::symbols_to_end;
use v5_phy::rx::symbols::StageTimes;
use v5_phy::rx::track::SfSearch;
use v5_phy::rx::window::{CwSlot, KnownSf, Prior, SfResult, WindowDecoder, WindowResult};
use v5_phy::{ChannelFamily, Profile};
use v5_worker_base::{EventSink, WorkerHandle};

use crate::events::{EndReason, RxEvent};
use crate::follow::{Estimate, Follow, FollowStats, Pending};
use crate::ring::{AudioRing, Read};
use crate::session_store::SessionStore;
use crate::tracker::{meta_at, Tracker};
use crate::FS;

/// Nominal hop (s).
pub const HOP_S: f64 = 1.0;
/// Longest hop the CPU guard goes to (s).
pub const HOP_MAX_S: f64 = 2.0;
/// Hop increment of the CPU guard (s).
pub const HOP_STEP_S: f64 = 0.25;
/// Duty above which the hop grows.
pub const DUTY_HIGH: f64 = 0.8;
/// Duty below which the hop shrinks back.
pub const DUTY_LOW: f64 = 0.4;
/// Window margin beyond the longest SF and the hop (s).
pub const WINDOW_MARGIN_S: f64 = 0.5;
/// Audio the ring holds beyond the longest window (s).
pub const RING_SLACK_S: f64 = 10.0;
/// Stream time a track is kept after the last window that saw it (s).
pub const TRACK_KEEP_S: f64 = 30.0;
/// Extra window end beyond the predicted end of a new SF (s): FFE and RRC
/// margins plus the SFO and timing uncertainty.
pub const EARLY_MARGIN_S: f64 = 0.1;
/// Slack after the predicted end of a burst's next SF before it counts as
/// lost (s): the longest hop plus a second, so every window that could
/// hold it whole was decoded.
pub const LOST_MARGIN_S: f64 = HOP_MAX_S + 1.0;
/// Shortest window searched (s), after the end of a burst.
pub const SEARCH_MIN_S: f64 = 1.0;
/// Audio before the earliest start searched of a followed SF (s): filter
/// and equaliser margins.
pub const FOLLOW_LEAD_S: f64 = 0.05;
/// SFs the SFO prior is the median of.
const SFO_HISTORY: usize = 8;
/// Smoothing of the duty (weight of the newest window).
const DUTY_ALPHA: f64 = 0.3;

#[derive(Clone, Debug)]
pub struct RxConfig {
    /// Profiles searched: a subset of the station's channel family table
    /// (spec section 2.1; never more than one family).
    pub profiles: Vec<&'static Profile>,
    /// Where reassembled files go (`None`: not written).
    pub out_dir: Option<PathBuf>,
    /// Station RX audio shift (Hz, spec section 1): a signal sent at audio
    /// frequency f arrives at f + shift (an SDR receiver tuned lower on
    /// purpose). 0 for a transceiver's audio. Ignored by a family that
    /// searches no CFO (FM).
    pub audio_shift_hz: f64,
}

impl RxConfig {
    /// Every profile of `family`, no output directory.
    pub fn new(family: &'static ChannelFamily) -> Self {
        Self {
            profiles: family.profiles.iter().collect(),
            out_dir: None,
            audio_shift_hz: 0.0,
        }
    }

    /// Longest SF (with META) of the enabled profiles (s).
    pub fn l_max_s(&self) -> f64 {
        self.profiles
            .iter()
            .map(|p| p.symbols_to_s(p.l_sf_meta()))
            .fold(0.0, f64::max)
    }

    /// Window length for hop `hop_s` (s).
    pub fn window_s(&self, hop_s: f64) -> f64 {
        self.l_max_s() + hop_s + WINDOW_MARGIN_S
    }

    /// Ring capacity (samples): longest window + [`RING_SLACK_S`].
    pub fn ring_capacity(&self) -> usize {
        ((self.window_s(HOP_MAX_S) + RING_SLACK_S) * FS).ceil() as usize
    }
}

fn samples(s: f64) -> u64 {
    (s * FS).round() as u64
}

/// The synchronous RX pipeline over a ring; [`spawn_rx_worker`] runs it on
/// a thread.
pub struct RxEngine {
    cfg: RxConfig,
    ring: Arc<AudioRing>,
    decoder: WindowDecoder,
    tracker: Tracker,
    store: SessionStore,
    policy: &'static CarrierPolicy,
    /// The burst under way, when it is followed SF by SF.
    follow: Option<Follow>,
    follow_stats: FollowStats,
    /// CFO of the last SF decoded (Hz), kept from one burst to the next.
    cfo_hz: Option<f64>,
    /// Windows hold no audio before this absolute sample.
    floor: u64,
    /// Start of the next window (absolute sample; negative when a window
    /// cut at `floor` ends before one window length).
    next: i64,
    hop_s: f64,
    duty: f64,
    sfo: Vec<f64>,
    buf: Vec<f32>,
    /// End of the last window decoded.
    done_to: u64,
    /// Ends of the extra windows due (absolute samples, sorted).
    early: Vec<u64>,
    /// Decoder stage times summed over every window.
    times: StageTimes,
    /// Search windows decoded.
    windows: u64,
    /// Last SFs (profile index, start) a `SignalLost` was reported after.
    lost: Vec<(u8, f64)>,
}

impl RxEngine {
    pub fn new(cfg: RxConfig, ring: Arc<AudioRing>) -> Self {
        assert!(
            ring.capacity() as u64 >= samples(cfg.window_s(HOP_MAX_S)),
            "ring shorter than the longest window"
        );
        Self {
            decoder: WindowDecoder::new(cfg.profiles.iter().copied())
                .with_audio_shift(cfg.audio_shift_hz),
            store: SessionStore::new(cfg.out_dir.clone()),
            policy: &family(cfg.profiles[0].family).carrier,
            follow: None,
            follow_stats: FollowStats::default(),
            cfo_hz: None,
            floor: 0,
            cfg,
            ring,
            tracker: Tracker::default(),
            next: 0,
            hop_s: HOP_S,
            duty: 0.0,
            sfo: Vec::new(),
            buf: Vec::new(),
            done_to: 0,
            early: Vec::new(),
            times: StageTimes::default(),
            windows: 0,
            lost: Vec::new(),
        }
    }

    /// Decoder stage times summed over every window so far.
    pub fn stage_times(&self) -> &StageTimes {
        &self.times
    }

    /// Search windows decoded so far.
    pub fn search_windows(&self) -> u64 {
        self.windows
    }

    /// What following bursts did so far.
    pub fn follow_stats(&self) -> &FollowStats {
        &self.follow_stats
    }

    /// Whether bursts are followed SF by SF (carrier policy of the family).
    fn follows(&self) -> bool {
        !self.policy.carrier_tied_to_clock
    }

    pub fn hop_s(&self) -> f64 {
        self.hop_s
    }

    pub fn window_s(&self) -> f64 {
        self.cfg.window_s(self.hop_s)
    }

    /// Decode the next window if its audio is captured. `None`: nothing to
    /// do yet.
    pub fn step(&mut self) -> Option<Vec<RxEvent>> {
        if let Some(f) = &self.follow {
            let due = f.due();
            if self.ring.written() < due {
                return None;
            }
            let mut out = Vec::new();
            self.follow_sf(due, &mut out);
            return Some(out);
        }
        let w = samples(self.window_s());
        self.buf.resize(w as usize, 0.0);
        let mut out = Vec::new();
        // Windows go in order of their end; an extra window is useless once
        // a window ending at or after it was decoded (that one, ending less
        // than a hop later, holds the SF too).
        let done = self.done_to;
        self.early.retain(|&e| e > done && e >= w);
        if let Some(&e) = self.early.first() {
            if (e as i64) < self.next + w as i64 {
                match self.ring.read(e - w, &mut self.buf) {
                    Read::Ok => {
                        self.early.remove(0);
                        self.decode(e - w, true, &mut out);
                        return Some(out);
                    }
                    Read::NotYet { .. } => return None,
                    Read::Overwritten { .. } => {
                        self.early.remove(0);
                    }
                }
            }
        }
        let a = loop {
            let end = self.next + w as i64;
            let a = self.next.max(self.floor as i64);
            if end - a < (samples(SEARCH_MIN_S) as i64).min(w as i64) {
                self.next += samples(self.hop_s) as i64;
                continue;
            }
            self.buf.resize((end - a) as usize, 0.0);
            match self.ring.read(a as u64, &mut self.buf) {
                Read::Ok => break a as u64,
                Read::NotYet { .. } => {
                    return (!out.is_empty()).then_some(out);
                }
                Read::Overwritten { oldest } => {
                    out.push(RxEvent::Backlog {
                        dropped_ms: (oldest as i64 - a) as f64 / FS * 1e3,
                        at_s: oldest as f64 / FS,
                    });
                    self.next = oldest as i64;
                }
            }
        };
        self.next += samples(self.hop_s) as i64;
        self.decode(a, true, &mut out);
        Some(out)
    }

    /// End of the input: decode the tail not yet covered by a full window
    /// and end every open session.
    pub fn finish(&mut self) -> Vec<RxEvent> {
        let mut out = Vec::new();
        let written = self.ring.written();
        // The SF of a followed burst whose last margin was not captured.
        if let Some(f) = &self.follow {
            if written + samples(EARLY_MARGIN_S) >= f.due() {
                self.follow_sf(written, &mut out);
            }
        }
        if self.follow.is_none() && written > self.done_to.max(self.floor) {
            let w = samples(self.window_s())
                .min(written - self.floor)
                .min(self.ring.capacity() as u64);
            let a = written - w;
            self.buf.resize(w as usize, 0.0);
            if self.ring.read(a, &mut self.buf) == Read::Ok {
                self.decode(a, false, &mut out);
            }
        }
        self.store.finish(written, &mut out);
        out
    }

    /// Search one window (`buf`, from absolute sample `a`). `lock`: a burst
    /// found there may be followed (more audio is to come).
    fn decode(&mut self, a: u64, lock: bool, out: &mut Vec<RxEvent>) {
        let t0 = Instant::now();
        let end = a + self.buf.len() as u64;
        let prior = Prior {
            sfo_ppm: self.sfo_prior(),
            cfo_hz: self.cfo_hz,
            near_only: lock && !self.windows.is_multiple_of(self.policy.far_every),
            expected: if self.follows() {
                Vec::new()
            } else {
                self.tracker.expected()
            },
        };
        let known = self.tracker.known();
        let res = self.decoder.decode(&self.buf, a, &prior, &known);
        self.windows += 1;

        // New SFs cut by the window end: an extra window once they are in.
        for sf in res.sfs.iter().filter(|s| s.partial && s.start > a as f64) {
            let p = sf.profile;
            let len = if sf.ctrl.is_some_and(|c| !c.has_flag(FLAG_META)) {
                p.l_sf()
            } else {
                p.l_sf_meta()
            };
            let t = p.sps as f64 * (1.0 + sf.sfo_ppm * 1e-6);
            let due = (sf.start + len as f64 * t) as u64 + samples(EARLY_MARGIN_S);
            let tracked = self
                .tracker
                .tracks
                .iter()
                .any(|tr| tr.profile.index == p.index && (tr.start - sf.start).abs() < t);
            if !tracked && due > end && !self.early.iter().any(|&x| x.abs_diff(due) < samples(0.5))
            {
                self.early.push(due);
                self.early.sort_unstable();
            }
        }
        self.absorb(&res, end, out);
        if lock && self.follows() {
            self.lock_on(&res.sfs, end);
        }
        let elapsed = t0.elapsed().as_secs_f64();
        self.report(elapsed, self.hop_s, &res.sfs, end, out);
        if self.duty > DUTY_HIGH && self.hop_s < HOP_MAX_S {
            self.hop_s = (self.hop_s + HOP_STEP_S).min(HOP_MAX_S);
        } else if self.duty < DUTY_LOW && self.hop_s > HOP_S {
            self.hop_s = (self.hop_s - HOP_STEP_S).max(HOP_S);
        }
    }

    /// Follow the burst of the latest CTRL in `sfs`, or resume the search
    /// behind it when that SF ends it.
    fn lock_on(&mut self, sfs: &[SfResult], end: u64) {
        let Some((sf, c)) = sfs
            .iter()
            .filter_map(|s| Some((s, s.ctrl?)))
            .max_by(|a, b| a.0.start.total_cmp(&b.0.start))
        else {
            return;
        };
        self.early.clear();
        if !sf.partial && (c.has_flag(FLAG_LAST_SF) || c.has_flag(FLAG_EOT)) {
            self.search_from(end_of_burst(sf), end);
            return;
        }
        self.sfo.clear();
        self.sfo.push(sf.sfo_ppm);
        self.cfo_hz = Some(sf.cfo_hz);
        let mut f = Follow::new(sf, &c);
        // The SF before the one cut by the window end.
        if sf.partial {
            f.pending = sfs
                .iter()
                .filter(|s| !s.partial && !s.failed.is_empty())
                .find(|s| s.ctrl.is_some_and(|p| p.sf_counter + 1 == c.sf_counter))
                .map(|s| Pending {
                    counter: f.counter - 1,
                    start: s.start,
                    before: None,
                });
        } else if !sf.failed.is_empty() {
            f.pending = Some(Pending {
                counter: f.counter - 1,
                start: sf.start,
                before: None,
            });
        }
        self.follow = Some(f);
    }

    /// Resume the windows on the audio from `floor` on; `done`: end of the
    /// audio analysed so far.
    fn search_from(&mut self, floor: u64, done: u64) {
        let w = samples(self.window_s());
        let end = (floor + samples(SEARCH_MIN_S)).max(done).min(floor + w);
        self.follow = None;
        self.floor = floor;
        self.next = end as i64 - w as i64;
        self.early.clear();
    }

    /// Decode the SF `search` describes (absolute start) with the audio
    /// `from..to`; `None` when the ring no longer holds it. The result is
    /// handed on, the codewords it brought are returned with it.
    fn attempt(
        &mut self,
        profile: &'static Profile,
        counter: i64,
        search: SfSearch,
        (from, to): (u64, u64),
        now: u64,
        out: &mut Vec<RxEvent>,
    ) -> Option<(Option<SfResult>, u64)> {
        self.buf.resize(to.saturating_sub(from) as usize, 0.0);
        if self.ring.read(from, &mut self.buf) != Read::Ok {
            return None;
        }
        let t0 = from as f64;
        let (search, start) = match search {
            SfSearch::Near {
                start,
                sfo_ppm,
                cfo_hz,
                drift_hz_per_s,
                span_hz,
            } => (
                SfSearch::Near {
                    start: start - t0,
                    sfo_ppm,
                    cfo_hz,
                    drift_hz_per_s,
                    span_hz,
                },
                start,
            ),
            SfSearch::Coarse {
                start,
                sfo_ppm,
                cfo_hz,
                drift_hz_per_s,
            } => (
                SfSearch::Coarse {
                    start: start - t0,
                    sfo_ppm,
                    cfo_hz,
                    drift_hz_per_s,
                },
                start,
            ),
            SfSearch::Exact {
                start,
                sfo_ppm,
                cfo_hz,
            } => (
                SfSearch::Exact {
                    start: start - t0,
                    sfo_ppm,
                    cfo_hz,
                },
                start,
            ),
        };
        // Codewords of earlier attempts; the grid is the schedule's.
        let reach = self.policy.track_reach_s * FS;
        let known = self
            .tracker
            .known()
            .into_iter()
            .filter(|k| k.profile_index == profile.index && (k.start - start).abs() <= reach)
            .min_by(|a, b| (a.start - start).abs().total_cmp(&(b.start - start).abs()))
            .unwrap_or(KnownSf {
                profile_index: profile.index,
                start,
                has_meta: meta_at(profile, counter),
                cws: Vec::new(),
            });
        let mut res = self
            .decoder
            .decode_at(&self.buf, from, profile, &search, Some(&known));
        let before = self.tracker.decoded_total;
        self.absorb(&res, now, out);
        let gained = self.tracker.decoded_total.saturating_sub(before);
        Some((res.sfs.pop(), gained))
    }

    /// Analyse the next SF of the followed burst, its audio captured up to
    /// `end`: the predicted place and carrier, then the further attempts
    /// (spec section 8, "Following").
    fn follow_sf(&mut self, end: u64, out: &mut Vec<RxEvent>) {
        let t0 = Instant::now();
        let Some(mut f) = self.follow.take() else {
            return;
        };
        let p = f.profile;
        let sfo_ppm = self.sfo_prior().unwrap_or(0.0);
        let period = |sfo_ppm: f64| p.sps as f64 * (1.0 + sfo_ppm * 1e-6);
        let span_from =
            |start: f64| (start - (self.policy.track_reach_s + FOLLOW_LEAD_S) * FS).max(0.0) as u64;
        let span = (span_from(f.start), end);
        let advance_s = end.saturating_sub(self.done_to) as f64 / FS;
        let drift = self.policy.cfo_drift_hz_per_s * (f.start - f.cfo_at).abs() / FS;
        let cfo_hz = f.predicted_cfo(self.cfo_hz.unwrap_or(self.decoder.audio_shift_hz()));
        let drift_hz_per_s = f.drift_hz_per_s;
        let near = SfSearch::Near {
            start: f.start,
            sfo_ppm,
            cfo_hz,
            drift_hz_per_s,
            span_hz: drift,
        };
        let Some((mut found, _)) = self.attempt(p, f.counter, near, span, end, out) else {
            // The audio is gone: the worker is behind by more than the ring.
            let oldest = self
                .ring
                .written()
                .saturating_sub(self.ring.capacity() as u64)
                .max(self.done_to);
            out.push(RxEvent::Backlog {
                dropped_ms: oldest.saturating_sub(self.done_to) as f64 / FS * 1e3,
                at_s: oldest as f64 / FS,
            });
            self.search_from(oldest, oldest);
            return;
        };
        self.follow_stats.sfs += 1;
        // Delayed by a transmission gap: analysed again once it is whole.
        if let Some(sf) = found.as_ref().filter(|s| s.partial && !f.delayed) {
            if sf.start > f.start {
                self.follow_stats.sfs -= 1;
                f.start = sf.start;
                f.delayed = true;
                self.follow = Some(f);
                return;
            }
        }
        found = found.filter(|s| !s.partial);
        let incomplete = |s: &Option<SfResult>| s.as_ref().is_none_or(|s| !s.failed.is_empty());
        if incomplete(&found) && self.policy.retry_max >= 1 {
            let coarse = SfSearch::Coarse {
                start: f.start,
                sfo_ppm,
                cfo_hz,
                drift_hz_per_s,
            };
            if let Some((again, gained)) = self.attempt(p, f.counter, coarse, span, end, out) {
                self.follow_stats.retries[0] += 1;
                self.follow_stats.recovered[0] += gained;
                let again = again.filter(|s| !s.partial);
                if again.is_some() && (found.is_none() || gained > 0) {
                    found = again;
                }
            }
        }

        let Some(sf) = found else {
            self.follow_stats.missed += 1;
            f.missed += 1;
            f.pending = Some(Pending {
                counter: f.counter,
                start: f.start,
                before: f.last,
            });
            f.skip(period(sfo_ppm));
            if f.missed >= self.policy.lost_sfs {
                self.follow_stats.lost += 1;
                self.search_from(f.resume, end);
            } else {
                self.follow = Some(f);
            }
            self.close_follow(t0, advance_s, &[], end, out);
            return;
        };

        // The pending SF, from its neighbours.
        let here = Estimate {
            start: sf.start,
            sfo_ppm: sf.sfo_ppm,
            cfo_hz: sf.cfo_hz,
        };
        let read = sf.ctrl.is_some() || !sf.cws.is_empty() || !sf.skipped.is_empty();
        if let Some(c) = sf.ctrl {
            f.counter = i64::from(c.sf_counter);
        }
        if let Some(q) = f
            .pending
            .take()
            .filter(|q| read && self.policy.retry_max >= 2 && q.counter + 1 == f.counter)
        {
            let e = q.between(p, &here);
            let to = (e.start + f.len_of(q.counter) as f64 * period(e.sfo_ppm)) as u64
                + samples(EARLY_MARGIN_S);
            let exact = SfSearch::Exact {
                start: e.start,
                sfo_ppm: e.sfo_ppm,
                cfo_hz: e.cfo_hz,
            };
            let span = (span_from(e.start), to.min(end));
            if let Some((_, gained)) = self.attempt(p, q.counter, exact, span, end, out) {
                self.follow_stats.retries[1] += 1;
                self.follow_stats.recovered[1] += gained;
            }
        }
        if !sf.failed.is_empty() {
            f.pending = Some(Pending {
                counter: f.counter,
                start: sf.start,
                before: f.last,
            });
        }
        let last = sf
            .ctrl
            .is_some_and(|c| c.has_flag(FLAG_LAST_SF) || c.has_flag(FLAG_EOT));
        if last {
            self.search_from(end_of_burst(&sf), end);
        } else {
            f.advance(&sf, read.then_some(here), period(sfo_ppm));
            self.follow = Some(f);
        }
        self.close_follow(t0, advance_s, std::slice::from_ref(&sf), end, out);
    }

    /// End of the analysis of one followed SF: statistics.
    fn close_follow(
        &mut self,
        t0: Instant,
        advance_s: f64,
        sfs: &[SfResult],
        end: u64,
        out: &mut Vec<RxEvent>,
    ) {
        let elapsed = t0.elapsed().as_secs_f64();
        self.report(elapsed, advance_s.max(EARLY_MARGIN_S), sfs, end, out);
    }

    /// Hand the SFs of one analysis to the tracker and the session store;
    /// `end`: end of the audio analysed.
    fn absorb(&mut self, res: &WindowResult, end: u64, out: &mut Vec<RxEvent>) {
        let at_s = end as f64 / FS;
        self.times.add(&res.diagnostics.times);
        let ing = self.tracker.ingest(&res.sfs, end);
        for p in ing.new_signals {
            out.push(RxEvent::SignalDetected {
                profile: p.name.to_string(),
                at_s,
            });
        }
        for sf in res.sfs.iter().filter(|s| !s.partial) {
            self.sfo.push(sf.sfo_ppm);
            if sf.ctrl.is_some() || !sf.cws.is_empty() {
                self.cfo_hz = Some(sf.cfo_hz);
            }
        }
        for sf in res.sfs.iter().filter(|s| s.scope.is_some()) {
            out.push(RxEvent::Superframe {
                profile: sf.profile.name.to_string(),
                start_s: sf.start / FS,
                sfo_ppm: sf.sfo_ppm,
                // The CFO proper: the known RX audio shift taken out.
                cfo_hz: sf.cfo_hz - self.decoder.audio_shift_hz(),
                snr_db: sf.snr_est_db,
                phase_rms_rad: sf.phase_rms_rad,
                ring_mer_db: sf.ring_mer_db.clone(),
                cw_ok: sf.cws.len() as u32,
                cw_failed: sf.failed.len() as u32,
                at_s,
            });
        }
        let excess = self.sfo.len().saturating_sub(SFO_HISTORY);
        self.sfo.drain(..excess);
        self.tracker.resolve();
        self.deliver(end, out);
        self.store.expire(end, out);
        self.report_lost(end, out);
        self.tracker
            .prune(end.saturating_sub(samples(TRACK_KEEP_S)));
        self.done_to = end;

        if let Some((sf, sc)) = res
            .sfs
            .iter()
            .filter(|s| s.ctrl.is_some() || !s.cws.is_empty())
            .filter_map(|s| s.scope.as_ref().map(|sc| (s, sc)))
            .max_by(|a, b| a.0.start.total_cmp(&b.0.start))
        {
            out.push(RxEvent::Scope {
                profile: sf.profile.name.to_string(),
                cfo_hz: sf.cfo_hz - self.decoder.audio_shift_hz(),
                drift_hz_per_s: sf.drift_hz_per_s,
                symbols: sc.symbols.clone(),
                phase_t: sc.phase_t.clone(),
                phase_obs: sc.phase_obs.clone(),
                phase_smooth: sc.phase_smooth.clone(),
                at_s,
            });
        }
    }

    /// `Stats` of an analysis that took `elapsed` s and advanced the stream
    /// by `advance_s`.
    fn report(
        &mut self,
        elapsed: f64,
        advance_s: f64,
        sfs: &[SfResult],
        end: u64,
        out: &mut Vec<RxEvent>,
    ) {
        let snrs: Vec<f64> = sfs
            .iter()
            .filter(|s| !s.partial && s.snr_est_db.is_finite())
            .map(|s| s.snr_est_db)
            .collect();
        let duty = elapsed / advance_s;
        self.duty = if self.duty == 0.0 {
            duty
        } else {
            DUTY_ALPHA * duty + (1.0 - DUTY_ALPHA) * self.duty
        };
        out.push(RxEvent::Stats {
            cpu_duty: self.duty,
            snr: (!snrs.is_empty()).then(|| snrs.iter().sum::<f64>() / snrs.len() as f64),
            ppm: self.sfo_prior(),
            wall_ms: elapsed * 1e3,
            cw_total: self.tracker.decoded_total,
            hop_s: self.hop_s,
            window_s: self.buf.len() as f64 / FS,
            window_end: end,
            at_s: end as f64 / FS,
        });
    }

    /// `SignalLost` once for every burst whose next SF is overdue.
    fn report_lost(&mut self, now: u64, out: &mut Vec<RxEvent>) {
        let tracks = &self.tracker.tracks;
        self.lost.retain(|&(p, start)| {
            tracks
                .iter()
                .any(|t| t.profile.index == p && t.start == start)
        });
        for o in self.tracker.overdue(now, LOST_MARGIN_S * FS) {
            let key = (o.profile.index, o.start);
            if self.lost.contains(&key) {
                continue;
            }
            self.lost.push(key);
            out.push(RxEvent::SignalLost {
                session: o.tag,
                profile: o.profile.name.to_string(),
                last_end_s: o.end / FS,
                at_s: now as f64 / FS,
            });
        }
    }

    fn sfo_prior(&self) -> Option<f64> {
        if self.sfo.is_empty() {
            return None;
        }
        let mut v = self.sfo.clone();
        v.sort_by(f64::total_cmp);
        Some(v[v.len() / 2])
    }

    /// Hand the new codewords to the session store; burst ends.
    fn deliver(&mut self, now: u64, out: &mut Vec<RxEvent>) {
        let mut ends = Vec::new();
        for t in &mut self.tracker.tracks {
            if let Some(bytes) = t.cws.get(&CwSlot::Meta) {
                if t.delivered.insert(CwSlot::Meta) {
                    if let Some(h) = decode_meta_payload(bytes) {
                        self.store.add_meta(h, now, out);
                    }
                }
            }
            let Some(pl) = t.placement else {
                continue;
            };
            for (slot, bytes) in &t.cws {
                if let CwSlot::Data(j) = *slot {
                    if t.delivered.insert(*slot) {
                        self.store.add_cw(
                            pl.tag,
                            pl.base_esi + j as u32,
                            bytes,
                            t.snr_db,
                            now,
                            out,
                        );
                    }
                }
            }
            if (t.eot || pl.last_sf) && !t.end_reported {
                t.end_reported = true;
                let reason = if t.eot {
                    EndReason::Eot
                } else {
                    EndReason::LastSf
                };
                ends.push((pl.tag, reason));
            }
        }
        for (tag, reason) in ends {
            self.store.burst_end(tag, reason, now, out);
        }
    }
}

/// End (absolute sample) of the burst whose last SF is `sf`, EOT included.
fn end_of_burst(sf: &SfResult) -> u64 {
    let c = sf.ctrl.expect("the end of a burst is read from a CTRL");
    let t = sf.profile.sps as f64 * (1.0 + sf.sfo_ppm * 1e-6);
    (sf.start + symbols_to_end(sf.profile, &c) as f64 * t) as u64
}

/// Keep the calling thread off `core` (best-effort hint, not a correctness
/// requirement). Used to steer the RX decode burst — one core pegged for
/// up to [`StageTimes::total`]'s worth of a hop, per [`crate::RxEngine`]'s
/// doc comment — away from whatever core a time-sensitive capture callback
/// reserved for itself (e.g. `sdr_rtlsdr::rx`'s matching `pin_to_core`), so
/// the burst's length can never delay that callback. No-op if the mask
/// would otherwise go empty (fewer cores than needed) or the platform
/// isn't Linux.
#[cfg(target_os = "linux")]
fn avoid_core(core: usize) {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return;
        }
        let allowed = (0..libc::CPU_SETSIZE as usize)
            .filter(|&i| libc::CPU_ISSET(i, &set))
            .count();
        if allowed <= 1 || !libc::CPU_ISSET(core, &set) {
            return;
        }
        libc::CPU_CLR(core, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}

#[cfg(not(target_os = "linux"))]
fn avoid_core(_core: usize) {}

/// The core [`avoid_core`] steers the decode thread away from — must match
/// the capture thread's reserved core (`sdr_rtlsdr::rx::CAPTURE_CORE`).
const CAPTURE_CORE: usize = 0;

/// Run an [`RxEngine`] on its own thread until stopped; events go to
/// `sink`. Polls the ring every `poll` when no window is ready.
pub fn spawn_rx_worker(
    cfg: RxConfig,
    ring: Arc<AudioRing>,
    sink: Arc<dyn EventSink>,
    poll: Duration,
) -> WorkerHandle {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("v5-rx".into())
        .spawn(move || {
            avoid_core(CAPTURE_CORE);
            let mut engine = RxEngine::new(cfg, ring);
            while !flag.load(Ordering::Relaxed) {
                match engine.step() {
                    Some(events) => events.iter().for_each(|e| e.emit(sink.as_ref())),
                    None => std::thread::sleep(poll),
                }
            }
            engine.finish().iter().for_each(|e| e.emit(sink.as_ref()));
        })
        .expect("spawn RX worker");
    WorkerHandle {
        stop,
        thread: Some(thread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::FM_FAMILY;

    #[test]
    fn every_sf_fits_a_window() {
        let cfg = RxConfig::new(&FM_FAMILY);
        for hop in [HOP_S, 1.5, HOP_MAX_S] {
            assert!(cfg.window_s(hop) - hop >= cfg.l_max_s() + WINDOW_MARGIN_S - 1e-9);
        }
        // ULTRA with META is the longest SF of the spec table.
        assert!((cfg.l_max_s() - 5.44).abs() < 0.01, "{}", cfg.l_max_s());
        assert!((cfg.window_s(HOP_S) - (cfg.l_max_s() + 1.5)).abs() < 1e-9);
    }

    /// The worker drops the oldest audio when behind, and says so.
    #[test]
    fn backlog_is_reported() {
        let cfg = RxConfig {
            profiles: vec![&FM_FAMILY.profiles[7]],
            ..RxConfig::new(&FM_FAMILY)
        };
        let ring = Arc::new(AudioRing::new(cfg.ring_capacity()));
        let mut e = RxEngine::new(cfg.clone(), Arc::clone(&ring));
        ring.push(&vec![0.0; cfg.ring_capacity() + samples(3.0) as usize]);
        let ev = e.step().expect("a window");
        let dropped = ev.iter().find_map(|x| match x {
            RxEvent::Backlog { dropped_ms, .. } => Some(*dropped_ms),
            _ => None,
        });
        assert!((dropped.expect("backlog") - 3000.0).abs() < 1.0);
        assert!(ev.iter().any(|x| matches!(x, RxEvent::Stats { .. })));
    }
}
