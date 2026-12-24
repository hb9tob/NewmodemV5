//! Superframe burst of the connected mode (`docs/V5_CONNECTED_SPEC.md`
//! section 5): superframes without META, the last one carrying what is
//! left, behind the S frame that announces them.
//!
//! ```text
//! [LEAD-IN][S frame][GAP][SF 0][SF 1]...[SF n-1]
//! ```
//!
//! [`BurstPlan`] is the whole geometry of a burst: the transmitter fills it
//! ([`build_connected_burst`]) and the receiver, which reads the same
//! numbers in the S frame, derives from it where every superframe lies and
//! what its CTRL says ([`crate::rx::connected`]).

use v5_dsp::profile_types::LdpcRate;
use v5_dsp::types::{Complex64, AUDIO_RATE};

use crate::burst::SfLayout;
use crate::codeword::CwEncoder;
use crate::ctrl::{CtrlFormat, CtrlPayload, BASE_ESI_MAX, FLAG_LAST_SF};
use crate::family::FM_FAMILY;
use crate::modulate::{modulate_symbols, symbol0_sample, TxOptions};
use crate::profile::{Profile, CTRL_SYMS};
use crate::short::{short_transmission, ShortKind, GAP_S};
use crate::superframe::build_superframe;

/// N_MIN: fewest codewords of a connected superframe.
pub const N_MIN: usize = 4;

/// The profiles objects are sent in (section 2): FM, LDPC 3/4, up to 64APSK.
pub fn transfer_profiles() -> impl Iterator<Item = &'static Profile> {
    FM_FAMILY
        .profiles
        .iter()
        .filter(|p| p.ldpc_rate == LdpcRate::R3_4 && p.constellation.bits_per_sym() <= 6)
}

/// Codewords of each superframe of a burst of `n_codewords`: full
/// superframes, then what is left, joined to the last full one when it is
/// under [`N_MIN`]. Panics under [`N_MIN`] codewords in all (the sender
/// fills such a burst with repair packets).
pub fn superframe_sizes(profile: &Profile, n_codewords: usize) -> Vec<usize> {
    assert!(n_codewords >= N_MIN, "burst of fewer than N_MIN codewords");
    let n = profile.n_cw();
    let (full, rest) = (n_codewords / n, n_codewords % n);
    let mut sizes = vec![n; full];
    match sizes.last_mut() {
        Some(last) if rest < N_MIN => *last += rest,
        _ => sizes.push(rest),
    }
    sizes
}

/// Content and geometry of a connected burst, all but its bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct BurstPlan {
    pub profile: &'static Profile,
    /// Session tag (CTRL session_id).
    pub tag: u16,
    pub object_id: u8,
    /// ESI of the first codeword.
    pub first_esi: u32,
    /// Codewords of each superframe.
    pub sizes: Vec<usize>,
}

/// One superframe of a [`BurstPlan`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlannedSf {
    /// First symbol, from the first symbol of the burst.
    pub start: usize,
    /// Length (symbols).
    pub len: usize,
    pub ctrl: CtrlPayload,
}

impl BurstPlan {
    /// The burst of `n_codewords` that the rule of [`superframe_sizes`]
    /// gives.
    pub fn new(
        profile: &'static Profile,
        tag: u16,
        object_id: u8,
        first_esi: u32,
        n_codewords: usize,
    ) -> Self {
        Self {
            profile,
            tag,
            object_id,
            first_esi,
            sizes: superframe_sizes(profile, n_codewords),
        }
    }

    pub fn n_codewords(&self) -> usize {
        self.sizes.iter().sum()
    }

    /// Length of the burst (symbols).
    pub fn len_syms(&self) -> usize {
        self.sizes.len() * CTRL_SYMS + self.n_codewords() * self.profile.l_cw()
    }

    pub fn duration_s(&self) -> f64 {
        self.profile.symbols_to_s(self.len_syms())
    }

