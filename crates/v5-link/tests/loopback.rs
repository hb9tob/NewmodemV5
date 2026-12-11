//! Symbol-level loopback for every profile: payload -> link layer -> PHY
//! burst symbols -> strip CTRL/pilots/padding with the SymbolMap -> hard
//! demap -> deinterleave -> LDPC -> descramble -> RaptorQ -> envelope ->
//! original payload. Ideal channel, no RX synchronisation involved.

use std::collections::HashMap;

use v5_dsp::constellation::qpsk_gray;
use v5_dsp::interleaver::{apply_permutation_f32, deinterleave_table};
use v5_dsp::ldpc::decoder::LdpcDecoder;
use v5_dsp::profile_types::{ConstellationType, LdpcRate};
use v5_dsp::scrambler::descramble;
use v5_dsp::types::Complex64;
use v5_framing::app_header::decode_meta_payload;
use v5_framing::payload_envelope::PayloadEnvelope;
use v5_framing::raptorq_codec::try_decode;
use v5_link::{prepare_burst, LinkTxOptions};
use v5_phy::build_burst;
use v5_phy::ctrl::{CtrlPayload, FLAG_EOT, FLAG_META};
use v5_phy::profile::{constellation_of, CTRL_SYMS, CTRL_SYNC_SYMS, LDPC_N};
use v5_phy::superframe::SymbolKind;
use v5_phy::FM_FAMILY;

struct HardDecoder {
    ct: ConstellationType,
    ldpc: LdpcDecoder,
    deinterleave: Vec<usize>,
}

impl HardDecoder {
    fn new(ct: ConstellationType, rate: LdpcRate) -> Self {
        let n = v5_dsp::interleaver::padded_cw_bits(LDPC_N, ct);
        Self {
            ct,
            ldpc: LdpcDecoder::new(rate, 20),
            deinterleave: deinterleave_table(n, ct),
        }
    }

    fn decode(&self, syms: &[Complex64]) -> Vec<u8> {
        let c = constellation_of(self.ct);
        let bits = c.symbols_to_bits(&c.slice_nearest(syms));
        let llr: Vec<f32> = bits
            .iter()
            .map(|&b| if b == 0 { 4.0 } else { -4.0 })
            .collect();
        let llr = apply_permutation_f32(&llr, &self.deinterleave);
        let (bytes, ok) = self.ldpc.decode_to_bytes(&llr[..LDPC_N]);
        assert!(ok, "LDPC did not converge on a clean codeword");
        descramble(&bytes)
    }
}

fn ctrl_at(symbols: &[Complex64], start: usize, r_out: f64) -> CtrlPayload {
    let q = qpsk_gray();
    let payload: Vec<Complex64> = symbols[start + CTRL_SYNC_SYMS..start + CTRL_SYMS]
        .iter()
        .map(|s| s / r_out)
        .collect();
    let bits = q.symbols_to_bits(&q.slice_nearest(&payload));
    let (c, corrected) = CtrlPayload::from_coded_bits(&bits).expect("CTRL decodes");
    assert_eq!(corrected, 0);
    c
}

#[test]
fn every_profile_round_trips_to_the_payload() {
    let meta_dec = HardDecoder::new(ConstellationType::Qpsk, LdpcRate::R1_2);
    for p in FM_FAMILY.profiles {
        let payload: Vec<u8> = (0..4000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 ^ p.index)
            .collect();
        let opts = LinkTxOptions {
            filename: "photo.avif".into(),
            callsign: "HB9TOB".into(),
            ..Default::default()
        };
        let prep = prepare_burst(p, &payload, &opts).unwrap();
        let burst = build_burst(p, &prep.content());
        let data_dec = HardDecoder::new(p.constellation, p.ldpc_rate);

        let mut packets: HashMap<u32, Vec<u8>> = HashMap::new();
        let mut header = None;
        for sf in &burst.superframes {
            let ctrl = ctrl_at(&burst.symbols, sf.start, p.r_out());
            assert_eq!(ctrl, sf.ctrl, "{}", p.name);
            assert_eq!(ctrl.session_id, prep.header.session_id as u16);
            let gather = |pos: Vec<usize>| -> Vec<Complex64> {
                pos.iter().map(|&n| burst.symbols[sf.start + n]).collect()
            };
            if ctrl.has_flag(FLAG_META) {
                let meta = meta_dec.decode(&gather(sf.map.meta_positions()));
                header = Some(decode_meta_payload(&meta).expect("AppHeader"));
            }
            for cw in 0..sf.map.n_data_cws() as u16 {
                let bytes = data_dec.decode(&gather(sf.map.data_positions(cw)));
                packets.insert(ctrl.base_esi + cw as u32, bytes);
            }
            // Every non-data symbol is accounted for by the map.
            let n_other = sf
                .map
                .positions(|k| !matches!(k, SymbolKind::Data { .. } | SymbolKind::Meta(_)))
                .len();
            assert_eq!(
                n_other + sf.map.n_data_cws() * p.cw_data_syms() + sf.map.meta_positions().len(),
                sf.map.len()
            );
        }
        let eot = ctrl_at(&burst.symbols, burst.eot_starts[0], p.r_out());
        assert!(eot.has_flag(FLAG_EOT));
        assert_eq!(eot.base_esi as usize, prep.packets.len());

        let header = header.expect("META in SF 0");
        assert_eq!(header, prep.header, "{}", p.name);
        assert_eq!(packets.len(), prep.packets.len());
        let envelope =
            try_decode(&packets, header.file_size, header.t_bytes as u16).expect("RaptorQ decodes");
        let env = PayloadEnvelope::decode(&envelope).expect("envelope");
        assert_eq!(env.content, payload, "{}", p.name);
        assert_eq!(env.callsign, "HB9TOB");
    }
}
