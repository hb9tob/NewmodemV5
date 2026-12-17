//! Superframe grid (spec sections 4 and 5).
//!
//! ```text
//!   [CTRL sync 32][CTRL payload 96][CW 0][CW 1]...[CW N-1]
//!   CW = groups of (d data symbols, p pilots); last group padded to d
//! ```
//! With META, CW 0 is the META codeword (QPSK, the profile's pilot pattern)
//! and the N DATA codewords follow it. A superframe of the connected mode has
//! no META and any number of codewords; the pilot sequence runs on.
//!
//! [`superframe_map`] is the single description of the grid: the TX fills
//! it ([`build_superframe`]) and the RX builds its templates from it.
//! Pilot `k` is pilot number `k` of the superframe, counted from the first
//! pilot after CTRL across all codewords (META included); padding symbol
//! `k` likewise. Padding symbols carry bits of the PN sequence
//! `(profile_index, PAD_TAG)` (bps bits per symbol, MSB first), restarted at
//! every superframe, mapped with the constellation of their codeword.

use v5_dsp::profile_types::ConstellationType;
use v5_dsp::types::Complex64;

use crate::ctrl::{CtrlFormat, CtrlPayload, FLAG_META};
use crate::pn::{ctrl_sync, pilot_sequence, Xorshift64Star, PAD_TAG};
use crate::profile::{
    constellation_of, cw_data_syms, cw_groups, Profile, CTRL_PAYLOAD_SYMS, CTRL_SYNC_SYMS,
};

/// What a symbol of the superframe carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    /// CTRL sync symbol `i` (0..32).
    CtrlSync(u8),
    /// CTRL payload symbol `i` (0..96).
    CtrlPayload(u8),
    /// Pilot `k` of the superframe.
    Pilot(u32),
    /// Symbol `i` of DATA codeword `cw` (ESI = base_esi + cw).
    Data { cw: u16, i: u16 },
    /// Symbol `i` of the META codeword.
    Meta(u16),
    /// Group padding symbol `k` of the superframe.
    Pad(u32),
}

/// Position and kind of every symbol of one superframe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolMap {
    pub kinds: Vec<SymbolKind>,
}

impl SymbolMap {
    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Positions whose kind satisfies `pred`, in order.
    pub fn positions(&self, pred: impl Fn(&SymbolKind) -> bool) -> Vec<usize> {
        (0..self.kinds.len())
            .filter(|&n| pred(&self.kinds[n]))
            .collect()
    }

    /// Positions of the symbols of DATA codeword `cw`, in symbol order.
    pub fn data_positions(&self, cw: u16) -> Vec<usize> {
        self.positions(|k| matches!(k, SymbolKind::Data { cw: c, .. } if *c == cw))
    }

    /// Positions of the META codeword symbols (empty without META).
    pub fn meta_positions(&self) -> Vec<usize> {
        self.positions(|k| matches!(k, SymbolKind::Meta(_)))
    }

    /// Number of pilots in the superframe.
    pub fn n_pilots(&self) -> usize {
        self.positions(|k| matches!(k, SymbolKind::Pilot(_))).len()
    }

