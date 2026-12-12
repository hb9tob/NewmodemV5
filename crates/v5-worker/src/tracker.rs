//! Superframe tracker: the superframes seen by successive analysis windows,
//! deduplicated, with their codewords until they are handed to the session
//! store.
//!
//! - Identity. A window result is the same SF as a track when the profile
//!   agrees and the starts differ by less than a quarter symbol (with CTRL
//!   the identity is also (session, sf_counter); the start test covers it).
//! - Grid. The CTRL fixes the grid (META or not) and the ESIs. Without it,
//!   a decoded META slot proves the META grid; codewords decoded on a grid
//!   later proved wrong are dropped (on HIGH a no-META reading of a META SF
//!   still decodes, shifted by two slots).
//! - Grid assist. An SF whose CTRL failed takes its sf_counter from a
//!   neighbouring SF of the same profile with CTRL, up to
//!   [`ASSIST_MAX_SFS`] superframes away: the starts are walked with the
//!   fixed L_SF / L_SF + L_CW_META of the META schedule (spec section 4) at
//!   the neighbour's SFO and must land within half a symbol. The META flag
//!   the schedule gives must agree with the grid the SF was read on.
//!   ESI = neighbour base_esi + (counter difference) N + index.
//! - Hints for the next windows: SF starts predicted one and two SFs after
//!   every SF with CTRL ([`Prior`]), and the codewords already decoded of
//!   every SF whose grid is confirmed ([`KnownSf`]); the burst under way
//!   ([`Tracker::burst`]): profile, CFO and SFO of its latest SF, passed
//!   on to the search of the next one.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use v5_phy::burst::meta_schedule;
use v5_phy::ctrl::{CtrlPayload, FLAG_EOT, FLAG_LAST_SF, FLAG_META};
use v5_phy::rx::acquire::{symbols_to_end, BurstPrior};
use v5_phy::rx::window::{CwKind, CwSlot, ExpectedSf, KnownSf, SfResult};
use v5_phy::Profile;

/// Farthest neighbour (in superframes) the grid assist walks to.
pub const ASSIST_MAX_SFS: i64 = 4;

/// Where an SF sits in its burst.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub tag: u16,
    pub counter: u16,
    pub base_esi: u32,
    pub last_sf: bool,
}

#[derive(Clone, Debug)]
pub struct SfTrack {
    pub profile: &'static Profile,
    /// Absolute sample of the centre of CTRL sync symbol 0.
    pub start: f64,
    pub sfo_ppm: f64,
    /// CFO of the latest decode (Hz).
    pub cfo_hz: f64,
    pub ctrl: Option<CtrlPayload>,
    /// From CTRL or the grid assist.
    pub placement: Option<Placement>,
    /// Confirmed grid (CTRL, decoded META, or the assist's schedule).
    pub grid: Option<bool>,
    /// Grid the codewords of an unconfirmed track were decoded on.
    read_meta: bool,
    pub cws: BTreeMap<CwSlot, Vec<u8>>,
    /// Slots handed to the session store.
    pub delivered: BTreeSet<CwSlot>,
    pub eot: bool,
    /// The burst end this SF signals (EOT, LAST_SF) was reported.
    pub end_reported: bool,
    /// Stream sample of the end of the last window that saw the SF.
    pub last_seen: u64,
    /// Es/N0 estimate of the latest decode (dB).
    pub snr_db: f64,
}

impl SfTrack {
    fn symbol_period(&self) -> f64 {
        self.profile.sps as f64 * (1.0 + self.sfo_ppm * 1e-6)
    }

    /// Length (symbols) of SF `counter` of this profile's bursts.
    fn len_of(&self, counter: i64) -> usize {
        if meta_at(self.profile, counter) {
            self.profile.l_sf_meta()
        } else {
            self.profile.l_sf()
        }
    }
}

/// The META schedule at `counter` (spec section 4).
fn meta_at(p: &Profile, counter: i64) -> bool {
    meta_schedule(p, counter as usize + 1)[counter as usize]
}

fn placement_of(c: &CtrlPayload) -> Placement {
    Placement {
        tag: c.session_id,
        counter: c.sf_counter,
        base_esi: c.base_esi,
        last_sf: c.has_flag(FLAG_LAST_SF),
    }
}

