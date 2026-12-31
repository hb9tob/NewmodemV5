//! What a receiver asks of the sender (`docs/V5_CONNECTED_SPEC.md` section
//! 8): the profile and the level change, from the probe and then from every
//! burst.
//!
//! The probe gives, per level and symbol rate, the noise-to-signal ratio of
//! an equalised receiver. It is the sum of two parts: the noise of the path,
//! which goes down as the level goes up, and the distortion of the
//! transmitter, which goes up. A burst measured later tells how much the
//! noise of the path has moved; the best level and profile follow.

use v5_dsp::profile_types::ConstellationType;
use v5_dsp::types::AUDIO_RATE;
use v5_phy::connected::transfer_profiles;
use v5_phy::probe::PROBE_LEVELS_DB;
use v5_phy::rx::probe::SegmentMer;
use v5_phy::{Profile, ShortKind};

use crate::frame::{MaxRate, PROFILE_SLICES};

/// MER (dB) that decodes 99 % of the codewords, LDPC 3/4. Provisional: from
/// `results/connected/2026-12-17`, to be measured again on the new channel
/// simulator.
fn threshold_db(c: ConstellationType) -> f64 {
    match c {
        ConstellationType::Qpsk => 7.0,
        ConstellationType::Psk8 => 10.0,
        ConstellationType::Apsk16 => 11.5,
        ConstellationType::Apsk32 => 14.5,
        ConstellationType::Apsk64 => 17.0,
        ConstellationType::Apsk128 | ConstellationType::Apsk256 => f64::INFINITY,
    }
}

/// Margin over the threshold for a profile to be asked for (dB,
/// provisional).
const MARGIN_DB: f64 = 1.0;
/// Margin over the threshold from which 5 % of repair is enough (dB).
const GOOD_MARGIN_DB: f64 = 2.0;
/// Margin of the fastest profile from which a weak probe is not done again
/// at a higher level (dB, provisional): it survives a fade of 3 dB.
const ENOUGH_MARGIN_DB: f64 = 4.0;
/// Margin of the fastest profile beyond which a better MER is worth nothing
/// (dB, provisional): no change of level is asked for it.
const COMFORT_MARGIN_DB: f64 = 8.0;
/// Largest rise of the level within a probe (dB).
const LEVEL_RISE_MAX_DB: f64 = 3.0;
/// Most the level is lowered at once after a failed burst (dB).
const LEVEL_FALL_MAX_DB: f64 = 3.0;
/// Gain of MER worth a change of level (dB).
const LEVEL_GAIN_MIN_DB: f64 = 1.0;
/// Asked beyond the lowest segment of a probe that is too loud everywhere, or
/// the highest one of a probe that is too weak everywhere (dB): the next
/// probe goes on where this one ended.
const PROBE_STEP_DB: f64 = 3.0;
/// MER (dB) from which a probe is good enough: the fastest profile runs with
/// a good margin.
const PROBE_GOOD_DB: f64 = 19.0;
/// Gain of MER over the last step of a probe, 3 dB, that shows a path limited
/// by noise there (dB, provisional). Distortion, or full scale, gives less.
const PROBE_RISING_DB: f64 = 2.0;
/// Least share of a measured noise-to-signal ratio put down to the path.
const PATH_SHARE_MIN: f64 = 0.1;

const SAMPLE_RATE: f64 = AUDIO_RATE as f64;

/// Most a burst that failed may lower the MER expected (dB): the MER of a
/// signal that went away for a moment says nothing of the path.
const FAILED_DROP_MAX_DB: f64 = 3.0;

/// Fewest codewords lost for a burst to be judged on its throughput.
const LOST_MIN: usize = 3;
/// Rise of the MER that makes a profile that failed worth another try (dB,
/// provisional).
const RETRY_GAIN_DB: f64 = 2.0;
/// Or this much received without a failure (provisional), doubled at each new
/// failure, [`RETRY_DOUBLED_MAX`] times at most.
const RETRY_AFTER: u32 = 4 * BURST_WEIGHT;
const RETRY_DOUBLED_MAX: u32 = 3;
/// What a burst counts for, in short frames.
const BURST_WEIGHT: u32 = 8;

