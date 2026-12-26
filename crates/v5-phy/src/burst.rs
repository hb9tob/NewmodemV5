//! Burst structure (spec sections 3 and 4):
//! `[LEAD-IN][SF 0]...[SF n-1][EOT]`.
//!
//! - LEAD-IN: `LEAD_IN_MS` of PN QPSK (repeater / squelch / AGC only).
//! - Superframe `i` carries the DATA codewords of ESI
//!   `base_esi + i*N .. base_esi + (i+1)*N` (`base_esi` in its CTRL).
//! - META placement: SF 0 carries META; a later SF carries META when,
//!   without it, the next SF would start more than `META_EVERY_S` after the
//!   start of the last SF that carried META. Hence the interval between two
//!   META superframes never exceeds `META_EVERY_S`.
//! - The last SF has `FLAG_LAST_SF`. EOT is one CTRL block with `FLAG_EOT`
//!   (base_esi = next unsent ESI, sf_counter = number of SFs), sent twice,
//!   no codewords.
//! - `sf_counter` counts superframes from 0 at the start of the burst.

use v5_dsp::types::Complex64;

use crate::codeword::{CwEncoder, META_BYTES};
use crate::ctrl::{CtrlFormat, CtrlPayload, BASE_ESI_MAX, FLAG_EOT, FLAG_LAST_SF, FLAG_META};
use crate::pn::lead_in;
use crate::profile::{Profile, CTRL_SYMS, META_EVERY_S};
use crate::superframe::{build_superframe, SymbolMap};

/// What the layer above hands to the PHY for one burst.
#[derive(Clone, Copy, Debug)]
pub struct BurstContent<'a> {
    /// CTRL session_id (low 16 bits of the AppHeader session_id).
    pub session_id: u16,
    /// ESI of `packets[0]`.
    pub base_esi: u32,
    /// META codeword payload (`META_BYTES`).
    pub meta_payload: &'a [u8],
    /// DATA codeword payloads (`k_bytes` each), a multiple of N in count
    /// ([`padded_packet_count`]).
    pub packets: &'a [Vec<u8>],
}

/// Superframes needed for `n_packets` DATA codewords.
pub fn sf_count(profile: &Profile, n_packets: usize) -> usize {
    n_packets.div_ceil(profile.n_cw()).max(1)
}

/// Smallest packet count >= `n_packets` that fills whole superframes.
pub fn padded_packet_count(profile: &Profile, n_packets: usize) -> usize {
    sf_count(profile, n_packets) * profile.n_cw()
}

/// META flags of `n_sf` consecutive superframes (the placement rule of the
/// module docs).
pub fn meta_schedule(profile: &Profile, n_sf: usize) -> Vec<bool> {
    let rs = profile.symbol_rate();
    let mut out = Vec::with_capacity(n_sf);
    let (mut t, mut t_last_meta) = (0.0f64, 0.0f64);
    for i in 0..n_sf {
        let next_without = t + profile.l_sf() as f64 / rs;
        let meta = i == 0 || next_without - t_last_meta > META_EVERY_S;
        if meta {
            t_last_meta = t;
        }
        t += if meta {
            profile.l_sf_meta()
        } else {
            profile.l_sf()
        } as f64
            / rs;
        out.push(meta);
    }
    out
}

/// Long-run net bit rate (bit/s) of a stream of superframes with META
/// placed by [`meta_schedule`] (lead-in and EOT excluded).
pub fn net_bit_rate_with_meta(profile: &Profile) -> f64 {
    // One hour of superframes: the schedule is periodic, edge effects are
    // below 0.1 %.
    let n_sf = (3600.0 / profile.symbols_to_s(profile.l_sf())).ceil() as usize;
    let n_meta = meta_schedule(profile, n_sf).iter().filter(|&&m| m).count();
    let n_sym = n_sf * profile.l_sf() + n_meta * profile.l_cw_meta();
    (n_sf * profile.n_cw() * profile.k_bits()) as f64 / profile.symbols_to_s(n_sym)
}

/// Placement of one superframe inside a burst.
#[derive(Clone, Debug)]
pub struct SfLayout {
    /// Index of the first symbol (CTRL sync 0) in the burst symbol stream.
    pub start: usize,
    pub ctrl: CtrlPayload,
    pub map: SymbolMap,
}

/// A built burst at symbol level.
#[derive(Clone, Debug)]
pub struct Burst {
    pub symbols: Vec<Complex64>,
    pub lead_in_len: usize,
    pub superframes: Vec<SfLayout>,
    /// Start of each of the two EOT CTRL blocks.
    pub eot_starts: [usize; 2],
    pub eot_ctrl: CtrlPayload,
}

