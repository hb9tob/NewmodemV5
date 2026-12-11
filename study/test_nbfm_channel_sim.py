#!/usr/bin/env python3
"""Unit tests of the QO-100 link of `nbfm_channel_sim.py`, one per
impairment. Run from the repository root with the bench's Python:

  python study/test_nbfm_channel_sim.py

The SSB taps are written by the sdr-dsp `ssb_taps` example (cargo is
called once, into a temporary directory).
"""

import os
import subprocess
import sys
import tempfile
import unittest

import numpy as np
from scipy.signal import hilbert, welch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import nbfm_channel_sim as sim  # noqa: E402

FS = sim.AUDIO_RATE
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def tone(f_hz, dur_s, fs=FS):
    return np.cos(2 * np.pi * f_hz * np.arange(int(dur_s * fs)) / fs)


def band_power(x, f_lo, f_hi, fs=FS):
    """Power of `x` between f_lo and f_hi (Hz)."""
    f, p = welch(x, fs, nperseg=1 << 14)
    m = (f >= f_lo) & (f <= f_hi)
    return float(np.sum(p[m]) * (f[1] - f[0]))


def inst_freq(x, fs=FS, seg_s=1.0):
    """Mean frequency of a real tone over consecutive `seg_s` segments
    (phase slope of the analytic signal): (centre times, Hz)."""
    ph = np.unwrap(np.angle(hilbert(x)))
    n = int(seg_s * fs)
    t, f = [], []
    for a in range(0, len(x) - n + 1, n):
        k = np.arange(n)
        slope = np.polyfit(k, ph[a:a + n], 1)[0]
        t.append((a + n / 2) / fs)
        f.append(slope * fs / (2 * np.pi))
    return np.array(t), np.array(f)