/// How an object travels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Carrier {
    /// Slices in L frames.
    Slices,
    /// A superframe burst in this profile.
    Burst(&'static Profile),
}

impl Carrier {
    pub fn name(self) -> &'static str {
        match self {
            Carrier::Slices => "slices",
            Carrier::Burst(p) => p.name,
        }
    }

    /// Byte of the REPORT.
    pub fn code(self) -> u8 {
        match self {
            Carrier::Slices => PROFILE_SLICES,
            Carrier::Burst(p) => p.index,
        }
    }

    /// `None` for a byte that is no transfer profile.
    pub fn from_code(code: u8) -> Option<Self> {
        if code == PROFILE_SLICES {
            return Some(Carrier::Slices);
        }
        transfer_profiles()
            .find(|p| p.index == code)
            .map(Carrier::Burst)
    }

    /// Share of repair packets for a receiver that reported `mer_db`.
    pub fn repair_share(self, mer_db: Option<f32>) -> f64 {
        let good = match (self, mer_db) {
            (Carrier::Burst(p), Some(m)) => {
                m as f64 >= threshold_db(p.constellation) + GOOD_MARGIN_DB
            }
            _ => false,
        };
        if good {
            0.05
        } else {
            0.10
        }
    }
}

fn sps_of(rate: MaxRate) -> usize {
    match rate {
        MaxRate::Bd2000 => 24,
        MaxRate::Bd2400 => 20,
        MaxRate::Bd2667 => 18,
    }
}

/// `p` is slower than `q`, and not more demanding.
fn below(p: &Profile, q: &Profile) -> bool {
    p.net_bit_rate() < q.net_bit_rate()
        && threshold_db(p.constellation) <= threshold_db(q.constellation)
}

fn ratio(db: f64) -> f64 {
    10f64.powf(db / 10.0)
}

/// Noise-to-signal ratio of one symbol rate, at each level.
#[derive(Clone, Debug)]
struct Band {
    sps: usize,
    /// Part due to the path at the present level 0 dB of the probe.
    path: f64,
    /// Part due to the transmitter, per level.
    distortion: Vec<f64>,
}

impl Band {
    fn mer_db(&self, i: usize, level_db: f64) -> f64 {
        -10.0 * (self.path / ratio(level_db) + self.distortion[i]).log10()
    }
}

/// A profile that did not do, and what came since.
#[derive(Clone, Copy, Debug)]
struct Failed {
    profile: &'static Profile,
    /// MER expected in its band just after the failure.
    mer_db: f64,
    /// Received since without a failure, in short frames.
    received: u32,
}

/// What one receiver knows of the signal of its peer.
#[derive(Clone, Debug)]
pub struct Adapt {
    /// Transfer profiles both stations can use, fastest first.
    ladder: Vec<&'static Profile>,
    /// Levels of the probe, relative to the peer's level at that time (dB).
    levels: Vec<f64>,
    bands: Vec<Band>,
    /// Index in `levels` of the peer's present level.
    present: usize,
    /// Only slower profiles, no more demanding, are asked for.
    failed: Option<Failed>,
    /// Failures since the path was last seen to get better.
    failures: u32,
    /// What was received since the last probe, if anything: it went well.
    /// What it says of other levels is only an estimate.
    last_ok: Option<bool>,
    /// How far the MER of the last burst was from the one kept of it (dB).
    apart_db: f64,
    /// Lowered after a failed burst: level before, MER there in each band.
    lowered: Option<(usize, Vec<f64>)>,
    /// That was no better: the level to go back to.
    back: Option<usize>,
    /// Nor is a lower level tried again before a probe.
    lowering_failed: bool,
    /// The last probe is distorted down to its lowest segment.
    too_loud: bool,
    /// The last probe is too weak up to its highest segment.
    too_weak: bool,
}

/// What to ask of the peer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    pub carrier: Carrier,
    pub level_db: f32,
    /// MER expected in the band of `carrier`, once the level is changed.
    pub mer_db: Option<f32>,
}