/// A burst whose next SF did not come ([`Tracker::overdue`]).
#[derive(Clone, Copy, Debug)]
pub struct Overdue {
    pub profile: &'static Profile,
    pub tag: u16,
    /// Start (absolute sample) of the last SF decoded.
    pub start: f64,
    /// End (absolute sample) of the last SF decoded.
    pub end: f64,
}

/// What a window brought.
#[derive(Default, Debug)]
pub struct Ingest {
    /// Profiles of SFs that start a new signal.
    pub new_signals: Vec<&'static Profile>,
}

#[derive(Default)]
pub struct Tracker {
    pub tracks: Vec<SfTrack>,
    /// Codeword slots decoded so far (pruned tracks included).
    pub decoded_total: u64,
}

impl Tracker {
    fn find(&self, profile: &Profile, start: f64) -> Option<usize> {
        self.tracks.iter().position(|t| {
            t.profile.index == profile.index && (t.start - start).abs() < t.symbol_period() / 4.0
        })
    }

    /// Merge the complete SFs of one window (absolute starts).
    pub fn ingest(&mut self, sfs: &[SfResult], window_end: u64) -> Ingest {
        let mut ing = Ingest::default();
        for r in sfs.iter().filter(|r| !r.partial) {
            let i = match self.find(r.profile, r.start) {
                Some(i) => i,
                None => {
                    let reach = 3.0 * (r.profile.l_sf_meta() * r.profile.sps) as f64;
                    if !self.tracks.iter().any(|t| {
                        t.profile.index == r.profile.index && (t.start - r.start).abs() < reach
                    }) {
                        ing.new_signals.push(r.profile);
                    }
                    self.tracks.push(SfTrack {
                        profile: r.profile,
                        start: r.start,
                        sfo_ppm: r.sfo_ppm,
                        cfo_hz: r.cfo_hz,
                        ctrl: None,
                        placement: None,
                        grid: None,
                        read_meta: r.has_meta,
                        cws: BTreeMap::new(),
                        delivered: BTreeSet::new(),
                        eot: false,
                        end_reported: false,
                        last_seen: window_end,
                        snr_db: r.snr_est_db,
                    });
                    self.tracks.len() - 1
                }
            };
            let t = &mut self.tracks[i];
            t.last_seen = window_end;
            t.cfo_hz = r.cfo_hz;
            if r.snr_est_db.is_finite() {
                t.snr_db = r.snr_est_db;
            }
            if let Some(c) = r.ctrl {
                if c.has_flag(FLAG_EOT) {
                    t.eot = true;
                }
                t.ctrl = Some(c);
                t.placement = Some(placement_of(&c));
                self.decoded_total -= set_grid(t, c.has_flag(FLAG_META));
            } else if r.cws.iter().any(|cw| cw.kind == CwKind::Meta) {
                self.decoded_total -= set_grid(t, true);
            }
            // Codewords read on another grid than the confirmed one, or than
            // the earlier unconfirmed reads, are not mixed.
            match t.grid {
                Some(g) if g != r.has_meta => continue,
                None if t.read_meta != r.has_meta => {
                    if !r.has_meta && !t.cws.is_empty() {
                        continue;
                    }
                    self.decoded_total -= t.cws.len() as u64;
                    t.cws.clear();
                    t.read_meta = r.has_meta;
                }
                _ => {}
            }
            for cw in &r.cws {
                if let Entry::Vacant(v) = t.cws.entry(cw.kind.slot()) {
                    v.insert(cw.bytes.clone());
                    self.decoded_total += 1;
                }
            }
        }
        ing
    }

    /// Grid assist for every track without placement.
    pub fn resolve(&mut self) {
        for x in 0..self.tracks.len() {
            if self.tracks[x].placement.is_some() || self.tracks[x].eot {
                continue;
            }
            let found = self
                .tracks
                .iter()
                .filter(|n| {
                    n.ctrl.is_some() && !n.eot && n.profile.index == self.tracks[x].profile.index
                })
                .find_map(|n| walk(n, self.tracks[x].start));
            let Some((n_pl, k)) = found else {
                continue;
            };
            let t = &mut self.tracks[x];
            let counter = n_pl.counter as i64 + k;
            let meta = meta_at(t.profile, counter);
            match t.grid {
                Some(g) if g != meta => continue,
                _ => {}
            }
            self.decoded_total -= set_grid(t, meta);
            t.placement = Some(Placement {
                tag: n_pl.tag,
                counter: counter as u16,
                base_esi: (n_pl.base_esi as i64 + k * t.profile.n_cw() as i64) as u32,
                last_sf: false,
            });
        }
    }