    /// The superframes in order: place and CTRL of each.
    pub fn superframes(&self) -> Vec<PlannedSf> {
        assert!(self.sizes.len() <= 256, "superframe index over one byte");
        let (mut start, mut esi) = (0, self.first_esi);
        self.sizes
            .iter()
            .enumerate()
            .map(|(i, &n)| {
                let sf = PlannedSf {
                    start,
                    len: CTRL_SYMS + n * self.profile.l_cw(),
                    ctrl: CtrlPayload {
                        profile_index: self.profile.index,
                        flags: if i + 1 == self.sizes.len() {
                            FLAG_LAST_SF
                        } else {
                            0
                        },
                        session_id: self.tag,
                        base_esi: esi,
                        sf_counter: u16::from_be_bytes([self.object_id, i as u8]),
                        format: CtrlFormat::Connected {
                            n_cw: u8::try_from(n).expect("codewords over one byte"),
                        },
                    },
                };
                start += sf.len;
                esi += n as u32;
                sf
            })
            .collect()
    }
}

/// A built connected burst at symbol level.
#[derive(Clone, Debug)]
pub struct ConnectedBurst {
    pub symbols: Vec<Complex64>,
    pub superframes: Vec<SfLayout>,
}

/// Symbols of the burst `plan` carrying `packets` (one RaptorQ packet per
/// codeword, ESI `plan.first_esi` first).
pub fn build_connected_burst(plan: &BurstPlan, packets: &[Vec<u8>]) -> ConnectedBurst {
    assert_eq!(packets.len(), plan.n_codewords(), "packets of the burst");
    assert!(
        plan.first_esi as u64 + packets.len() as u64 <= BASE_ESI_MAX as u64,
        "ESI range exceeds 24 bits"
    );
    let enc = CwEncoder::data(plan.profile);
    let mut symbols = Vec::with_capacity(plan.len_syms());
    let mut superframes = Vec::with_capacity(plan.sizes.len());
    let mut rest = packets;
    for (sf, &n) in plan.superframes().iter().zip(&plan.sizes) {
        let (now, after) = rest.split_at(n);
        rest = after;
        let cws: Vec<Vec<Complex64>> = now.iter().map(|p| enc.encode(p)).collect();
        let built = build_superframe(plan.profile, &sf.ctrl, &cws, None);
        superframes.push(SfLayout {
            start: sf.start,
            ctrl: sf.ctrl,
            map: built.map,
        });
        symbols.extend(built.symbols);
    }
    ConnectedBurst {
        symbols,
        superframes,
    }
}

/// Samples from the centre of sync symbol 0 of an S frame to the centre of
/// symbol 0 of the element of waveform `profile` (a burst or the probe) that
/// follows it: the frame, [`GAP_S`], and half a symbol of each side.
pub fn head_to_element_samples(profile: &Profile) -> f64 {
    let head = ShortKind::S;
    let sps = head.waveform().sps as f64;
    (head.len_syms() as f64 - 0.5) * sps + GAP_S * AUDIO_RATE as f64 + profile.sps as f64 / 2.0
}

/// A whole transmission with a burst, as 48 kHz real samples: `lead_in_s`
/// of lead-in, the S frames `heads`, the gap, the burst. Heads and burst each
/// peak at the TX level of `opts`.
pub fn burst_transmission_samples(
    lead_in_s: f64,
    heads: &[impl AsRef<[u8]>],
    plan: &BurstPlan,
    packets: &[Vec<u8>],
    opts: &TxOptions,
) -> Vec<f32> {
    let burst = build_connected_burst(plan, packets);
    let burst = modulate_symbols(plan.profile, &burst.symbols, opts);
    after_head(lead_in_s, heads, plan.profile, &burst, opts)
}

