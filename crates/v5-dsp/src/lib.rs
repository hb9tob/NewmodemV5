//! Generic DSP building blocks for NewModem V5.
//!
//! This crate has no frame knowledge: it never defines a preamble, a pilot
//! layout, a control block or a profile table. The frame format lives in
//! `v5-phy`, which composes these primitives.
//!
//! Contents:
//! - modulation: [`constellation`] (QPSK, 8PSK, DVB-S2/S2X APSK),
//!   [`soft_demod`] (max-log LLRs), [`modulator`] / [`demodulator`]
//!   (RRC pulse shaping, passband up/down conversion, matched filter);
//! - coding: [`ldpc`] (WiMAX 802.16e N = 2304), [`interleaver`],
//!   [`scrambler`] (G3RUH), [`golay`] (24,12);
//! - filtering and resampling: [`rrc`], [`farrow`], [`streaming_dsp`]
//!   (polyphase resampler + NCO downmix + matched filter + decimation);
//! - equalisation and tracking: [`ffe`] (LS-trained fractionally spaced FFE),
//!   [`streaming_ffe`], [`pll`], [`timing_loop`], [`timing_tracker`];
//! - acquisition: [`acquisition`] (FFT matched filter on a caller-supplied
//!   template, CFO estimation);
//! - channel sounding: [`probe`] (test signal generators) and
//!   [`probe_analyze`] (their analysers).

pub mod acquisition;
pub mod constellation;
pub mod demodulator;
pub mod farrow;
pub mod ffe;
pub mod golay;
pub mod interleaver;
pub mod ldpc;
pub mod modulator;
pub mod pll;
pub mod probe;
pub mod probe_analyze;
pub mod profile_types;
pub mod rrc;
pub mod scrambler;
pub mod soft_demod;
pub mod streaming_dsp;
pub mod streaming_ffe;
pub mod timing_loop;
pub mod timing_tracker;
pub mod types;
