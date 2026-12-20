//! Modulation and coding vocabulary shared by every PHY built on this crate:
//! which constellation to map onto and which WiMAX 802.16e LDPC rate to
//! encode with. How a frame signals these choices is the PHY's business.

/// Constellation type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstellationType {
    Qpsk,
    Psk8,
    Apsk16,
    /// 32-APSK DVB-S2 (4+12+16).
    Apsk32,
    /// 64-APSK DVB-S2X (4+12+20+28).
    Apsk64,
    /// 128-APSK DVB-S2X (16+16+16+16+16+48).
    Apsk128,
    /// 256-APSK DVB-S2X (8 rings of 32).
    Apsk256,
}

impl ConstellationType {
    pub fn bits_per_sym(self) -> usize {
        match self {
            Self::Qpsk => 2,
            Self::Psk8 => 3,
            Self::Apsk16 => 4,
            Self::Apsk32 => 5,
            Self::Apsk64 => 6,
            Self::Apsk128 => 7,
            Self::Apsk256 => 8,
        }
    }
}

/// LDPC code rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LdpcRate {
    R1_2,
    R2_3,
    R3_4,
    /// 5/6 = 0.8333. IEEE 802.16e matrix (RPTU alist), k=1920, n=2304.
    R5_6,
}

impl LdpcRate {
    /// Numeric rate value.
    pub fn rate(self) -> f64 {
        match self {
            Self::R1_2 => 0.5,
            Self::R2_3 => 2.0 / 3.0,
            Self::R3_4 => 0.75,
            Self::R5_6 => 5.0 / 6.0,
        }
    }

    /// Info bits per codeword (N=2304).
    pub fn k(self) -> usize {
        match self {
            Self::R1_2 => 1152,
            Self::R2_3 => 1536,
            Self::R3_4 => 1728,
            Self::R5_6 => 1920,
        }
    }

    /// Codeword length.
    pub fn n(self) -> usize {
        2304
    }
}