/// `lead_in_s` of lead-in, the S frames `heads`, the gap, then the samples
/// `element` of waveform `profile`. The heads peak at the level of `opts`.
pub(crate) fn after_head(
    lead_in_s: f64,
    heads: &[impl AsRef<[u8]>],
    profile: &Profile,
    element: &[f32],
    opts: &TxOptions,
) -> Vec<f32> {
    let w = ShortKind::S.waveform();
    let head = short_transmission(lead_in_s, heads, &[]);
    let lead = head.len() - ShortKind::S.len_syms();
    let mut out = modulate_symbols(w, &head, opts);
    let first = (symbol0_sample(w) + lead * w.sps) as f64 + head_to_element_samples(profile);
    let at = first.round() as usize - symbol0_sample(profile);
    out.resize(out.len().max(at + element.len()), 0.0);
    for (o, b) in out[at..].iter_mut().zip(element) {
        *o += b;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fm(name: &str) -> &'static Profile {
        FM_FAMILY.profile_by_name(name).expect("profile")
    }

    #[test]
    fn sizes_follow_the_rule() {
        let p = fm("HIGH+");
        assert_eq!(p.n_cw(), 15);
        assert_eq!(superframe_sizes(p, 4), [4]);
        assert_eq!(superframe_sizes(p, 15), [15]);
        assert_eq!(superframe_sizes(p, 18), [18]);
        assert_eq!(superframe_sizes(p, 19), [15, 4]);
        assert_eq!(superframe_sizes(p, 33), [15, 18]);
        for p in FM_FAMILY.profiles.iter().filter(|p| p.k_bytes() == 216) {
            for n in N_MIN..100 {
                let s = superframe_sizes(p, n);
                assert_eq!(s.iter().sum::<usize>(), n);
                let (last, full) = s.split_last().unwrap();
                assert!(full.iter().all(|&x| x == p.n_cw()));
                assert!((N_MIN..p.n_cw() + N_MIN).contains(last));
            }
        }
    }

    #[test]
    #[should_panic(expected = "fewer than N_MIN")]
    fn too_short_a_burst_is_refused() {
        superframe_sizes(fm("HIGH4"), N_MIN - 1);
    }

    #[test]
    fn layout_and_ctrl() {
        let p = fm("HIGH4");
        let plan = BurstPlan::new(p, 0xCAFE, 9, 300, 11);
        assert_eq!(plan.sizes, [6, 5]);
        let packets: Vec<Vec<u8>> = (0..11).map(|i| vec![i; p.k_bytes()]).collect();
        let b = build_connected_burst(&plan, &packets);
        assert_eq!(b.symbols.len(), plan.len_syms());
        assert_eq!(b.superframes[1].start, p.l_sf());
        let c = b.superframes[1].ctrl;
        assert_eq!(
            (c.session_id, c.base_esi, c.sf_counter),
            (0xCAFE, 306, 0x0901)
        );
        assert_eq!(c.flags, FLAG_LAST_SF);
        assert_eq!(c.format, CtrlFormat::Connected { n_cw: 5 });
        assert_eq!(b.superframes[0].ctrl.flags, 0);
        // The block on air is that CTRL.
        let at = b.superframes[1].start;
        assert_eq!(b.symbols[at..at + CTRL_SYMS], c.block_symbols(p)[..]);
    }

    #[test]
    fn gap_between_head_and_burst_is_silent() {
        let p = fm("INSANE++");
        let plan = BurstPlan::new(p, 1, 0, 0, N_MIN);
        let packets = vec![vec![7u8; p.k_bytes()]; N_MIN];
        let x = burst_transmission_samples(0.1, &[[3; 36]], &plan, &packets, &TxOptions::default());
        // Middle of the gap, out of reach of both pulse tails.
        let end_head =
            (0.1 * 48_000.0) as usize + 370 * 32 + symbol0_sample(ShortKind::S.waveform());
        let mid = end_head + (GAP_S * 24_000.0) as usize;
        assert!(x[mid - 100..mid + 100].iter().all(|&v| v == 0.0));
        let len = end_head as f64 + GAP_S * 48_000.0 + plan.duration_s() * 48_000.0;
        assert!((x.len() as f64 - len).abs() < 600.0);
    }
}