impl Adapt {
    /// Before any measurement: slices. `max_rate` is the lower limit of the
    /// two stations.
    pub fn new(max_rate: MaxRate) -> Self {
        let mut ladder: Vec<&'static Profile> = transfer_profiles()
            .filter(|p| p.sps >= sps_of(max_rate))
            .collect();
        ladder.sort_by(|a, b| b.net_bit_rate().total_cmp(&a.net_bit_rate()));
        Self {
            ladder,
            levels: vec![0.0],
            bands: Vec::new(),
            present: 0,
            failed: None,
            failures: 0,
            last_ok: None,
            apart_db: 0.0,
            lowered: None,
            back: None,
            lowering_failed: false,
            too_loud: false,
            too_weak: false,
        }
    }

    /// The probe of the peer was measured. Nothing changes if no segment
    /// was.
    pub fn probe(&mut self, segments: &[SegmentMer]) {
        let Some(first) = segments.first() else {
            return;
        };
        let Some(present) = segments.iter().position(|s| s.level_db == 0.0) else {
            return;
        };
        self.levels = segments.iter().map(|s| s.level_db as f64).collect();
        self.present = present;
        self.last_ok = None;
        self.lowered = None;
        self.back = None;
        self.lowering_failed = false;
        self.bands = (0..first.bands.len())
            .map(|b| {
                let nsr: Vec<f64> = segments.iter().map(|s| ratio(-s.bands[b].mer_db)).collect();
                let at_0_db = nsr.iter().zip(&self.levels).map(|(n, l)| n * ratio(*l));
                let path = at_0_db.fold(f64::INFINITY, f64::min);
                Band {
                    sps: first.bands[b].sps,
                    path,
                    distortion: nsr
                        .iter()
                        .zip(&self.levels)
                        .map(|(n, l)| n - path / ratio(*l))
                        .collect(),
                }
            })
            .collect();
        // Noise would make the lowest segment the worst one by far.
        let lowest = self.mean_mer_db(0);
        let best = (0..self.levels.len())
            .map(|i| self.mean_mer_db(i))
            .fold(f64::NEG_INFINITY, f64::max);
        self.too_loud = self.levels[0] == PROBE_LEVELS_DB[0] as f64
            && lowest < PROBE_GOOD_DB
            && lowest > best - LEVEL_GAIN_MIN_DB;
        let top = self.levels.len() - 1;
        self.too_weak = !self.too_loud
            && top > 0
            && !self.enough(top)
            && self.mean_mer_db(top) - self.mean_mer_db(top - 1) >= PROBE_RISING_DB;
    }

    /// A short frame was received at `mer_db`. It only counts as long as no
    /// burst can: without a probe, or when slices are wanted.
    pub fn short(&mut self, mer_db: f64) {
        let rs = ShortKind::S.waveform().symbol_rate();
        if self.bands.is_empty() {
            // It says nothing of the wider bands: the slowest rate only.
            let sps = sps_of(MaxRate::Bd2000);
            self.bands = vec![Band {
                sps,
                // Same power over more symbols.
                path: ratio(-mer_db) * SAMPLE_RATE / sps as f64 / rs,
                distortion: vec![0.0; self.levels.len()],
            }];
        } else if self.wanted().carrier == Carrier::Slices {
            let b = &self.bands[self.slowest()];
            let same_power = mer_db - 10.0 * (SAMPLE_RATE / b.sps as f64 / rs).log10();
            self.measured(self.slowest(), same_power);
            self.last_ok = Some(true);
            self.passed(1);
        }
    }

