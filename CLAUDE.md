## Hard rules
1. No legacy remnants. Never port code, names, constants or comments tied to the
   legacy frame (preamble families, Golay markers, V3/V4 headers, turbo gate,
   rx_v2, fmt_version < 5). If a reused DSP file mentions them, delete the mention.
2. No switches. No feature flags, no env-var toggles (e.g. TURBO_GATED), no
   `legacy`/`v3`/`v4` branches, no "experimental" modes kept alive behind a bool,
   no dead code kept "for reference". One implementation per job. Parameters
   that belong to the physics (profile, channel family) are data, not switches.
   Single exception: the `sdrplay` cargo feature of the GUI (on by default),
   turned off only by the Flatpak manifest, because the closed SDRplay SDK
   headers cannot be in the Flatpak build. No other feature of this kind.
3. Layered architecture, no cycles:
   v5-dsp (generic DSP, no frame knowledge)
     <- v5-phy (physical layer only: frame format, TX builder, RX window
        decoder; takes codeword payloads and ESIs)
   v5-framing (payload envelope, AppHeader, RaptorQ)  [frame-agnostic]
     v5-phy and v5-framing never import each other.
     <- v5-link (joins them: payload -> packets + AppHeader -> PHY burst)
     <- v5-arq (connected-mode state machine: no audio, no clock, no IO)
     <- v5-worker (streaming orchestration, session store, events)
     <- cli / gui / tnc.  IO crates (audio, SDR) are leaves used by the
        worker; v5-host (TCP host ports) is a leaf used by the tnc.
   A lower crate never imports a higher one.
4. Reuse DSP, don't rewrite it: RRC, Farrow/polyphase resampler, FFE, LDPC,
   interleaver, constellations, soft demod, scrambler, Kalman-RTS, FFT
   correlation. Improve in place if needed; never fork a second copy.
5. Stateless RX windows: each analysis window is decoded from scratch;
   cross-window state is limited to the session store (decoded CWs by ESI) and
   a SFO/CFO prior used as a hint, never as a hard commitment.
6. Thresholds are relative (peak vs. sidelobe/median statistics), never absolute
   energy fractions.
7. English for code, comments, identifiers, commits. French only for strings
   shown to end users in the GUI.
8. Every DSP module ships unit tests; every PHY feature ships a test that runs
   TX -> channel simulator -> RX. `cargo test --workspace` and
   `cargo clippy --workspace -- -D warnings` are long: they are required
   before a release only. Between releases, build the crates touched and
   run their own tests; ask the user before running the full suite.
9. Performance budget: RX must run at <= 0.5x realtime on a Raspberry Pi 4
   (aarch64, release-fast profile) for the most expensive profile.
10. Small commits, one concern each. Update docs/V5_FRAME_SPEC.md only when
    asked, and docs/CHANGELOG-dev.md at each step.
11. The frame format is specified in docs/V5_FRAME_SPEC.md, and what
    connected mode adds to it in docs/V5_CONNECTED_SPEC.md. These files are
    the single source of truth. If code and spec disagree, stop and ask; do
    not improvise.
