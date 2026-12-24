//! QO-100 narrowband transponder band plan (AMSAT-DL, December 2020) and the
//! rule of this program: in the QO-100 family the modem transmits only in the
//! digimodes (2.7 kHz) segment or the mixed-modes segment, voice only in the
//! SSB segments or the mixed-modes one, and nothing near the beacons, the
//! multimedia (HSmodem) beacon and broadcast/emergency. Frequencies are downlink (sky) frequencies; the uplink
//! is sky + shift.

use crate::settings::Settings;
use serde::Serialize;
use v5_phy::FamilyId;

/// What a band-plan segment is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Beacon,
    Cw,
    NarrowDigi,
    Digi,
    Ssb,
    Reserved,
    Mixed,
}

impl SegmentKind {
    const fn modem(self) -> bool {
        matches!(self, SegmentKind::Digi | SegmentKind::Mixed)
    }

    const fn voice(self) -> bool {
        matches!(self, SegmentKind::Ssb | SegmentKind::Mixed)
    }
}

/// What is to be transmitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxUse {
    Modem,
    Voice,
    /// CW carrier to set the uplink level, wherever one of the others may go.
    Tune,
}

/// One segment of the band plan, downlink Hz.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Segment {
    pub lo_hz: u64,
    pub hi_hz: u64,
    pub kind: SegmentKind,
    /// Name shown to the operator (French).
    pub name: &'static str,
    /// The modem may transmit in it.
    pub modem: bool,
    /// Voice may be transmitted in it.
    pub voice: bool,
}

impl Segment {
    fn open_to(&self, what: TxUse) -> bool {
        match what {
            TxUse::Modem => self.modem,
            TxUse::Voice => self.voice,
            TxUse::Tune => self.modem || self.voice,
        }
    }
}

const fn seg(lo_hz: u64, hi_hz: u64, kind: SegmentKind, name: &'static str) -> Segment {
    Segment {
        lo_hz,
        hi_hz,
        kind,
        name,
        modem: kind.modem(),
        voice: kind.voice(),
    }
}

/// The NB transponder, lower to upper beacon. AMSAT-DL plan of December
/// 2020, with the broadcast/emergency frequencies (10489.855 / .860) and
/// the multimedia HSmodem beacon (10489.9935) taken out of the mixed
/// segment.
pub const BAND_PLAN: [Segment; 11] = [
    seg(
        10_489_500_000,
        10_489_505_000,
        SegmentKind::Beacon,
        "balise basse",
    ),
    seg(10_489_505_000, 10_489_540_000, SegmentKind::Cw, "CW"),
    seg(
        10_489_540_000,
        10_489_580_000,
        SegmentKind::NarrowDigi,
        "digimodes 500 Hz",
    ),
    seg(
        10_489_580_000,
        10_489_650_000,
        SegmentKind::Digi,
        "digimodes",
    ),
    seg(
        10_489_650_000,
        10_489_745_000,
        SegmentKind::Ssb,
        "SSB (phonie)",
    ),
    seg(
        10_489_745_000,
        10_489_755_000,
        SegmentKind::Beacon,
        "balise BPSK",
    ),
    seg(
        10_489_755_000,
        10_489_850_000,
        SegmentKind::Ssb,
        "SSB (phonie)",
    ),
    seg(
        10_489_850_000,
        10_489_865_000,
        SegmentKind::Reserved,
        "broadcast / urgence",
    ),
    seg(10_489_865_000, 10_489_990_000, SegmentKind::Mixed, "mixed"),
    seg(
        10_489_990_000,
        10_489_995_000,
        SegmentKind::Reserved,
        "balise HSmodem",
    ),
    seg(
        10_489_995_000,
        10_490_000_000,
        SegmentKind::Beacon,
        "balise haute",
    ),
];

/// Band a transmission occupies above the dialed (USB) frequency: the
/// widest QO-100 profile reaches 2880 Hz (spec section 2.2) and the tune
/// carrier sits at the dial.
pub const TX_CHANNEL_HZ: u64 = 3_000;

fn mhz(hz: u64) -> String {
    format!("{:.3}", hz as f64 / 1e6).replace('.', ",")
}

fn zone_at(hz: u64) -> &'static str {
    BAND_PLAN
        .iter()
        .find(|s| s.lo_hz <= hz && hz < s.hi_hz)
        .map_or("hors transpondeur", |s| s.name)
}

/// Why a transmission dialed at `sky_hz` (downlink, USB) is refused, or
/// `None` when the whole channel lies in a segment open to it.
pub fn tx_refusal(sky_hz: u64, what: TxUse) -> Option<String> {
    let top = sky_hz + TX_CHANNEL_HZ;
    let open = BAND_PLAN
        .iter()
        .any(|s| s.open_to(what) && s.lo_hz <= sky_hz && top <= s.hi_hz);
    if open {
        return None;
    }
    let (lo, hi) = (zone_at(sky_hz), zone_at(top - 1));
    let zone = if lo == hi {
        lo.to_string()
    } else {
        format!("{lo} / {hi}")
    };
    let allowed: Vec<String> = BAND_PLAN
        .iter()
        .filter(|s| s.open_to(what))
        .map(|s| format!("{}–{}", mhz(s.lo_hz), mhz(s.hi_hz - TX_CHANNEL_HZ)))
        .collect();
    Some(format!(
        "TX interdite ici : {zone}. Permis : {} MHz.",
        allowed.join(" ou ")
    ))
}

fn extra_f64(cfg: &sdr_core::SdrConfig, key: &str) -> Option<f64> {
    cfg.backend_extras.get(key).and_then(|v| v.as_f64())
}