    /// Number of DATA codewords.
    pub fn n_data_cws(&self) -> usize {
        self.kinds
            .iter()
            .filter_map(|k| match k {
                SymbolKind::Data { cw, .. } => Some(*cw as usize + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }
}

/// Append one codeword slot (groups of data then pilots) to `kinds`.
fn push_codeword(
    kinds: &mut Vec<SymbolKind>,
    profile: &Profile,
    ct: ConstellationType,
    data_kind: impl Fn(u16) -> SymbolKind,
    pilot_k: &mut u32,
    pad_k: &mut u32,
) {
    let n_data = cw_data_syms(ct);
    let mut i = 0usize;
    for _ in 0..cw_groups(ct, profile.pilot_d) {
        for _ in 0..profile.pilot_d {
            if i < n_data {
                kinds.push(data_kind(i as u16));
            } else {
                kinds.push(SymbolKind::Pad(*pad_k));
                *pad_k += 1;
            }
            i += 1;
        }
        for _ in 0..profile.pilot_p {
            kinds.push(SymbolKind::Pilot(*pilot_k));
            *pilot_k += 1;
        }
    }
}

/// The symbol grid of one superframe of `profile`, with or without META.
pub fn superframe_map(profile: &Profile, has_meta: bool) -> SymbolMap {
    grid(profile, profile.n_cw(), has_meta)
}

/// The symbol grid of a superframe of `n_cw` codewords without META.
pub fn connected_map(profile: &Profile, n_cw: usize) -> SymbolMap {
    grid(profile, n_cw, false)
}

fn grid(profile: &Profile, n_cw: usize, has_meta: bool) -> SymbolMap {
    let mut kinds = Vec::new();
    kinds.extend((0..CTRL_SYNC_SYMS as u8).map(SymbolKind::CtrlSync));
    kinds.extend((0..CTRL_PAYLOAD_SYMS as u8).map(SymbolKind::CtrlPayload));
    let (mut pilot_k, mut pad_k) = (0u32, 0u32);
    if has_meta {
        push_codeword(
            &mut kinds,
            profile,
            ConstellationType::Qpsk,
            SymbolKind::Meta,
            &mut pilot_k,
            &mut pad_k,
        );
    }
    for cw in 0..n_cw as u16 {
        push_codeword(
            &mut kinds,
            profile,
            profile.constellation,
            |i| SymbolKind::Data { cw, i },
            &mut pilot_k,
            &mut pad_k,
        );
    }
    SymbolMap { kinds }
}

/// One built superframe.
#[derive(Clone, Debug)]
pub struct Superframe {
    pub symbols: Vec<Complex64>,
    pub map: SymbolMap,
}

/// Build one superframe: CTRL block, then the codewords with their pilots
/// and padding inserted per the grid of [`superframe_map`] or
/// [`connected_map`], after the CTRL format.
///
/// `data_cws` are the mapped DATA codewords (`CwEncoder::data`),
/// `meta_cw` the mapped META codeword (`CwEncoder::meta`) when the CTRL
/// META flag is set.
pub fn build_superframe(
    profile: &Profile,
    ctrl: &CtrlPayload,
    data_cws: &[Vec<Complex64>],
    meta_cw: Option<&[Complex64]>,
) -> Superframe {
    assert_eq!(ctrl.profile_index, profile.index, "CTRL profile_index");
    assert_eq!(
        ctrl.has_flag(FLAG_META),
        meta_cw.is_some(),
        "CTRL META flag must match the META codeword"
    );
    let map = match ctrl.format {
        CtrlFormat::Broadcast => superframe_map(profile, meta_cw.is_some()),
        CtrlFormat::Connected { n_cw } => connected_map(profile, n_cw as usize),
    };
    assert_eq!(
        data_cws.len(),
        map.n_data_cws(),
        "DATA codewords per superframe"
    );

    let sync = ctrl_sync(profile);
    let payload = ctrl.payload_symbols(profile);
    let pilots = pilot_sequence(profile, map.n_pilots());
    let data_c = constellation_of(profile.constellation);
    let meta_c = constellation_of(ConstellationType::Qpsk);
    let mut pad_pn = Xorshift64Star::new(profile.index, PAD_TAG);
    let mut pad_symbol = |is_meta: bool| {
        let c = if is_meta { &meta_c } else { &data_c };
        let bits: Vec<u8> = (0..c.bits_per_sym).map(|_| pad_pn.next_bit()).collect();
        c.map_bits(&bits)[0]
    };

    let mut in_meta = false;
    let symbols = map
        .kinds
        .iter()
        .map(|kind| match *kind {
            SymbolKind::CtrlSync(i) => sync[i as usize],
            SymbolKind::CtrlPayload(i) => payload[i as usize],
            SymbolKind::Pilot(k) => pilots[k as usize],
            SymbolKind::Meta(i) => {
                in_meta = true;
                meta_cw.expect("META slot")[i as usize]
            }
            SymbolKind::Data { cw, i } => {
                in_meta = false;
                data_cws[cw as usize][i as usize]
            }
            SymbolKind::Pad(_) => pad_symbol(in_meta),
        })
        .collect();
    Superframe { symbols, map }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeword::{CwEncoder, META_BYTES};
    use crate::family::FM_FAMILY;
    use crate::pn::pilot_symbols;
    use crate::profile::CTRL_SYMS;

    fn ctrl_for(p: &Profile, meta: bool) -> CtrlPayload {
        CtrlPayload {
            profile_index: p.index,
            flags: if meta { FLAG_META } else { 0 },
            session_id: 0x1234,
            base_esi: 40,
            sf_counter: 3,
            format: CtrlFormat::Broadcast,
        }
    }

    #[test]
    fn map_lengths_match_profile_geometry() {
        for p in FM_FAMILY.profiles {
            let m = superframe_map(p, false);
            assert_eq!(m.len(), p.l_sf(), "{}", p.name);
            assert_eq!(superframe_map(p, true).len(), p.l_sf_meta(), "{}", p.name);
            assert_eq!(m.n_data_cws(), p.n_cw());
            assert_eq!(m.n_pilots(), pilot_symbols(p).len());
            for cw in 0..p.n_cw() as u16 {
                assert_eq!(m.data_positions(cw).len(), p.cw_data_syms());
            }
            assert!(m.meta_positions().is_empty());
            assert_eq!(superframe_map(p, true).meta_positions().len(), 1152);
        }
    }

    #[test]
    fn pilot_pattern_is_d_then_p() {
        let p = &FM_FAMILY.profiles[2];
        let m = superframe_map(p, false);
        let body = &m.kinds[CTRL_SYMS..CTRL_SYMS + p.l_cw()];
        for (n, k) in body.iter().enumerate() {
            let is_pilot = n % (p.pilot_d + p.pilot_p) >= p.pilot_d;
            assert_eq!(matches!(k, SymbolKind::Pilot(_)), is_pilot, "n = {n}");
        }
    }

    #[test]
    fn padding_only_where_bps_does_not_fill_groups() {
        for p in FM_FAMILY.profiles {
            let n_pad = superframe_map(p, false)
                .positions(|k| matches!(k, SymbolKind::Pad(_)))
                .len();
            let per_cw = cw_groups(p.constellation, p.pilot_d) * p.pilot_d - p.cw_data_syms();
            assert_eq!(n_pad, per_cw * p.n_cw(), "{}", p.name);
        }
        // 32APSK: 461 data symbols in 15 groups of 32 -> 19 padding symbols.
        assert_eq!(
            cw_groups(FM_FAMILY.profiles[5].constellation, 32) * 32
                - FM_FAMILY.profiles[5].cw_data_syms(),
            19
        );
    }

    #[test]
    fn built_superframe_places_every_symbol() {
        let meta_syms = CwEncoder::meta().encode(&[0xA5; META_BYTES]);
        for p in FM_FAMILY.profiles {
            let enc = CwEncoder::data(p);
            for meta in [false, true] {
                let cws: Vec<Vec<Complex64>> = (0..p.n_cw())
                    .map(|j| enc.encode(&vec![j as u8; p.k_bytes()]))
                    .collect();
                let ctrl = ctrl_for(p, meta);
                let sf = build_superframe(p, &ctrl, &cws, meta.then_some(&meta_syms[..]));
                assert_eq!(sf.symbols.len(), sf.map.len());
                assert_eq!(&sf.symbols[..CTRL_SYMS], &ctrl.block_symbols(p)[..]);
                for (j, cw) in cws.iter().enumerate() {
                    let got: Vec<Complex64> = sf
                        .map
                        .data_positions(j as u16)
                        .iter()
                        .map(|&n| sf.symbols[n])
                        .collect();
                    assert_eq!(&got, cw);
                }
                let got_meta: Vec<Complex64> = sf
                    .map
                    .meta_positions()
                    .iter()
                    .map(|&n| sf.symbols[n])
                    .collect();
                assert_eq!(got_meta.is_empty(), !meta);
                if meta {
                    assert_eq!(got_meta, meta_syms);
                }
                let pilots = pilot_sequence(p, sf.map.n_pilots());
                for (n, k) in sf.map.kinds.iter().enumerate() {
                    if let SymbolKind::Pilot(k) = k {
                        assert_eq!(sf.symbols[n], pilots[*k as usize]);
                    }
                }
            }
        }
    }

    #[test]
    fn pilot_template_is_fixed_per_profile() {
        // Same pilots and CTRL sync whatever the payload: the RX template.
        let p = &FM_FAMILY.profiles[3];
        let enc = CwEncoder::data(p);
        let build = |fill: u8| {
            let cws: Vec<Vec<Complex64>> = (0..p.n_cw())
                .map(|_| enc.encode(&vec![fill; p.k_bytes()]))
                .collect();
            build_superframe(p, &ctrl_for(p, false), &cws, None)
        };
        let (a, b) = (build(0x00), build(0xFF));
        for (n, k) in a.map.kinds.iter().enumerate() {
            if matches!(
                k,
                SymbolKind::Pilot(_) | SymbolKind::CtrlSync(_) | SymbolKind::Pad(_)
            ) {
                assert_eq!(a.symbols[n], b.symbols[n]);
            }
        }
    }
}