class Qo100Link(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        subprocess.run(
            ["cargo", "run", "-q", "-p", "sdr-dsp", "--example", "ssb_taps",
             "--", cls.tmp.name, "2700", "5500"],
            cwd=REPO, check=True)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def chan(self, **kw):
        return sim.Qo100Channel(taps_dir=self.tmp.name, **kw)

    def link(self, x, ch, snr_db=None, seed=1):
        return sim.qo100_link(x, ch, slice(0, len(x)), 0.0, snr_db, seed)

    def test_ssb_filter_is_unit_gain_in_band_and_rejects_outside(self):
        for f in (300.0, 1450.0, 2500.0):
            x = tone(f, 2.0)
            y, _ = self.link(x, self.chan())
            k = slice(FS // 2, -FS // 2)
            g = 10 * np.log10(np.mean(y[k] ** 2) / np.mean(x[k] ** 2))
            self.assertLess(abs(g), 0.1, f"{f} Hz: gain {g:.2f} dB")
        # Stop band: above 2700 + 300 Hz of transition; below 100 - 300 Hz
        # (a tone shifted to -500 Hz).
        for f, cfo in ((3300.0, 0.0), (200.0, -700.0)):
            x = tone(f, 2.0)
            y, _ = self.link(x, self.chan(cfo_hz=cfo))
            g = 10 * np.log10(np.mean(y[FS // 2:-FS // 2] ** 2) / 0.5)
            self.assertLess(g, -40.0, f"{f} Hz leaks at {g:.1f} dB")

    def test_measured_carrier_offset_and_drift(self):
        x = tone(1450.0, 20.0)
        y, _ = self.link(x, self.chan(cfo_hz=-280.0, cfo_rate_hz_s=0.3))
        t, f = inst_freq(y[FS:-FS])
        t += 1.0
        want = 1450.0 - 280.0 + 0.3 * t
        self.assertLess(np.max(np.abs(f - want)), 0.02, f - want)

    def test_shift_is_never_mirrored(self):
        # 200 Hz - 450 Hz = -250 Hz (past the -200 Hz stop edge of the
        # RX filter): lost, not folded back to +250 Hz.
        y, _ = self.link(tone(200.0, 3.0), self.chan(cfo_hz=-450.0))
        lost = 10 * np.log10(np.mean(y[FS:-FS] ** 2) / 0.5)
        self.assertLess(lost, -60.0, f"mirror at {lost:.1f} dB")
        # 1000 Hz + 120 Hz -> 1120 Hz, single line.
        y, _ = self.link(tone(1000.0, 3.0), self.chan(cfo_hz=120.0))
        self.assertGreater(band_power(y, 1110, 1130), 0.99 * band_power(y, 0, 24000))

    def test_rx_audio_shift_and_rx_bandwidth(self):
        x = tone(2000.0, 3.0)
        y, _ = self.link(x, self.chan(rx_shift_hz=1000.0, rx_bw_hz=5500))
        _, f = inst_freq(y[FS // 2:-FS // 2], seg_s=0.5)
        self.assertLess(np.max(np.abs(f - 3000.0)), 0.01)
        g = 10 * np.log10(np.mean(y[FS:-FS] ** 2) / 0.5)
        self.assertLess(abs(g), 0.1)
        # Same shift into the 2700 Hz RX filter: out of band.
        y, _ = self.link(x, self.chan(rx_shift_hz=1000.0))
        g = 10 * np.log10(np.mean(y[FS:-FS] ** 2) / 0.5)
        self.assertLess(g, -40.0)

    def test_measured_wiener_linewidth(self):
        rng = np.random.RandomState(3)
        fs = 200.0
        for lw in (0.3, 1.0, 3.0):
            th = sim.wiener_phase(int(4000 * fs), fs, lw, rng)
            # Phase diffusion: var(th(t + tau) - th(t)) = 2 pi lw tau.
            tau = int(0.5 * fs)
            d = th[tau:] - th[:-tau]
            lw_var = np.var(d) / (2 * np.pi * tau / fs)
            self.assertLess(abs(lw_var / lw - 1), 0.05, (lw, lw_var))
            # Lorentzian: half the power within +-lw/2 (measured FWHM).
            f, p = welch(np.exp(1j * th), fs, nperseg=int(fs / 0.01),
                         return_onesided=False)
            o = np.argsort(f)
            f, c = f[o], np.cumsum(p[o]) / np.sum(p)
            fwhm = np.interp(0.75, c, f) - np.interp(0.25, c, f)
            self.assertLess(abs(fwhm / lw - 1), 0.1, (lw, fwhm))

    def test_shaped_phase_noise_psd_matches_csv(self):
        path = os.path.join(self.tmp.name, "pn.csv")
        with open(path, "w", newline="") as f:
            f.write("offset_hz,dbc_hz\n# LNB + Pluto test table\n"
                    "10,-55\n100,-72\n1000,-85\n10000,-100\n20000,-110\n")
        table = sim.load_pn_csv(path)
        th = sim.shaped_phase(int(120 * FS), FS, table,
                              np.random.RandomState(4))
        f, p1 = welch(th, FS, nperseg=1 << 16)
        l_meas = 10 * np.log10(p1 / 2)            # one-sided -> L(f)
        df = f[1] - f[0]
        for fo in (10, 30, 100, 300, 1000, 3000, 10000, 20000):
            m = (f >= fo * 0.9) & (f <= fo * 1.1) & (f >= 8 * df)
            got = 10 * np.log10(np.mean(10 ** (l_meas[m] / 10)))
            want = 10 * np.log10(np.mean(10 ** (sim.pn_dbc(f[m], table) / 10)))
            self.assertLess(abs(got - want), 1.0, (fo, got, want))

    def test_awgn_snr_in_2700_hz(self):
        x = tone(1450.0, 20.0) * 0.3
        clean, _ = self.link(x, self.chan())
        noisy, got = self.link(x, self.chan(), snr_db=14.0, seed=5)
        self.assertLess(abs(got - 14.0), 0.1)
        n = noisy - clean
        f, p = welch(n, FS, nperseg=1 << 14)
        n0 = np.mean(p[(f > 500) & (f < 2300)])
        s = np.mean(clean ** 2)
        snr = 10 * np.log10(s / (n0 * 2700.0))
        self.assertLess(abs(snr - 14.0), 0.2, snr)
        # Noise confined to the RX band (100 .. 2700 Hz).
        self.assertLess(band_power(n, 3300, 24000), 1e-3 * band_power(n, 0, 24000))
        # Wider RX filter, same density: twice the band, ~+3 dB of noise.
        wide = self.chan(rx_bw_hz=5500)
        c2, _ = self.link(x, wide)
        n2, _ = self.link(x, wide, snr_db=14.0, seed=5)
        r = 10 * np.log10(np.mean((n2 - c2) ** 2) / np.mean(n ** 2))
        self.assertLess(abs(r - 10 * np.log10(5400 / 2600)), 0.3, r)

    def test_esn0_conversion(self):
        # Es/N0 at 2000 Bd: S/(N0 2700) = Es/N0 * 2000 / 2700.
        self.assertAlmostEqual(sim.snr_2700_from_esn0(10.0, 2000.0),
                               10.0 - 1.3033, places=3)
        self.assertAlmostEqual(sim.snr_2700_from_esn0(0.0, 2700.0), 0.0)

    def test_sfo_scales_the_timeline(self):
        x = tone(1500.0, 10.0)
        y = sim.apply_clock_drift(x, FS, drift_ppm=-150.0)
        _, f = inst_freq(y[FS:-FS])
        # Output time = input / (1 - d): frequency scaled by (1 - d).
        self.assertLess(np.max(np.abs(f - 1500.0 * (1 + 150e-6))), 0.01)


if __name__ == "__main__":
    unittest.main(verbosity=2)