    /// Predicted starts of the next two SFs after every SF with CTRL that
    /// no track holds yet, up to the end of the burst once it is known.
    pub fn expected(&self) -> Vec<ExpectedSf> {
        let mut out = Vec::new();
        for t in self.tracks.iter().filter(|t| t.ctrl.is_some() && !t.eot) {
            let pl = t.placement.expect("placement with CTRL");
            if pl.last_sf {
                continue;
            }
            let mut pos = t.start;
            for k in 0..2 {
                pos += t.len_of(pl.counter as i64 + k) as f64 * t.symbol_period();
                let over = self.tracks.iter().any(|e| {
                    let end = e.placement.filter(|p| p.last_sf || e.eot);
                    e.profile.index == t.profile.index
                        && end.is_some_and(|p| p.tag == pl.tag)
                        && e.start > t.start
                        && pos > e.start
                });
                if !over && self.find(t.profile, pos).is_none() {
                    out.push(ExpectedSf {
                        profile_index: t.profile.index,
                        start: pos,
                    });
                }
            }
        }
        out
    }

    /// The latest burst, from the latest SF placed in one: its profile,
    /// clock and carrier, and the predicted start of its next SF, or its
    /// end when that SF signals it.
    pub fn burst(&self) -> Option<BurstPrior> {
        let (t, pl) = self
            .tracks
            .iter()
            .filter_map(|t| Some((t, t.placement?)))
            .max_by(|a, b| a.0.start.total_cmp(&b.0.start))?;
        let end = t.ctrl.filter(|_| pl.last_sf || t.eot);
        let symbols = match end {
            Some(c) => symbols_to_end(t.profile, &c),
            None => t.len_of(pl.counter as i64),
        };
        Some(BurstPrior {
            profile_index: t.profile.index,
            next: t.start + symbols as f64 * t.symbol_period(),
            ended: end.is_some(),
            sfo_ppm: t.sfo_ppm,
            cfo_hz: t.cfo_hz,
        })
    }

    /// Decoded codewords of the tracks with a confirmed grid.
    pub fn known(&self) -> Vec<KnownSf> {
        self.tracks
            .iter()
            .filter_map(|t| {
                Some(KnownSf {
                    profile_index: t.profile.index,
                    start: t.start,
                    has_meta: t.grid?,
                    cws: t.cws.iter().map(|(s, b)| (*s, b.clone())).collect(),
                })
            })
            .collect()
    }

    /// Bursts under way whose next SF should have been decoded by `now`
    /// (stream sample) and was not: for each (profile, tag), the latest SF
    /// with a placement, when it is neither LAST_SF nor EOT and the SF
    /// after it ended more than `margin` samples before `now`.
    pub fn overdue(&self, now: u64, margin: f64) -> Vec<Overdue> {
        let mut latest: Vec<&SfTrack> = Vec::new();
        for t in &self.tracks {
            let Some(pl) = t.placement else {
                continue;
            };
            match latest.iter_mut().find(|l| {
                l.profile.index == t.profile.index && l.placement.is_some_and(|p| p.tag == pl.tag)
            }) {
                Some(l) if l.start < t.start => *l = t,
                Some(_) => {}
                None => latest.push(t),
            }
        }
        latest
            .into_iter()
            .filter_map(|t| {
                let pl = t.placement?;
                if pl.last_sf || t.eot {
                    return None;
                }
                let c = pl.counter as i64;
                let end = t.start + t.len_of(c) as f64 * t.symbol_period();
                let next_end = end + t.len_of(c + 1) as f64 * t.symbol_period();
                (now as f64 > next_end + margin).then_some(Overdue {
                    profile: t.profile,
                    tag: pl.tag,
                    start: t.start,
                    end,
                })
            })
            .collect()
    }

    /// Drop tracks not seen since `before` (stream sample).
    pub fn prune(&mut self, before: u64) {
        self.tracks.retain(|t| t.last_seen >= before);
    }
}

/// Confirm the grid of `t`; returns the codewords dropped (read on the
/// other grid).
fn set_grid(t: &mut SfTrack, meta: bool) -> u64 {
    let mut dropped = 0;
    if t.grid.is_none() && t.read_meta != meta {
        dropped = t.cws.len() as u64;
        t.cws.clear();
        t.read_meta = meta;
    }
    t.grid = Some(meta);
    dropped
}