    /// A burst in `profile` was received: MER if a superframe was
    /// demodulated, codewords decoded out of those sent.
    pub fn burst(
        &mut self,
        profile: &'static Profile,
        mer_db: Option<f64>,
        decoded: usize,
        sent: usize,
    ) {
        let lost = sent.saturating_sub(decoded);
        let most_lost = 2 * decoded < sent;
        if let (Some(m), Some(b)) = (mer_db, self.band(profile)) {
            let least = self.mer_db(b, self.present) - FAILED_DROP_MAX_DB;
            self.measured(b, if most_lost { m.max(least) } else { m });
            self.apart_db = m - self.mer_db(b, self.present);
        }
        if let Some((level, before)) = self.lowered.take() {
            let now = mer_db.zip(self.band(profile));
            if now.is_none_or(|(m, b)| m <= before[b]) {
                self.back = Some(level);
                self.lowering_failed = true;
            }
        }
        // Or the next profile down would have carried more in the same time.
        let slower = self
            .ladder
            .iter()
            .filter(|p| below(p, profile) && self.has_margin(p, self.present, MARGIN_DB))
            .map(|p| p.net_bit_rate())
            .fold(0.0, f64::max);
        let carried = profile.net_bit_rate() * decoded as f64 / sent.max(1) as f64;
        let failed = most_lost || lost >= LOST_MIN && carried < slower;
        self.last_ok = Some(!failed);
        if failed {
            self.failures += 1;
            self.fail(profile);
        } else {
            self.passed(BURST_WEIGHT);
        }
    }

    fn fail(&mut self, profile: &'static Profile) {
        let band = self.band(profile);
        self.failed = Some(Failed {
            profile,
            mer_db: band.map_or(f64::INFINITY, |b| self.mer_db(b, self.present)),
            received: 0,
        });
    }

    /// Something was received well: after a failure, are faster profiles
    /// worth another try?
    fn passed(&mut self, weight: u32) {
        let Some(f) = &mut self.failed else { return };
        f.received += weight;
        let f = *f;
        let doubled = (self.failures - 1).min(RETRY_DOUBLED_MAX);
        let band = self.band(f.profile);
        if band.is_some_and(|b| self.mer_db(b, self.present) >= f.mer_db + RETRY_GAIN_DB) {
            self.failed = None;
            self.failures = 0;
        } else if f.received >= RETRY_AFTER << doubled {
            self.one_faster();
        }
    }

    /// Lifts the limit left by a failure just enough for another profile to
    /// be asked for.
    fn one_faster(&mut self) {
        let before = self.wanted().carrier;
        while let Some(f) = self.failed.filter(|_| self.wanted().carrier == before) {
            let i = self.ladder.iter().position(|p| *p == f.profile);
            match i.and_then(|i| i.checked_sub(1)) {
                Some(faster) => self.fail(self.ladder[faster]),
                None => self.failed = None,
            }
        }
    }

    /// The peer changed its level by `change_db`, as asked.
    pub fn level_changed(&mut self, change_db: f32) {
        self.too_loud = false;
        self.too_weak = false;
        self.back = None;
        self.lowered = (change_db < 0.0 && self.last_ok == Some(false)).then(|| {
            let mer = |b| self.mer_db(b, self.present) + self.apart_db;
            (self.present, (0..self.bands.len()).map(mer).collect())
        });
        let now = self.levels[self.present] + change_db as f64;
        self.present = (0..self.levels.len())
            .min_by(|&a, &b| {
                (self.levels[a] - now)
                    .abs()
                    .total_cmp(&(self.levels[b] - now).abs())
            })
            .expect("a level");
    }

    pub fn wanted(&self) -> Wanted {
        let (i, beyond) = if self.too_loud {
            (0, -PROBE_STEP_DB)
        } else if self.too_weak {
            (self.levels.len() - 1, PROBE_STEP_DB)
        } else {
            (self.best_level(), 0.0)
        };
        let carrier = self.carrier_at(i);
        let mer = match carrier {
            Carrier::Burst(p) => self.band(p).map(|b| self.mer_db(b, i)),
            Carrier::Slices => (!self.bands.is_empty()).then(|| self.mer_db(self.slowest(), i)),
        };
        Wanted {
            carrier,
            level_db: (self.levels[i] - self.levels[self.present] + beyond) as f32,
            mer_db: mer.map(|m| m as f32),
        }
    }

    fn band(&self, p: &Profile) -> Option<usize> {
        self.bands.iter().position(|b| b.sps == p.sps)
    }

    fn slowest(&self) -> usize {
        (0..self.bands.len())
            .max_by_key(|&b| self.bands[b].sps)
            .expect("a band")
    }

    fn mer_db(&self, band: usize, level: usize) -> f64 {
        self.bands[band].mer_db(level, self.levels[level])
    }

