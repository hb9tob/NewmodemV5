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
/// Largest rise of the level in one report (dB).
const LEVEL_RISE_MAX_DB: f64 = 3.0;
/// Gain of MER worth a change of level (dB).
const LEVEL_GAIN_MIN_DB: f64 = 1.0;
/// Asked beyond the lowest segment of a probe that is too loud everywhere
/// (dB): the next probe goes on where this one ended.
const PROBE_STEP_DB: f64 = 3.0;
/// MER (dB) from which a probe is good enough: the fastest profile runs with
/// a good margin.
const PROBE_GOOD_DB: f64 = 19.0;
/// Least share of a measured noise-to-signal ratio put down to the path.
const PATH_SHARE_MIN: f64 = 0.1;

const SAMPLE_RATE: f64 = AUDIO_RATE as f64;

/// Most a burst that failed may lower the MER expected (dB): the MER of a
/// signal that went away for a moment says nothing of the path.
const FAILED_DROP_MAX_DB: f64 = 3.0;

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
    /// Profile that lost most of its last burst.
    failed: Option<&'static Profile>,
    /// The last probe is distorted down to its lowest segment.
    too_loud: bool,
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
            too_loud: false,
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
        let failed = 2 * decoded < sent;
        if let (Some(m), Some(b)) = (mer_db, self.band(profile)) {
            let least = self.mer_db(b, self.present) - FAILED_DROP_MAX_DB;
            self.measured(b, if failed { m.max(least) } else { m });
        }
        if failed {
            self.failed = Some(profile);
        } else if decoded == sent {
            self.failed = None;
        }
    }

    /// The peer changed its level by `change_db`, as asked.
    pub fn level_changed(&mut self, change_db: f32) {
        self.too_loud = false;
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
        let i = if self.too_loud { 0 } else { self.best_level() };
        let below = if self.too_loud { PROBE_STEP_DB } else { 0.0 };
        let carrier = self.carrier_at(i);
        let mer = match carrier {
            Carrier::Burst(p) => self.band(p).map(|b| self.mer_db(b, i)),
            Carrier::Slices => (!self.bands.is_empty()).then(|| self.mer_db(self.slowest(), i)),
        };
        Wanted {
            carrier,
            level_db: (self.levels[i] - self.levels[self.present] - below) as f32,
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

    /// Present level, unless another one within reach is clearly better; the
    /// lowest of those that are as good.
    fn best_level(&self) -> usize {
        if self.bands.is_empty() {
            return self.present;
        }
        let limit = self.levels[self.present] + LEVEL_RISE_MAX_DB + 1e-6;
        let reach: Vec<usize> = (0..self.levels.len())
            .filter(|&i| self.levels[i] <= limit)
            .collect();
        let best = reach
            .iter()
            .map(|&i| self.mean_mer_db(i))
            .fold(f64::NEG_INFINITY, f64::max);
        if self.mean_mer_db(self.present) > best - LEVEL_GAIN_MIN_DB {
            return self.present;
        }
        reach
            .into_iter()
            .find(|&i| self.mean_mer_db(i) > best - LEVEL_GAIN_MIN_DB / 2.0)
            .expect("the best level is within reach")
    }

    fn carrier_at(&self, level: usize) -> Carrier {
        let allowed = |p: &Profile| {
            self.failed.is_none_or(|f| {
                p.net_bit_rate() < f.net_bit_rate()
                    && threshold_db(p.constellation) <= threshold_db(f.constellation)
            })
        };
        self.ladder
            .iter()
            .copied()
            .filter(|p| allowed(p))
            .find(|p| {
                self.band(p).is_some_and(|b| {
                    self.mer_db(b, level) >= threshold_db(p.constellation) + MARGIN_DB
                })
            })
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
        for (mer, max, want) in [
            (30.0, MaxRate::Bd2667, "INSANE++"),
            (30.0, MaxRate::Bd2400, "TURBO++"),
            (30.0, MaxRate::Bd2000, "HIGH++"),
            (14.0, MaxRate::Bd2667, "INSANE+"),
            (13.5, MaxRate::Bd2667, "TURBO+"),
            (5.4, MaxRate::Bd2667, "HIGH4"),
            (0.0, MaxRate::Bd2667, "slices"),
        ] {
            // Clean transmitter: 3 dB more are asked for and gained.
            let w = after(mer, 30.0, max).wanted();
            assert_eq!(name(w.carrier), want, "{mer} dB");
            assert_eq!(w.level_db, 3.0);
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
            assert_eq!(after(mer, 30.0, MaxRate::Bd2667).wanted().level_db, 3.0);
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
        // A clean burst opens the ladder again.
        a.burst(FM_FAMILY.profile_by_name("HIGH4").unwrap(), None, 6, 6);
        assert_eq!(name(a.wanted().carrier), "INSANE++");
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