/// Build the symbol stream of one burst.
pub fn build_burst(profile: &Profile, content: &BurstContent) -> Burst {
    let n = profile.n_cw();
    assert_eq!(
        content.meta_payload.len(),
        META_BYTES,
        "META payload length"
    );
    assert!(
        !content.packets.is_empty() && content.packets.len().is_multiple_of(n),
        "packet count must be a non-zero multiple of N = {n}"
    );
    let n_sf = content.packets.len() / n;
    let next_esi = content.base_esi as u64 + content.packets.len() as u64;
    assert!(next_esi <= BASE_ESI_MAX as u64, "ESI range exceeds 24 bits");
    assert!(
        n_sf < u16::MAX as usize,
        "too many superframes for sf_counter"
    );

    let data_enc = CwEncoder::data(profile);
    let meta_syms = CwEncoder::meta().encode(content.meta_payload);
    let schedule = meta_schedule(profile, n_sf);

    let mut symbols = lead_in(profile);
    let lead_in_len = symbols.len();
    let mut superframes = Vec::with_capacity(n_sf);
    for (i, (packets, &has_meta)) in content.packets.chunks(n).zip(&schedule).enumerate() {
        let mut flags = 0;
        if has_meta {
            flags |= FLAG_META;
        }
        if i + 1 == n_sf {
            flags |= FLAG_LAST_SF;
        }
        let ctrl = CtrlPayload {
            profile_index: profile.index,
            flags,
            session_id: content.session_id,
            base_esi: content.base_esi + (i * n) as u32,
            sf_counter: i as u16,
            format: CtrlFormat::Broadcast,
        };
        let cws: Vec<Vec<Complex64>> = packets.iter().map(|p| data_enc.encode(p)).collect();
        let sf = build_superframe(profile, &ctrl, &cws, has_meta.then_some(&meta_syms[..]));
        superframes.push(SfLayout {
            start: symbols.len(),
            ctrl,
            map: sf.map,
        });
        symbols.extend(sf.symbols);
    }

    let eot_ctrl = CtrlPayload {
        profile_index: profile.index,
        flags: FLAG_EOT,
        session_id: content.session_id,
        base_esi: next_esi as u32,
        sf_counter: n_sf as u16,
        format: CtrlFormat::Broadcast,
    };
    let eot = eot_ctrl.block_symbols(profile);
    let eot_starts = [symbols.len(), symbols.len() + CTRL_SYMS];
    symbols.extend_from_slice(&eot);
    symbols.extend_from_slice(&eot);

    Burst {
        symbols,
        lead_in_len,
        superframes,
        eot_starts,
        eot_ctrl,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::FM_FAMILY;

    fn starts(p: &Profile, schedule: &[bool]) -> Vec<f64> {
        let mut t = 0.0;
        schedule
            .iter()
            .map(|&m| {
                let s = t;
                t += p.symbols_to_s(if m { p.l_sf_meta() } else { p.l_sf() });
                s
            })
            .collect()
    }

    #[test]
    fn meta_in_sf0_and_at_most_every_16_s() {
        for p in FM_FAMILY.profiles {
            let sched = meta_schedule(p, 200);
            assert!(sched[0]);
            let t = starts(p, &sched);
            let meta_t: Vec<f64> = t
                .iter()
                .zip(&sched)
                .filter(|(_, &m)| m)
                .map(|(&t, _)| t)
                .collect();
            for w in meta_t.windows(2) {
                assert!(
                    w[1] - w[0] <= META_EVERY_S + 1e-9,
                    "{}: gap {}",
                    p.name,
                    w[1] - w[0]
                );
            }
            // Not more often than needed: postponing any META by one SF
            // would break the 16 s bound.
            for w in meta_t.windows(2) {
                let next_sf_start = t.iter().find(|&&x| x > w[1]).copied();
                if let Some(ns) = next_sf_start {
                    assert!(ns - w[0] > META_EVERY_S - 1e-9, "{}", p.name);
                }
            }
            // The tail after the last META also respects the bound.
            let last = *meta_t.last().unwrap();
            assert!(t.last().unwrap() - last <= META_EVERY_S);
        }
    }

    #[test]
    fn padded_packet_count_fills_superframes() {
        let p = &FM_FAMILY.profiles[2];
        assert_eq!(p.n_cw(), 7);
        assert_eq!(padded_packet_count(p, 1), 7);
        assert_eq!(padded_packet_count(p, 7), 7);
        assert_eq!(padded_packet_count(p, 8), 14);
    }

    #[test]
    fn burst_layout_esi_and_flags() {
        let p = &FM_FAMILY.profiles[1];
        let n = p.n_cw();
        let packets: Vec<Vec<u8>> = (0..5 * n).map(|j| vec![j as u8; p.k_bytes()]).collect();
        let meta = vec![0u8; META_BYTES];
        let b = build_burst(
            p,
            &BurstContent {
                session_id: 0xCAFE,
                base_esi: 100,
                meta_payload: &meta,
                packets: &packets,
            },
        );
        assert_eq!(b.lead_in_len, p.lead_in_syms());
        assert_eq!(b.superframes.len(), 5);
        let sched = meta_schedule(p, 5);
        let mut pos = b.lead_in_len;
        for (i, sf) in b.superframes.iter().enumerate() {
            assert_eq!(sf.start, pos);
            assert_eq!(sf.ctrl.base_esi, 100 + (i * n) as u32);
            assert_eq!(sf.ctrl.sf_counter, i as u16);
            assert_eq!(sf.ctrl.has_flag(FLAG_META), sched[i]);
            assert_eq!(sf.ctrl.has_flag(FLAG_LAST_SF), i == 4);
            assert_eq!(sf.ctrl.session_id, 0xCAFE);
            pos += sf.map.len();
        }
        assert_eq!(b.eot_starts, [pos, pos + CTRL_SYMS]);
        assert_eq!(b.symbols.len(), pos + 2 * CTRL_SYMS);
        assert_eq!(b.eot_ctrl.base_esi, 100 + 5 * n as u32);
        assert!(b.eot_ctrl.has_flag(FLAG_EOT));
        assert_eq!(
            &b.symbols[pos..pos + CTRL_SYMS],
            &b.symbols[pos + CTRL_SYMS..]
        );
    }

    #[test]
    fn net_bit_rate_with_meta_is_below_without() {
        for p in FM_FAMILY.profiles {
            let (a, b) = (p.net_bit_rate(), net_bit_rate_with_meta(p));
            assert!(b < a && b > 0.75 * a, "{}: {b} vs {a}", p.name);
        }
    }
}