    /// Mean over the usable symbol rates.
    fn mean_mer_db(&self, level: usize) -> f64 {
        let usable: Vec<f64> = (0..self.bands.len())
            .filter(|&b| self.ladder.iter().any(|p| p.sps == self.bands[b].sps))
            .map(|b| self.mer_db(b, level))
            .collect();
        usable.iter().sum::<f64>() / usable.len() as f64
    }

    /// The MER at `level` is over the threshold of `p` by `margin_db`.
    fn has_margin(&self, p: &Profile, level: usize, margin_db: f64) -> bool {
        self.band(p)
            .is_some_and(|b| self.mer_db(b, level) >= threshold_db(p.constellation) + margin_db)
    }

    /// The fastest profile has all the margin it needs at `level`.
    fn enough(&self, level: usize) -> bool {
        self.has_margin(self.ladder[0], level, ENOUGH_MARGIN_DB)
    }

    /// What a level is worth: its MER, up to a comfortable one.
    fn worth_db(&self, level: usize) -> f64 {
        let comfort = threshold_db(self.ladder[0].constellation) + COMFORT_MARGIN_DB;
        self.mean_mer_db(level).min(comfort)
    }

    /// Present level, unless another one within reach is clearly better; the
    /// nearest of those that are as good. Only a probe lowers it by more than
    /// a step, and nothing received well does.
    fn best_level(&self) -> usize {
        if self.bands.is_empty() {
            return self.present;
        }
        if let Some(level) = self.back {
            return level;
        }
        let fall = match self.last_ok {
            None => f64::INFINITY,
            Some(false) if !self.lowering_failed => LEVEL_FALL_MAX_DB,
            Some(_) => 0.0,
        };
        let limit = self.levels[self.present] + LEVEL_RISE_MAX_DB + 1e-6;
        let floor = self.levels[self.present] - fall - 1e-6;
        let reach: Vec<usize> = (0..self.levels.len())
            .filter(|&i| (floor..=limit).contains(&self.levels[i]))
            .collect();
        let best = reach
            .iter()
            .map(|&i| self.worth_db(i))
            .fold(f64::NEG_INFINITY, f64::max);
        if self.worth_db(self.present) > best - LEVEL_GAIN_MIN_DB {
            return self.present;
        }
        reach
            .into_iter()
            .filter(|&i| self.worth_db(i) > best - LEVEL_GAIN_MIN_DB / 2.0)
            .min_by_key(|&i| i.abs_diff(self.present))
            .expect("the best level is within reach")
    }

    fn carrier_at(&self, level: usize) -> Carrier {
        self.ladder
            .iter()
            .copied()
            .filter(|p| self.failed.is_none_or(|f| below(p, f.profile)))
            .find(|p| self.has_margin(p, level, MARGIN_DB))
            .map_or(Carrier::Slices, Carrier::Burst)
    }

