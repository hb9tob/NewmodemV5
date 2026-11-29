#!/usr/bin/env python3
"""
Measure a channel-simulator preset against its calibration targets.

  - one-hop magnitude response (multitone, low level, no noise): -3 dB
    band, slope 900 -> 2400 Hz;
  - two-tone IMD3 (1300 + 1500 Hz) at the level-sweep levels 0, -2, ...,
    -10 dB (0 dB = peak 0.9);
  - with --fit-clip: the TX clip level giving IMD3 = --imd3-target at the
    0 dB level (to be written into the preset).

Usage:
  python nbfm_preset_check.py [--preset hb9mm] [--fit-clip]
"""

import argparse
import copy

import numpy as np

import nbfm_channel_sim as sim

FS = sim.AUDIO_RATE
SWEEP_PEAK = 0.9
TONES = (1300.0, 1500.0)


def one_hop(x, p):
    return sim.fm_hop(x, p, sim.HopFilters(p), 0.0, 1)


def response(p):
    """Multitone 100-3500 Hz (20 Hz grid) at low level, gain per tone."""
    n = 2 * FS
    t = np.arange(n) / FS
    freqs = np.arange(100.0, 3501.0, 20.0)
    ph = np.random.RandomState(1).uniform(0, 2 * np.pi, len(freqs))
    x = sum(np.cos(2 * np.pi * f * t + q) for f, q in zip(freqs, ph))
    x *= 0.05 / np.max(np.abs(x))
    y = one_hop(x, p)
    a = FS // 2
    win = slice(a, a + FS)                # 1 s, 1 Hz bins
    X = np.abs(np.fft.rfft(x[win]))
    Y = np.abs(np.fft.rfft(y[win]))
    k = freqs.astype(int)
    g = 20 * np.log10(Y[k] / X[k])
    return freqs, g - g[np.argmin(np.abs(freqs - 900))]


def imd3_dbc(p, peak):
    n = 2 * FS
    t = np.arange(n) / FS
    x = peak / 2 * (np.cos(2 * np.pi * TONES[0] * t)
                    + np.cos(2 * np.pi * TONES[1] * t))
    y = one_hop(x, p)[FS // 2:FS // 2 + FS]
    Y = np.abs(np.fft.rfft(y))
    f_im = int(2 * TONES[0] - TONES[1])
    return 20 * np.log10(Y[f_im] / Y[int(TONES[0])])


def fit_clip(p, target):
    lo, hi = 0.2, 1.5                     # IMD3 falls as the clip rises
    q = copy.deepcopy(p)
    for _ in range(20):
        q["tx_clip"] = 0.5 * (lo + hi)
        if imd3_dbc(q, SWEEP_PEAK) > target:
            lo = q["tx_clip"]
        else:
            hi = q["tx_clip"]
    return 0.5 * (lo + hi)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--preset", default=sim.DEFAULT_PRESET)
    ap.add_argument("--fit-clip", action="store_true")
    ap.add_argument("--imd3-target", type=float, default=-15.0)
    args = ap.parse_args()
    p = copy.deepcopy(sim.PRESETS[args.preset])
    if args.fit_clip:
        p["tx_clip"] = fit_clip(p, args.imd3_target)
        print(f"fitted tx_clip = {p['tx_clip']:.4f}")

    f, g = response(p)
    above = f[g >= -3.0]
    print(f"preset {args.preset}: -3 dB band {above.min():.0f}-{above.max():.0f} Hz"
          f" (vs 900 Hz); gain at 2400 Hz {g[f == 2400][0]:+.1f} dB")
    for fr in (300, 400, 560, 700, 900, 1200, 1500, 1800, 2000, 2200, 2400,
               2600, 3000):
        print(f"  {fr:5d} Hz {g[f == fr][0]:+6.1f} dB")
    print("two-tone IMD3 (1300 + 1500 Hz):")
    for lvl in (0, -2, -4, -6, -8, -10):
        peak = SWEEP_PEAK * 10 ** (lvl / 20)
        print(f"  {lvl:+3d} dB (peak {peak:.3f}): {imd3_dbc(p, peak):+6.1f} dBc")


if __name__ == "__main__":
    main()