/// Downlink frequency the station transmits on, when the modem knows it: the
/// uplink of an SDR TX minus the shift, else the dial of an SDR RX (sky =
/// IF + LNB LO). `None` with sound cards only (the transceiver's frequency
/// is not known here).
pub fn station_tx_sky_hz(cfg: &Settings, tx_device: &str) -> Option<u64> {
    if let Some((backend, id)) = crate::sdr_registry::parse_composite_name(tx_device) {
        let sdr = cfg.sdr_config_for(backend.id(), id);
        let sky = sdr.tx_freq_hz as f64 - extra_f64(&sdr, "tx_rx_shift_hz").unwrap_or(0.0);
        return (sky > 0.0).then_some(sky.round() as u64);
    }
    let (backend, id) = crate::sdr_registry::parse_composite_name(&cfg.channel.rx_device)?;
    let sdr = cfg.sdr_config_for(backend.id(), id);
    let lnb = sdr
        .backend_extras
        .get("lnb_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let lo = if lnb {
        extra_f64(&sdr, "lnb_lo_hz").unwrap_or(0.0)
    } else {
        0.0
    };
    Some((sdr.rx_freq_hz as f64 + lo).round() as u64)
}

/// Refuse a QO-100 transmission outside the segments open to it.
/// Other families, and a QO-100 station whose TX frequency is unknown, pass.
pub fn check_station_tx(cfg: &Settings, tx_device: &str, what: TxUse) -> Result<(), String> {
    if cfg.channel_family != FamilyId::Qo100 {
        return Ok(());
    }
    match station_tx_sky_hz(cfg, tx_device).and_then(|sky| tx_refusal(sky, what)) {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_is_contiguous_from_beacon_to_beacon() {
        assert_eq!(BAND_PLAN[0].lo_hz, 10_489_500_000);
        assert_eq!(BAND_PLAN[BAND_PLAN.len() - 1].hi_hz, 10_490_000_000);
        for w in BAND_PLAN.windows(2) {
            assert_eq!(w[0].hi_hz, w[1].lo_hz, "{} -> {}", w[0].name, w[1].name);
            assert!(w[0].lo_hz < w[0].hi_hz);
        }
    }

    #[test]
    fn open_only_in_digimodes_and_mixed() {
        assert_eq!(tx_refusal(10_489_600_000, TxUse::Modem), None);
        assert_eq!(tx_refusal(10_489_580_000, TxUse::Modem), None);
        assert_eq!(tx_refusal(10_489_647_000, TxUse::Modem), None);
        assert_eq!(tx_refusal(10_489_900_000, TxUse::Modem), None);
        assert_eq!(tx_refusal(10_489_865_000, TxUse::Modem), None);
        assert_eq!(tx_refusal(10_489_987_000, TxUse::Modem), None);
    }

    #[test]
    fn refused_near_beacons_voice_and_reserved() {
        for (hz, zone) in [
            (10_489_502_000, "balise basse"),
            (10_489_520_000, "CW"),
            (10_489_560_000, "digimodes 500 Hz"),
            (10_489_700_000, "SSB (phonie)"),
            (10_489_750_000, "balise BPSK"),
            (10_489_800_000, "SSB (phonie)"),
            (10_489_860_000, "broadcast / urgence"),
            (10_489_992_000, "balise HSmodem"),
            (10_489_998_000, "balise haute"),
            (10_489_000_000, "hors transpondeur"),
        ] {
            let r = tx_refusal(hz, TxUse::Modem).unwrap_or_default();
            assert!(r.contains(zone), "{hz}: {r}");
        }
    }

    #[test]
    fn voice_goes_in_the_ssb_and_mixed_segments() {
        for hz in [
            10_489_650_000,
            10_489_742_000,
            10_489_755_000,
            10_489_847_000,
            10_489_900_000,
        ] {
            assert_eq!(tx_refusal(hz, TxUse::Voice), None, "{hz}");
            assert_eq!(tx_refusal(hz, TxUse::Tune), None, "{hz}");
        }
        for hz in [
            10_489_502_000,
            10_489_520_000,
            10_489_560_000,
            10_489_600_000,
            10_489_743_000,
            10_489_750_000,
            10_489_848_000,
            10_489_855_000,
            10_489_860_000,
            10_489_988_000,
        ] {
            assert!(tx_refusal(hz, TxUse::Voice).is_some(), "{hz}");
        }
        assert_eq!(tx_refusal(10_489_600_000, TxUse::Tune), None);
        assert!(tx_refusal(10_489_750_000, TxUse::Tune).is_some());
    }

    #[test]
    fn whole_channel_must_fit() {
        // Dial inside digimodes but the channel runs into SSB.
        let r = tx_refusal(10_489_648_000, TxUse::Modem).unwrap();
        assert!(r.contains("digimodes / SSB (phonie)"), "{r}");
        // Dial in mixed, channel reaching the HSmodem beacon.
        assert!(tx_refusal(10_489_988_000, TxUse::Modem).is_some());
    }

    #[test]
    fn refusal_names_the_open_ranges() {
        let r = tx_refusal(10_489_700_000, TxUse::Modem).unwrap();
        assert!(r.contains("10489,580–10489,647"), "{r}");
        assert!(r.contains("10489,865–10489,987"), "{r}");
    }

    #[test]
    fn fm_family_is_never_checked() {
        let s = Settings::default();
        assert_eq!(check_station_tx(&s, "Line out", TxUse::Voice), Ok(()));
    }
}