    /// `mer_db` was measured in `band` at the present level: the noise of
    /// the path moved, by the same factor at every symbol rate.
    fn measured(&mut self, band: usize, mer_db: f64) {
        let nsr = ratio(-mer_db);
        let b = &self.bands[band];
        let path = (nsr - b.distortion[self.present]).max(PATH_SHARE_MIN * nsr)
            * ratio(self.levels[self.present]);
        let factor = path / b.path;
        for b in &mut self.bands {
            b.path *= factor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v5_phy::rx::probe::BandMer;
    use v5_phy::FM_FAMILY;

    /// Probe through a path of `mer_db` at 0 dB and 2000 Bd, clipping from
    /// `clip_db` on.
    fn probe(mer_db: f64, clip_db: f64) -> Vec<SegmentMer> {
        [-9.0f32, -6.0, -3.0, 0.0, 3.0]
            .map(|level_db| {
                let l = level_db as f64;
                let clip = ratio(-20.0 + 3.0 * (l - clip_db));
                let bands = [(24, 0.0), (20, 0.8), (18, 1.3)]
                    .map(|(sps, loss)| BandMer {
                        sps,
                        mer_db: -10.0 * (ratio(loss - mer_db - l) + clip).log10(),
                    })
                    .to_vec();
                SegmentMer { level_db, bands }
            })
            .to_vec()
    }

    fn after(mer_db: f64, clip_db: f64, max: MaxRate) -> Adapt {
        let mut a = Adapt::new(max);
        a.probe(&probe(mer_db, clip_db));
        a
    }

    fn name(c: Carrier) -> &'static str {
        c.name()
    }

    #[test]
    fn codes_round_trip() {
        assert_eq!(transfer_profiles().count(), 13);
        for p in transfer_profiles() {
            assert_eq!(Carrier::from_code(p.index), Some(Carrier::Burst(p)));
            assert!(threshold_db(p.constellation).is_finite());
        }
        assert_eq!(Carrier::from_code(0xF1), Some(Carrier::Slices));
        assert_eq!(Carrier::from_code(FM_FAMILY.profiles[0].index), None);
        assert_eq!(Carrier::from_code(0xFF), None);
    }

    #[test]
    fn slices_until_something_was_measured() {
        let mut a = Adapt::new(MaxRate::Bd2667);
        assert_eq!(a.wanted().carrier, Carrier::Slices);
        assert_eq!(a.wanted().mer_db, None);
        a.probe(&[]);
        assert_eq!(a.wanted().carrier, Carrier::Slices);
        // Without a probe, the short frames give a first idea.
        a.short(20.0);
        assert_eq!(name(a.wanted().carrier), "HIGH++");
    }

    #[test]
    fn the_profile_follows_the_mer() {
        // Clean transmitter: no higher level if there is margin enough, a new
        // probe if there would not be at the highest one.
        for (mer, max, want, level_db) in [
            (30.0, MaxRate::Bd2667, "INSANE++", 0.0),
            (30.0, MaxRate::Bd2400, "TURBO++", 0.0),
            (30.0, MaxRate::Bd2000, "HIGH++", 0.0),
            (20.0, MaxRate::Bd2667, "INSANE++", 3.0),
            (14.0, MaxRate::Bd2667, "INSANE+", 6.0),
            (13.5, MaxRate::Bd2667, "TURBO+", 6.0),
            (5.4, MaxRate::Bd2667, "HIGH4", 6.0),
            (0.0, MaxRate::Bd2667, "slices", 6.0),
        ] {
            let w = after(mer, 30.0, max).wanted();
            assert_eq!(name(w.carrier), want, "{mer} dB");
            assert_eq!(w.level_db, level_db, "{mer} dB");
        }
    }

    #[test]
    fn a_saturated_transmitter_is_turned_down() {
        let w = after(30.0, -6.0, MaxRate::Bd2667).wanted();
        assert!(w.level_db <= -6.0, "{w:?}");
        // On a noisy path the same transmitter stays higher.
        let w = after(14.0, -3.0, MaxRate::Bd2667).wanted();
        assert!((-3.0..=0.0).contains(&w.level_db), "{w:?}");
    }

    #[test]
    fn too_loud_at_every_level_goes_below_the_probe() {
        // Clipping from the lowest segment on, or as hard everywhere.
        let flat = |mer_db| {
            let mut p = probe(40.0, 0.0);
            p.iter_mut()
                .flat_map(|s| &mut s.bands)
                .for_each(|b| b.mer_db = mer_db);
            let mut a = Adapt::new(MaxRate::Bd2667);
            a.probe(&p);
            a
        };
        for a in [after(40.0, -11.0, MaxRate::Bd2667), flat(8.0)] {
            assert_eq!(a.wanted().level_db, -12.0);
        }
        // Good enough there, limited by the receiver, or by noise.
        assert_eq!(flat(30.0).wanted().level_db, 0.0);
        for mer in [0.0, 5.0, 14.0] {
            assert_eq!(after(mer, 30.0, MaxRate::Bd2667).wanted().level_db, 6.0);
        }
    }

    #[test]
    fn a_level_change_is_asked_once() {
        let mut a = after(20.0, 30.0, MaxRate::Bd2667);
        let w = a.wanted();
        assert_eq!(w.level_db, 3.0);
        a.level_changed(w.level_db);
        let then = a.wanted();
        assert_eq!((then.level_db, then.carrier), (0.0, w.carrier));
        assert_eq!(then.mer_db, w.mer_db);
    }

    /// Better than the probe let expect, as between the first two radios
    /// (2026-12-26): what lower levels would give is only an estimate.
    #[test]
    fn a_burst_received_well_never_lowers_the_level() {
        let mut a = after(25.0, 3.0, MaxRate::Bd2667);
        assert_eq!(a.wanted().level_db, 0.0);
        let fastest = a.ladder[0];
        a.burst(fastest, Some(30.2), 180, 180);
        assert_eq!(a.wanted().level_db, 0.0);
        // Less margin, as through the repeater HB9MM.
        a.burst(fastest, Some(22.9), 179, 180);
        assert!(a.wanted().level_db >= 0.0);
        assert_eq!(a.wanted().carrier, Carrier::Burst(fastest));
        // A probe measures the lower levels: they count again.
        a.probe(&probe(40.0, -3.0));
        assert!(a.wanted().level_db < 0.0);
    }

    /// Direct, loud and clear: a lower level would gain nothing that counts.
    /// Through a repeater the same level may be short of margin.
    #[test]
    fn the_level_moves_only_for_a_gain_that_counts() {
        let direct = after(40.0, 2.0, MaxRate::Bd2667);
        let best = (0..5).map(|i| direct.mean_mer_db(i)).fold(0.0, f64::max);
        assert!(best > direct.mean_mer_db(3) + LEVEL_GAIN_MIN_DB);
        assert_eq!(direct.wanted().level_db, 0.0);
        // No further down than needed.
        assert_eq!(after(40.0, -3.0, MaxRate::Bd2667).wanted().level_db, -6.0);
        // 5 dB of margin, and more to be had.
        let repeater = after(23.0, 30.0, MaxRate::Bd2667);
        assert!(repeater.enough(3));
        assert_eq!(repeater.wanted().level_db, 3.0);
    }

    /// A burst that fails by distortion lowers the level by a step, taken back if the next
    /// one is no better.
    #[test]
    fn a_failed_burst_lowers_the_level_by_one_step() {
        let failed = || {
            let mut a = after(22.0, 0.0, MaxRate::Bd2667);
            assert_eq!(a.wanted().level_db, 0.0);
            a.burst(a.ladder[0], Some(20.0), 40, 180);
            assert_eq!(a.wanted().level_db, -3.0);
            a.level_changed(-3.0);
            a
        };
        for worse in [Some(14.0), None] {
            let mut a = failed();
            a.burst(a.ladder[0], worse, 20, 180);
            assert_eq!(a.wanted().level_db, 3.0);
            a.level_changed(3.0);
            // Not tried again.
            a.burst(a.ladder[0], Some(20.0), 40, 180);
            assert!(a.wanted().level_db >= 0.0);
        }
        let mut better = failed();
        better.burst(better.ladder[0], Some(26.0), 180, 180);
        assert_eq!(better.wanted().level_db, 0.0);
    }

    #[test]
    fn a_burst_moves_every_rate() {
        let mut a = after(30.0, 30.0, MaxRate::Bd2667);
        a.level_changed(3.0);
        let p = FM_FAMILY.profile_by_name("INSANE++").unwrap();
        // The path got worse: 16 dB at INSANE.
        a.burst(p, Some(16.0), 20, 24);
        assert_eq!(name(a.wanted().carrier), "INSANE+");
        assert!((a.wanted().mer_db.unwrap() - 16.0).abs() < 0.1);
        a.burst(p, Some(30.0), 24, 24);
        assert_eq!(name(a.wanted().carrier), "INSANE++");
    }

    #[test]
    fn a_lost_burst_lowers_the_profile_whatever_the_mer() {
        let mut a = after(30.0, 30.0, MaxRate::Bd2667);
        let mut last = f64::INFINITY;
        for _ in 0..13 {
            let Carrier::Burst(p) = a.wanted().carrier else {
                break;
            };
            assert!(p.net_bit_rate() < last);
            last = p.net_bit_rate();
            a.burst(p, Some(30.0), 4, 10);
        }
        assert_eq!(a.wanted().carrier, Carrier::Slices);
        // Not for ever: the slowest profile is tried again, although the MER
        // is no better.
        let mut frames = 0;
        while a.wanted().carrier == Carrier::Slices {
            a.short(32.0);
            frames += 1;
        }
        assert_eq!(name(a.wanted().carrier), "HIGH4");
        assert_eq!(frames, RETRY_AFTER << RETRY_DOUBLED_MAX);
    }

    /// The MER looks good and the fastest profile does not pass.
    #[test]
    fn a_profile_that_failed_is_not_tried_at_once() {
        let mut a = after(30.0, 30.0, MaxRate::Bd2667);
        let mut lost_at = Vec::new();
        for i in 0..40 {
            let Carrier::Burst(p) = a.wanted().carrier else {
                panic!("slices");
            };
            let bad = p.name == "INSANE++";
            if bad {
                lost_at.push(i);
            }
            a.burst(p, Some(28.0), if bad { 10 } else { 150 }, 150);
        }
        assert_eq!(lost_at, [0, 5, 14, 31]);
    }

    #[test]
    fn a_better_path_ends_the_failure() {
        let mut a = after(20.0, 30.0, MaxRate::Bd2667);
        a.level_changed(3.0);
        let p = |n| FM_FAMILY.profile_by_name(n).unwrap();
        a.burst(p("INSANE++"), Some(21.0), 10, 150);
        assert_eq!(name(a.wanted().carrier), "TURBO++");
        a.burst(p("TURBO++"), Some(21.5), 150, 150);
        assert_eq!(name(a.wanted().carrier), "TURBO++");
        a.burst(p("TURBO++"), Some(26.0), 150, 150);
        assert_eq!(name(a.wanted().carrier), "INSANE++");
        // Out of the slices too.
        a.failed = None;
        a.burst(p("HIGH4"), None, 0, 40);
        assert_eq!(a.wanted().carrier, Carrier::Slices);
        a.short(45.0);
        assert_eq!(name(a.wanted().carrier), "INSANE++");
    }

    #[test]
    fn a_burst_is_judged_on_its_throughput() {
        let then = |name: &str, decoded, sent| {
            let mut a = after(30.0, 30.0, MaxRate::Bd2667);
            a.burst(
                FM_FAMILY.profile_by_name(name).unwrap(),
                Some(28.0),
                decoded,
                sent,
            );
            a.wanted().carrier.name()
        };
        // TURBO++ carries 90 % of INSANE++.
        assert_eq!(then("INSANE++", 90, 150), "TURBO++");
        assert_eq!(then("INSANE++", 130, 150), "TURBO++");
        assert_eq!(then("INSANE++", 140, 150), "INSANE++");
        // Two codewords of a short burst prove nothing.
        assert_eq!(then("INSANE++", 4, 6), "INSANE++");
        // HIGH4 with losses still beats the slices.
        assert_eq!(then("HIGH4", 25, 47), "INSANE++");
    }

    #[test]
    fn a_dropout_does_not_end_in_slices() {
        let mut a = after(22.0, 30.0, MaxRate::Bd2667);
        a.level_changed(3.0);
        let p = FM_FAMILY.profile_by_name("INSANE++").unwrap();
        a.burst(p, Some(-2.0), 0, 30);
        assert_eq!(name(a.wanted().carrier), "TURBO++");
        // A path that did get worse is followed all the same.
        for _ in 0..6 {
            if let Carrier::Burst(p) = a.wanted().carrier {
                a.burst(p, Some(2.0), 0, 30);
            }
        }
        assert_eq!(a.wanted().carrier, Carrier::Slices);
    }

    #[test]
    fn repair_depends_on_the_margin() {
        let c = Carrier::Burst(FM_FAMILY.profile_by_name("HIGH4").unwrap());
        assert_eq!(c.repair_share(Some(9.0)), 0.05);
        assert_eq!(c.repair_share(Some(8.9)), 0.10);
        assert_eq!(c.repair_share(None), 0.10);
        assert_eq!(Carrier::Slices.repair_share(Some(30.0)), 0.10);
    }
}