/// Counter offset `k` (|k| <= ASSIST_MAX_SFS, k != 0) of an SF starting at
/// `start` from neighbour `n`, walking the fixed SF lengths.
fn walk(n: &SfTrack, start: f64) -> Option<(Placement, i64)> {
    let pl = n.placement?;
    let t = n.symbol_period();
    let c = pl.counter as i64;
    let (mut fwd, mut back) = (n.start, n.start);
    for k in 1..=ASSIST_MAX_SFS {
        if !pl.last_sf {
            fwd += n.len_of(c + k - 1) as f64 * t;
            if (fwd - start).abs() < t / 2.0 {
                return Some((pl, k));
            }
        }
        if c - k >= 0 {
            back -= n.len_of(c - k) as f64 * t;
            if (back - start).abs() < t / 2.0 {
                return Some((pl, -k));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::profile::CTRL_SYMS;
    use v5_phy::rx::window::{DecodedCw, LlrStats};
    use v5_phy::FM_FAMILY;

    fn sf(
        p: &'static Profile,
        start: f64,
        ctrl: Option<CtrlPayload>,
        meta: bool,
        n: u16,
    ) -> SfResult {
        let mut cws = Vec::new();
        if meta {
            cws.push(DecodedCw {
                kind: CwKind::Meta,
                bytes: vec![0xAA],
                llr_stats: LlrStats::default(),
            });
        }
        for j in 0..n {
            cws.push(DecodedCw {
                kind: CwKind::Data {
                    index: j,
                    esi: ctrl.map(|c| c.base_esi + j as u32),
                },
                bytes: vec![j as u8],
                llr_stats: LlrStats::default(),
            });
        }
        SfResult {
            profile: p,
            start,
            sfo_ppm: 0.0,
            cfo_hz: 0.0,
            partial: false,
            ctrl,
            has_meta: meta,
            cws,
            failed: Vec::new(),
            skipped: Vec::new(),
            snr_est_db: 20.0,
            evm_db: -20.0,
            phase_rms_rad: 0.0,
            ring_mer_db: Vec::new(),
            scope: None,
        }
    }

    fn ctrl(p: &Profile, counter: u16, meta: bool) -> CtrlPayload {
        CtrlPayload {
            profile_index: p.index,
            flags: if meta { FLAG_META } else { 0 },
            session_id: 0x4242,
            base_esi: 100 + counter as u32 * p.n_cw() as u32,
            sf_counter: counter,
        }
    }

    /// Starts of SFs 0..n of a burst (SF 0 at 1000).
    fn starts(p: &Profile, n: usize) -> Vec<f64> {
        let m = meta_schedule(p, n);
        let mut s = vec![1000.0];
        for i in 1..n {
            let l = if m[i - 1] { p.l_sf_meta() } else { p.l_sf() };
            s.push(s[i - 1] + (l * p.sps) as f64);
        }
        s
    }

    #[test]
    fn duplicates_merge_and_signal_once() {
        let p = &FM_FAMILY.profiles[3];
        let s = starts(p, 2);
        let mut tr = Tracker::default();
        let a = tr.ingest(&[sf(p, s[0], Some(ctrl(p, 0, true)), true, 3)], 10);
        assert_eq!(a.new_signals.len(), 1);
        let b = tr.ingest(
            &[
                sf(p, s[0] + 1.5, Some(ctrl(p, 0, true)), true, 5),
                sf(p, s[1], Some(ctrl(p, 1, false)), false, 2),
            ],
            20,
        );
        assert!(b.new_signals.is_empty());
        assert_eq!(tr.tracks.len(), 2);
        assert_eq!(tr.tracks[0].cws.len(), 6);
    }

    #[test]
    fn grid_assist_gives_counter_and_esi() {
        let p = &FM_FAMILY.profiles[3];
        let s = starts(p, 6);
        let mut tr = Tracker::default();
        // SF 2 and 5 without CTRL, SF 3 with CTRL.
        tr.ingest(
            &[
                sf(p, s[2] + 3.0, None, false, 4),
                sf(p, s[3], Some(ctrl(p, 3, false)), false, 1),
                sf(p, s[5] - 2.0, None, meta_schedule(p, 6)[5], 1),
            ],
            0,
        );
        tr.resolve();
        let pl = tr.tracks[0].placement.expect("assisted");
        assert_eq!((pl.counter, pl.base_esi), (2, 100 + 2 * p.n_cw() as u32));
        assert_eq!(tr.tracks[0].grid, Some(false));
        assert_eq!(tr.tracks[2].placement.map(|p| p.counter), Some(5));
        assert!(tr.known().len() == 3);
    }

    /// SF 0 carries META: read without CTRL on the no-META grid, its
    /// codewords are dropped once the assist confirms the META grid.
    #[test]
    fn wrong_grid_codewords_are_dropped() {
        let p = &FM_FAMILY.profiles[3];
        let s = starts(p, 2);
        let mut tr = Tracker::default();
        tr.ingest(
            &[
                sf(p, s[0], None, false, 4),
                sf(p, s[1], Some(ctrl(p, 1, false)), false, 1),
            ],
            0,
        );
        tr.resolve();
        let t = &tr.tracks[0];
        assert_eq!(t.placement.map(|p| p.counter), Some(0));
        assert_eq!(t.grid, Some(true));
        assert!(t.cws.is_empty());
    }

    #[test]
    fn expected_starts_follow_the_schedule() {
        let p = &FM_FAMILY.profiles[7];
        let s = starts(p, 3);
        let mut tr = Tracker::default();
        tr.ingest(&[sf(p, s[0], Some(ctrl(p, 0, true)), true, 1)], 0);
        let e = tr.expected();
        assert_eq!(e.len(), 2);
        assert!((e[0].start - s[1]).abs() < 1e-6 && (e[1].start - s[2]).abs() < 1e-6);
        tr.ingest(&[sf(p, s[1], Some(ctrl(p, 1, false)), false, 1)], 0);
        assert!(tr.expected().iter().all(|x| (x.start - s[1]).abs() > 1.0));
    }

    /// Nothing is expected after the SF that signals the end of its burst;
    /// a later burst of the same session is predicted again.
    #[test]
    fn nothing_is_expected_after_the_last_superframe() {
        let p = &FM_FAMILY.profiles[7];
        let s = starts(p, 3);
        let mut last = ctrl(p, 2, false);
        last.flags |= FLAG_LAST_SF;
        let mut tr = Tracker::default();
        tr.ingest(&[sf(p, s[1], Some(ctrl(p, 1, false)), false, 1)], 0);
        assert_eq!(tr.expected().len(), 2);
        tr.ingest(&[sf(p, s[2], Some(last), false, 1)], 0);
        assert_eq!(tr.expected(), []);
        let again = s[2] + 3.0 * (p.l_sf() * p.sps) as f64;
        tr.ingest(&[sf(p, again, Some(ctrl(p, 0, true)), true, 1)], 0);
        assert_eq!(tr.expected().len(), 2);
    }

    /// The mode and the CFO go from one SF to the next; a burst that ends
    /// gives its end, the next burst brings its own mode.
    #[test]
    fn burst_prior_follows_the_latest_superframe() {
        let (p, q) = (&FM_FAMILY.profiles[7], &FM_FAMILY.profiles[3]);
        let s = starts(p, 3);
        let mut tr = Tracker::default();
        assert_eq!(tr.burst(), None);
        let at = |k: usize, flag: u8, cfo_hz: f64| {
            let mut c = ctrl(p, k as u16, k == 0);
            c.flags |= flag;
            SfResult {
                cfo_hz,
                sfo_ppm: 0.0,
                ..sf(p, s[k], Some(c), k == 0, 1)
            }
        };
        tr.ingest(&[at(0, 0, 12.0)], 0);
        let b = tr.burst().expect("burst under way");
        assert_eq!((b.profile_index, b.cfo_hz), (p.index, 12.0));
        assert!((b.next - s[1]).abs() < 1e-6);
        tr.ingest(&[at(1, 0, 13.0)], 0);
        let b = tr.burst().expect("burst under way");
        assert_eq!(b.cfo_hz, 13.0);
        assert!((b.next - s[2]).abs() < 1e-6);
        tr.ingest(&[at(2, FLAG_LAST_SF, 13.0)], 0);
        let b = tr.burst().expect("burst just ended");
        assert!(b.ended);
        let end = s[2] + ((p.l_sf() + 2 * CTRL_SYMS) * p.sps) as f64;
        assert!((b.next - end).abs() < 1e-6);
        let t = s[2] + 2.0 * (p.l_sf() * p.sps) as f64;
        tr.ingest(&[sf(q, t, Some(ctrl(q, 0, true)), true, 1)], 0);
        assert_eq!(tr.burst().map(|b| b.profile_index), Some(q.index));
    }
}
