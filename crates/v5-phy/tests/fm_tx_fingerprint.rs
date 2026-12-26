//! FM TX fingerprint: one fixed burst per FM profile, hashed at the symbol
//! level (CTRL, pilots, codewords, lead-in, EOT) and at the sample level
//! (pulse shaping, upconversion, level). The golden values were taken from
//! the FM TX before the channel family became a data type; any change to
//! the FM waveform fails here.
//!
//! Values are rounded before hashing (symbols to 2^-24, samples to 2^-15) so
//! that libm differences between platforms (last-bit sin/cos) do not move
//! the hash, while any real change of the waveform does.

use v5_phy::burst::{build_burst, BurstContent};
use v5_phy::codeword::META_BYTES;
use v5_phy::modulate::{modulate_symbols, TxOptions};
use v5_phy::pn::Xorshift64Star;
use v5_phy::profile::Profile;

/// FNV-1a 64 over a stream of i64.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn push(&mut self, v: i64) {
        for b in v.to_le_bytes() {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// (symbol hash, sample hash) of a two-superframe burst with pseudo-random
/// packets.
fn fingerprint(p: &Profile) -> (u64, u64) {
    let mut g = Xorshift64Star::from_state(0xF1A6 ^ p.index as u64);
    let packets: Vec<Vec<u8>> = (0..2 * p.n_cw())
        .map(|_| (0..p.k_bytes()).map(|_| g.next_u64() as u8).collect())
        .collect();
    let meta: Vec<u8> = (0..META_BYTES).map(|_| g.next_u64() as u8).collect();
    let burst = build_burst(
        p,
        &BurstContent {
            session_id: 0x1234,
            base_esi: 77,
            meta_payload: &meta,
            packets: &packets,
        },
    );
    let mut hs = Fnv::new();
    for s in &burst.symbols {
        hs.push((s.re * (1u64 << 24) as f64).round() as i64);
        hs.push((s.im * (1u64 << 24) as f64).round() as i64);
    }
    let samples = modulate_symbols(p, &burst.symbols, &TxOptions::default());
    let mut hx = Fnv::new();
    for &x in &samples {
        hx.push((x as f64 * (1u64 << 15) as f64).round() as i64);
    }
    (hs.0, hx.0)
}

#[test]
fn fm_bursts_are_unchanged() {
    let golden: [(&str, u64, u64); 24] = [
        ("ULTRA", 0x385ca91668ccb59c, 0xd0ff8ebedd7144cf),
        ("ROBUST", 0xab1ff30b9a810d5d, 0x900a6a095b8cfe07),
        ("NORMAL", 0x5908452bd034b372, 0x0daac448dbf91cf4),
        ("HIGH", 0xfdf482230f879f35, 0x6e433105df9b8a02),
        ("HIGH56", 0x30cad54549392aac, 0xa8feca481403d5c5),
        ("HIGH+", 0xe3e6754c566f5365, 0x930ff64acc0bb207),
        ("HIGH+56", 0x49e2e78f23c905ef, 0x9408842719454751),
        ("HIGH++", 0x3b4a963782bcf49f, 0x4281f2376849598b),
        ("TURBO+", 0xee49657ef85ba6a0, 0x8815d1a470093f9a),
        ("TURBO++", 0xf0f31eed4dee75e0, 0x81c91a0cc2e9bdba),
        ("INSANE+", 0xeaf44ff3189df83a, 0x9f20f971d9f358ad),
        ("INSANE++", 0x0668b936310fcbe7, 0x7bce875e11a25ca7),
        ("HIGH8", 0x5794a0bfebed3f71, 0x17512d58ffcbcebe),
        ("TURBO8", 0xfcd3118106889e2a, 0xd2e479b4a982e282),
        ("INSANE8", 0xf3e6e53a086bd929, 0x2a9c41c50e6ecf31),
        ("HIGH128", 0x83ff69ecb8ad301a, 0x1954c78d629621ff),
        ("HIGH256", 0x010e15be1c141abe, 0x16569e1d2209f6e7),
        ("TURBO128", 0xa2a9e4615685a0f7, 0x1b60fa1dbde6d70c),
        ("TURBO256", 0x7b30deca26c386b0, 0xa84954c276f9643f),
        ("INSANE128", 0x43329820b903e961, 0x7baebfdab7be3f77),
        ("INSANE256", 0xdc5c14cc732e620b, 0xb3ba257c221523de),
        ("HIGH4", 0x986a64d8cc4a2915, 0x63cfc811f08d0869),
        ("TURBO4", 0x71b9fb926db97fe4, 0xa2c6dcb00fee3ae7),
        ("INSANE4", 0xfdac99a32ae8887d, 0x6f977d14485b7b26),
    ];
    let profiles = v5_phy::FM_FAMILY.profiles;
    assert_eq!(profiles.len(), golden.len());
    for (p, &(name, sym, smp)) in profiles.iter().zip(&golden) {
        assert_eq!(p.name, name);
        let (s, x) = fingerprint(p);
        assert_eq!(s, sym, "{name}: symbols changed (0x{s:016x})");
        assert_eq!(x, smp, "{name}: samples changed (0x{x:016x})");
    }
}
