//! Short frames of the connected mode (`docs/V5_CONNECTED_SPEC.md` section
//! 4): one QPSK 1/2 codeword behind 64 sync symbols, with pilots. This
//! module is the physical layer only: it carries [`ShortKind::k_bytes`]
//! bytes per frame and knows nothing of what they mean.
//!
//! ```text
//! | 64 sync | 32 data, 2 pilots | 32 data, 2 pilots | ...
//! ```
//!
//! The waveform of each kind is a [`Profile`] outside every family table:
//! pulse shaping, PN sequences and equaliser take it as any other.

use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::types::Complex64;

use crate::codeword::CwEncoder;
use crate::family::FamilyId;
use crate::modulate::{modulate_symbols, TxOptions};
use crate::pn::{pn_qpsk, FRAME_TAG, LEAD_IN_TAG, OPENING_TAG};
use crate::profile::Profile;

/// Sync symbols at the head of a short frame.
pub const SHORT_SYNC_SYMS: usize = 64;
/// Silence between two elements of different kinds (s).
pub const GAP_S: f64 = 0.020;

const fn waveform(index: u8, name: &'static str) -> Profile {
    Profile {
        family: FamilyId::Fm,
        index,
        name,
        constellation: ConstellationType::Qpsk,
        ldpc_rate: LdpcRate::R1_2,
        sps: 32,
        beta: 0.20,
        pilot_d: 32,
        pilot_p: 2,
        centre_hz: 1400.0,
    }
}

static WAVEFORM_S: Profile = waveform(0xF0, "SHORT-S");
static WAVEFORM_L: Profile = waveform(0xF1, "SHORT-L");

/// The two short frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortKind {
    /// LDPC N = 576, 36 bytes, 0.247 s.
    S,
    /// LDPC N = 2304, 144 bytes, 0.859 s.
    L,
}

impl ShortKind {
    pub const ALL: [ShortKind; 2] = [ShortKind::S, ShortKind::L];

    /// Waveform (its codeword length is the kind's, not the profile's).
    pub fn waveform(self) -> &'static Profile {
        match self {
            ShortKind::S => &WAVEFORM_S,
            ShortKind::L => &WAVEFORM_L,
        }
    }

    /// LDPC expansion factor (N = 24 z).
    pub(crate) fn ldpc_z(self) -> usize {
        match self {
            ShortKind::S => 24,
            ShortKind::L => 96,
        }
    }

    /// Bytes carried by one frame.
    pub fn k_bytes(self) -> usize {
        self.ldpc_z() * 12 / 8
    }

    /// Data symbols of one frame.
    pub fn data_syms(self) -> usize {
        self.ldpc_z() * 12
    }

    /// Symbols of one frame, sync and pilots included.
    pub fn len_syms(self) -> usize {
        let p = self.waveform();
        SHORT_SYNC_SYMS + self.data_syms() / p.pilot_d * (p.pilot_d + p.pilot_p)
    }

    /// Duration of one frame (s).
    pub fn duration_s(self) -> f64 {
        self.len_syms() as f64 / self.waveform().symbol_rate()
    }

    /// Position of pilot or data symbol `i` of the part after the sync.
    fn is_pilot(self, i: usize) -> bool {
        let p = self.waveform();
        i % (p.pilot_d + p.pilot_p) >= p.pilot_d
    }

    /// Positions of the data symbols, in codeword order.
    pub fn data_positions(self) -> Vec<usize> {
        (0..self.len_syms() - SHORT_SYNC_SYMS)
            .filter(|&i| !self.is_pilot(i))
            .map(|i| SHORT_SYNC_SYMS + i)
            .collect()
    }

    /// (position, value) of the sync and pilot symbols, by position.
    pub fn known(self) -> Vec<(isize, Complex64)> {
        let pilots = (0..self.len_syms() - SHORT_SYNC_SYMS)
            .filter(|&i| self.is_pilot(i))
            .map(|i| SHORT_SYNC_SYMS + i);
        let pos: Vec<usize> = (0..SHORT_SYNC_SYMS).chain(pilots).collect();
        let seq = pn_qpsk(self.waveform(), FRAME_TAG, pos.len(), 1.0);
        pos.into_iter().map(|n| n as isize).zip(seq).collect()
    }
}

