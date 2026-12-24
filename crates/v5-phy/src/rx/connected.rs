//! Receiver of a connected burst (`docs/V5_CONNECTED_SPEC.md` section 5).
//!
//! The S frame ahead of the burst gives its [`BurstPlan`], hence the length
//! and the CTRL of every superframe, and its own timing gives the start of
//! the first one. Each superframe is decoded on its own span of audio, as
//! soon as that is complete, by [`WindowDecoder`] with the template, grid
//! and CTRL of the plan. [`Place`] is only a prediction: the known symbols
//! of each superframe give its own timing and clock offset when they are
//! found near it, and these predict the next one.
//!
//! A connected receiver never searches for superframes: without the S frame
//! it does not know what it receives, and the sender asks again.

use crate::connected::{head_to_element_samples, BurstPlan, PlannedSf};
use crate::profile::CTRL_SYMS;
use crate::rx::short::ShortFrame;
use crate::rx::window::{
    KnownSf, SampleIndex, SfResult, WindowDecoder, WindowDiagnostics, WindowResult,
};
use v5_dsp::types::AUDIO_RATE;

/// Audio kept on each side of a superframe for its detection (s).
const MARGIN_S: f64 = 0.05;

/// Where a superframe starts, and the clock offset there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// Absolute sample position of the centre of CTRL sync symbol 0.
    pub start: f64,
    pub sfo_ppm: f64,
}

/// Decoder of one announced burst: precomputed tables only.
pub struct BurstDecoder {
    plan: BurstPlan,
    sfs: Vec<PlannedSf>,
    /// One decoder per superframe size: (codewords, decoder).
    decoders: Vec<(usize, WindowDecoder)>,
}

impl BurstDecoder {
    pub fn new(plan: BurstPlan) -> Self {
        let mut decoders: Vec<(usize, WindowDecoder)> = Vec::new();
        for &n in &plan.sizes {
            if decoders.iter().all(|d| d.0 != n) {
                let n_cw = u8::try_from(n).expect("codewords over one byte");
                decoders.push((n, WindowDecoder::connected(plan.profile, n_cw)));
            }
        }
        Self {
            sfs: plan.superframes(),
            plan,
            decoders,
        }
    }

    pub fn plan(&self) -> &BurstPlan {
        &self.plan
    }

    fn period(&self, sfo_ppm: f64) -> f64 {
        self.plan.profile.sps as f64 * (1.0 + sfo_ppm * 1e-6)
    }

    /// Place of superframe 0 after the S frame `head`.
    pub fn first(&self, head: &ShortFrame) -> Place {
        let d = head_to_element_samples(self.plan.profile);
        Place {
            start: head.start + d * (1.0 + head.sfo_ppm * 1e-6),
            sfo_ppm: head.sfo_ppm,
        }
    }

    /// Place of superframe `i + 1`, from the place of superframe `i` and
    /// what was decoded there.
    pub fn next(&self, i: usize, at: Place, sf: Option<&SfResult>) -> Place {
        let at = sf.map_or(at, |s| Place {
            start: s.start,
            sfo_ppm: s.sfo_ppm,
        });
        Place {
            start: at.start + self.sfs[i].len as f64 * self.period(at.sfo_ppm),
            ..at
        }
    }

    /// Stream position from which superframe `i`, placed at `at`, can be
    /// decoded: its last symbol and the filters behind it are received.
    pub fn ready_at(&self, i: usize, at: Place) -> SampleIndex {
        let n = self.plan.sizes[i];
        (at.start + self.decoder(n).reach_samples(at.sfo_ppm)).ceil() as SampleIndex
    }

    fn decoder(&self, n: usize) -> &WindowDecoder {
        let d = self.decoders.iter().find(|d| d.0 == n);
        &d.expect("a decoder per size").1
    }

    /// Superframe `i`, placed at `at`, from `samples` (first one = stream
    /// sample `t0`). `known`: codewords of it decoded earlier. Empty when
    /// something else is there, `partial` when it leaves the window.
    pub fn decode(
        &self,
        i: usize,
        samples: &[f32],
        t0: SampleIndex,
        at: Place,
        known: Option<&KnownSf>,
    ) -> WindowResult {
        let margin = MARGIN_S * AUDIO_RATE as f64;
        let start = at.start - t0 as f64;
        let end = start + self.sfs[i].len as f64 * self.period(at.sfo_ppm) + margin;
        let a = (start - margin).max(0.0) as usize;
        let b = (end.max(0.0) as usize).min(samples.len());
        let mut diagnostics = WindowDiagnostics::default();
        // Not even a CTRL block there.
        let min_len = CTRL_SYMS * self.plan.profile.sps;
        if a + min_len > b {
            return WindowResult::default();
        }
        let sf = self.decoder(self.plan.sizes[i]).decode_announced(
            &samples[a..b],
            start - a as f64,
            at.sfo_ppm,
            &self.sfs[i].ctrl,
            known,
            &mut diagnostics,
        );
        WindowResult {
            sfs: sf
                .map(|sf| SfResult {
                    start: sf.start + (t0 + a as u64) as f64,
                    ..sf
                })
                .into_iter()
                .collect(),
            diagnostics,
        }
    }

    /// The whole burst behind `head`, from samples that hold it all.
    pub fn decode_all(&self, samples: &[f32], t0: SampleIndex, head: &ShortFrame) -> Vec<SfResult> {
        let mut at = self.first(head);
        let mut out = Vec::with_capacity(self.sfs.len());
        for i in 0..self.sfs.len() {
            let sf = self.decode(i, samples, t0, at, None).sfs.pop();
            at = self.next(i, at, sf.as_ref().filter(|s| !s.partial));
            out.extend(sf);
        }
        out
    }
}