/// Symbols of one frame carrying `bytes` (exactly `kind.k_bytes()`).
pub fn short_frame(kind: ShortKind, bytes: &[u8]) -> Vec<Complex64> {
    let mut out = vec![Complex64::new(0.0, 0.0); kind.len_syms()];
    for (n, v) in kind.known() {
        out[n as usize] = v;
    }
    let data = CwEncoder::short(kind).encode(bytes);
    for (n, v) in kind.data_positions().into_iter().zip(data) {
        out[n] = v;
    }
    out
}

/// Symbols of a transmission made of short frames only, all on one 1500 Bd
/// grid: `lead_in_s` of lead-in, the S frames `heads` back to back, then,
/// after the gap, the L frames `texts` back to back.
pub fn short_transmission(
    lead_in_s: f64,
    heads: &[impl AsRef<[u8]>],
    texts: &[Vec<u8>],
) -> Vec<Complex64> {
    let w = ShortKind::S.waveform();
    let syms = |s: f64| (s * w.symbol_rate()).round() as usize;
    let mut out = pn_qpsk(w, LEAD_IN_TAG, syms(lead_in_s), 1.0);
    for h in heads {
        out.extend(short_frame(ShortKind::S, h.as_ref()));
    }
    if !texts.is_empty() {
        out.extend(std::iter::repeat_n(Complex64::new(0.0, 0.0), syms(GAP_S)));
    }
    for t in texts {
        out.extend(short_frame(ShortKind::L, t));
    }
    out
}

/// `duration_s` of signal that carries nothing, sent ahead of a lead-in to
/// open a repeater, as 48 kHz real samples.
pub fn opening_samples(duration_s: f64, opts: &TxOptions) -> Vec<f32> {
    let w = ShortKind::S.waveform();
    let n = (duration_s * w.symbol_rate()).round() as usize;
    modulate_symbols(w, &pn_qpsk(w, OPENING_TAG, n, 1.0), opts)
}

/// [`short_transmission`] as 48 kHz real samples at the TX level of `opts`.
pub fn short_transmission_samples(
    lead_in_s: f64,
    heads: &[impl AsRef<[u8]>],
    texts: &[Vec<u8>],
    opts: &TxOptions,
) -> Vec<f32> {
    modulate_symbols(
        ShortKind::S.waveform(),
        &short_transmission(lead_in_s, heads, texts),
        opts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::family::{FM_FAMILY, QO100_FAMILY};

    #[test]
    fn geometry_from_the_spec() {
        let (s, l) = (ShortKind::S, ShortKind::L);
        assert_eq!((s.k_bytes(), s.data_syms(), s.len_syms()), (36, 288, 370));
        assert_eq!(
            (l.k_bytes(), l.data_syms(), l.len_syms()),
            (144, 1152, 1288)
        );
        assert!((s.duration_s() - 0.2467).abs() < 1e-3);
        assert!((l.duration_s() - 0.8587).abs() < 1e-3);
        for k in ShortKind::ALL {
            assert_eq!(k.waveform().symbol_rate(), 1500.0);
            assert_eq!(k.known().len() + k.data_syms(), k.len_syms());
            assert_eq!(k.data_positions().len(), k.data_syms());
        }
        // Last group: 32 data, then its 2 pilots end the frame.
        assert_eq!(s.known().last().unwrap().0, 369);
        assert_eq!(s.known()[64].0, 64 + 32);
    }

    #[test]
    fn indices_are_never_data_profiles() {
        for f in [&FM_FAMILY, &QO100_FAMILY] {
            assert!(f.profiles.iter().all(|p| p.index < 0xF0));
        }
        assert_eq!(ShortKind::S.waveform().index, 0xF0);
        assert_eq!(ShortKind::L.waveform().index, 0xF1);
    }

    #[test]
    fn frame_symbols_are_unit_qpsk() {
        for k in ShortKind::ALL {
            let f = short_frame(k, &vec![0x5A; k.k_bytes()]);
            assert_eq!(f.len(), k.len_syms());
            assert!(f.iter().all(|v| (v.norm() - 1.0).abs() < 1e-9));
        }
    }

    #[test]
    fn transmission_layout() {
        let t = short_transmission(0.1, &[[1; 36]], &[vec![2; 144], vec![3; 144]]);
        assert_eq!(t.len(), 150 + 370 + 30 + 2 * 1288);
        assert!(t[520..550].iter().all(|v| v.norm() == 0.0));
        assert_eq!(t[150..520], short_frame(ShortKind::S, &[1; 36])[..]);
        let two = short_transmission(0.0, &[[1; 36], [2; 36]], &[]);
        assert_eq!(two.len(), 740);
        assert_eq!(two[370..], short_frame(ShortKind::S, &[2; 36])[..]);
    }
}
