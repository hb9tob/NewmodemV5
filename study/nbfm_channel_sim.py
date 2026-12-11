#!/usr/bin/env python3
"""
NBFM amateur channel simulator (GNU Radio IF chain + scipy audio stages).

One hop (a transceiver TX followed by a transceiver RX):

  audio_in -> CTCSS high-pass (300 Hz)
           -> pre-emphasis 6 dB/oct (PM, tau 750 us, normalised at 1 kHz)
           -> TX limiter (hard clip; the clip level is the peak deviation)
           -> splatter low-pass
           -> FM modulator (+-2.5 kHz at the clip level)       [GNU Radio]
           -> RF multipath echoes (first hop only)              [numpy]
           -> carrier gate (dropouts) + complex IF noise        [GNU Radio]
           -> IF channel filter                                 [GNU Radio]
           -> FM discriminator                                  [GNU Radio]
           -> de-emphasis (exact inverse of the pre-emphasis)
           -> RX audio response (minimum-phase FIR)
           -> audio_out

A repeater is two hops (`--hops 2`): user TX -> repeater RX, repeater TX
-> user RX. RF multipath (`--multipath`) is applied on the first hop only
(user TX -> repeater RX, the uplink of a station out of line of sight of
the repeater): echoes of the FM signal itself, each with a delay (us), a
level relative to the direct path (dB) and a Doppler (Hz) that rotates
its phase, so the interference pattern sweeps through the channel.
Clock drift (TX soundcard vs RX soundcard) is end to end and
applied once after the last hop.

The channel physics are data: a preset (PRESETS) holds every constant of
the chain. The "hb9mm" preset reproduces, for one hop, the end-to-end
envelope measured through the HB9MM repeater: -3 dB band ~560-2200 Hz,
gentle -5 dB slope from 900 to 2400 Hz, and TX clipping that brings the
two-tone IMD3 to -15 dBc at the top level of the level sweep (0 dB =
peak 0.9). `study/nbfm_preset_check.py` measures those figures.

QO-100 family (`--family qo100`): a linear SSB (USB) link instead of the
FM hops, on the 48 kHz real TX audio:

  audio_in -> TX SSB filter: the Pluto TX analytic band-pass
              (sdr-dsp `ssb_tx_analytic_taps`, 2700 Hz), x2 so that
              Re{z} = audio in the passband
           -> carrier offset: cfo_hz + cfo_rate_hz_s * (t - burst start),
              plus phase noise (Wiener, Lorentzian linewidth_hz; plus an
              optional PSD-shaped part from a CSV offset_hz,dBc/Hz),
              all applied as exp(j phi) on the analytic signal: the SSB
              spectrum is shifted, never mirrored
           -> RX audio shift rx_shift_hz (shift of the whole analytic
              signal, Pluto RX tuned off the audio centre)
           -> complex AWGN
           -> RX filter: the same analytic band-pass, rx_bw_hz wide
              (100 Hz .. rx_bw_hz, 300 Hz transitions), real part out:
              energy pushed below -200 Hz is lost, as on the Pluto USB
              receiver; between -200 and +100 Hz the transition lets part
              of it through, folded to positive frequencies by Re{}
           -> clock drift (SFO), as for FM
           -> audio_out

The taps come from Rust (`cargo run -p sdr-dsp --example ssb_taps --
DIR 2700 <rx_bw>`), read from `--ssb-taps-dir`: one tap design, no copy.
Noise: `--snr-db` is the SNR in 2.7 kHz, S / (N0 * 2700 Hz), with S the
received burst power and N0 the one-sided noise density of the output
audio; `--esn0-db` with `--symbol-rate` sets Es/N0 instead
(SNR_2700 = Es/N0 * Rs / 2700).

Timeline of the output (seconds, before drift):
  [start delay: carrier + IF noise (QO-100: noise)][prefix][prefix gap][burst]
`--info-json` writes the landmarks (also after drift) for the bench.

Usage:
  python nbfm_channel_sim.py in.wav out.wav --snr-db 20 --seed 1
  python nbfm_channel_sim.py in.wav out.wav --family qo100 \\
      --ssb-taps-dir target/ssb-taps --cfo-hz -280 --cfo-rate-hz-s 0.3 \\
      --linewidth-hz 1 --snr-db 14
"""

import argparse
import json
import math
import os
from dataclasses import dataclass

import numpy as np
import wave
from gnuradio import gr, blocks, analog, filter as gr_filter
from scipy.fft import irfft, next_fast_len, rfft, rfftfreq
from scipy.signal import (bilinear, butter, firwin2, lfilter, minimum_phase,
                          oaconvolve, resample_poly, sosfilt, sosfreqz)

AUDIO_RATE = 48000
IF_INTERP = 2                    # IF rate = 96 kHz: Carson BW ~11 kHz
IF_RATE = AUDIO_RATE * IF_INTERP

PRESETS = {
    "hb9mm": {
        "fm_dev_hz": 2500.0,         # peak deviation at the clip level
        "emph_tau_s": 750e-6,        # 6 dB/oct from 212 Hz (PM-equivalent)
        "emph_hf_hz": 3500.0,        # upper shelf of the pre-emphasis
        "ctcss_hpf_hz": 300.0,
        "ctcss_hpf_order": 6,
        # TX limiter level after pre-emphasis (input full scale = 1.0).
        # Fitted by `nbfm_preset_check.py --fit-clip`: two tones 1300 +
        # 1500 Hz at peak 0.9 -> IMD3 -15 dBc at the output (-20 dBc at
        # -2 dB, -33 dBc at -4 dB, clean below).
        "tx_clip": 0.66,
        "splatter_lpf_hz": 3000.0,
        "splatter_lpf_order": 4,
        "if_chan_bw_hz": 6000.0,     # one-sided, 12.5 kHz channel
        # One-hop end-to-end magnitude target (dB vs 900 Hz). The RX
        # response FIR is this target divided by the CTCSS and splatter
        # filters; the emphasis pair cancels.
        "response_db": [
            (0, -60), (150, -45), (250, -28), (300, -18), (400, -9),
            (500, -4.6), (560, -3.0), (650, -1.6), (800, -0.3), (900, 0.0),
            (1200, -0.5), (1500, -1.2), (1800, -2.0), (2000, -2.4),
            (2200, -3.0), (2400, -5.0), (2600, -9.0), (2800, -15.0),
            (3000, -22.0), (3500, -40.0), (4500, -60.0), (24000, -60.0),
        ],
        "response_taps": 1023,
        "post_gain_db": -6.5,        # fixed gain of the acquisition chain
    },
}
DEFAULT_PRESET = "hb9mm"

# Static soundcard clock offset (ppm) and optional thermal wander.
DRIFT_PPM = 0.0
DRIFT_THERMAL_PPM = 0.0
DRIFT_THERMAL_PERIOD_S = 120.0

# Random TX->RX start delay (carrier + IF noise only) when not given.
START_DELAY_MIN_S = 2.0
START_DELAY_MAX_S = 5.0

# SNR calibration: segment of the burst used and bisection bounds.
SNR_CAL_SEGMENT_S = 4.0
SNR_CAL_ITERS = 14


def load_wav(path):
    with wave.open(path, "r") as wf:
        nch = wf.getnchannels()
        sw = wf.getsampwidth()
        sr = wf.getframerate()
        raw = wf.readframes(wf.getnframes())
    if sw != 2:
        raise ValueError(f"unsupported sample width: {sw * 8} bits")
    s = np.frombuffer(raw, dtype=np.int16).astype(np.float64) / 32768.0
    if nch == 2:
        s = s[::2]
    return s, sr


def load_wav_48k(path):
    """Load any 16-bit WAV as mono float at AUDIO_RATE."""
    x, sr = load_wav(path)
    if sr != AUDIO_RATE:
        g = math.gcd(AUDIO_RATE, sr)
        x = resample_poly(x, AUDIO_RATE // g, sr // g)
    return x


def write_wav(path, samples, sr):
    s = np.clip(np.round(samples * 32767.0), -32768, 32767).astype(np.int16)
    with wave.open(path, "w") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(s.tobytes())


# ---------------------------------------------------------------- filters

class HopFilters:
    """Audio-rate filters of one hop, derived from a preset."""

    def __init__(self, p):
        fs = AUDIO_RATE
        self.hpf = butter(p["ctcss_hpf_order"], p["ctcss_hpf_hz"], "highpass",
                          fs=fs, output="sos")
        self.splatter = butter(p["splatter_lpf_order"], p["splatter_lpf_hz"],
                               "lowpass", fs=fs, output="sos")
        # Pre-emphasis H(s) = (1 + s tau1) / (1 + s tau2), unit gain at 1 kHz.
        tau1 = p["emph_tau_s"]
        tau2 = 1.0 / (2 * np.pi * p["emph_hf_hz"])
        b, a = bilinear([tau1, 1.0], [tau2, 1.0], fs=fs)
        w = 2 * np.pi * 1000.0 / fs
        z = np.exp(-1j * w * np.arange(len(b)))
        g = abs(np.dot(b, z) / np.dot(a, z))
        self.pre_b, self.pre_a = b / g, a
        self.de_b, self.de_a = a * g, b       # exact inverse
        self.rx_fir = self._rx_response(p)

    def _rx_response(self, p):
        """Minimum-phase FIR: target response / (CTCSS HPF x splatter)."""
        fs = AUDIO_RATE
        f = np.linspace(0, fs / 2, 4097)
        tf, td = zip(*p["response_db"])
        target = np.interp(f, tf, td)
        _, h_hpf = sosfreqz(self.hpf, worN=f, fs=fs)
        _, h_spl = sosfreqz(self.splatter, worN=f, fs=fs)
        chain = 20 * np.log10(np.abs(h_hpf * h_spl) + 1e-12)
        s_db = np.clip(target - chain, -60.0, 6.0)
        # minimum_phase (homomorphic) takes the square root of the
        # magnitude: design the linear-phase prototype on |S|^2.
        n = 2 * p["response_taps"] - 1
        proto = firwin2(n, f, 10 ** (2 * s_db / 20), fs=fs)
        return minimum_phase(proto, method="homomorphic")

    def tx_audio(self, x, clip):
        x = sosfilt(self.hpf, x)
        x = lfilter(self.pre_b, self.pre_a, x)
        x = np.clip(x, -clip, clip)
        return sosfilt(self.splatter, x)

    def rx_audio(self, y):
        y = lfilter(self.de_b, self.de_a, y)
        return np.convolve(y, self.rx_fir)[:len(y)]


def apply_multipath(z, echoes, seed):
    """Add RF echoes to the complex IF signal `z` (direct path unchanged).

    `echoes`: list of (delay_us, rel_db, doppler_hz). Echo k is
    a_k exp(j (2 pi fd_k t + phi_k)) z(t - tau_k), with a fractional delay
    applied in the frequency domain and a random start phase phi_k
    (from `seed`).
    """
    if not echoes:
        return z
    rng = np.random.RandomState(seed)
    n = len(z)
    nfft = 1 << (n - 1).bit_length()
    spec = np.fft.fft(z, nfft)
    f = np.fft.fftfreq(nfft, 1.0 / IF_RATE)
    t = np.arange(n) / IF_RATE
    out = z.astype(np.complex128)
    for delay_us, rel_db, doppler_hz in echoes:
        late = np.fft.ifft(spec * np.exp(-2j * np.pi * f * delay_us * 1e-6))[:n]
        phi = rng.uniform(0.0, 2 * np.pi)
        out += (10 ** (rel_db / 20.0)) * np.exp(
            1j * (2 * np.pi * doppler_hz * t + phi)) * late
    return out.astype(np.complex64)


def fm_if_stage(x, p, if_noise, noise_seed, carrier_env=None, echoes=None):
    """FM modulate, add echoes, gate, add IF noise, channel-filter,
    discriminate.

    `x` is TX audio after the limiter (|x| <= clip -> peak deviation).
    Returns audio at AUDIO_RATE, scaled back to the input scale.
    """
    clip = p["tx_clip"]
    dev = p["fm_dev_hz"]
    x_if = resample_poly(x, IF_INTERP, 1).astype(np.float32)

    tb_mod = gr.top_block("nbfm_mod")
    mod_sink = blocks.vector_sink_c()
    tb_mod.connect(blocks.vector_source_f(x_if.tolist(), False),
                   analog.frequency_modulator_fc(
                       2 * np.pi * dev / (clip * IF_RATE)),
                   mod_sink)
    tb_mod.run()
    z = apply_multipath(np.array(mod_sink.data(), dtype=np.complex64),
                        echoes, noise_seed)

    tb = gr.top_block("nbfm_hop")
    mod = blocks.vector_source_c(z.tolist(), False)
    tx_out = mod
    if carrier_env is not None:
        env_if = np.repeat(carrier_env.astype(np.float32), IF_INTERP)
        env_if = env_if[:len(x_if)]
        gate_src = blocks.vector_source_f(env_if.tolist(), False)
        gate_c = blocks.float_to_complex()
        gate = blocks.multiply_cc()
        tb.connect(mod, (gate, 0))
        tb.connect(gate_src, gate_c, (gate, 1))
        tx_out = gate
    noise = analog.noise_source_c(analog.GR_GAUSSIAN, float(if_noise),
                                  int(noise_seed))
    head = blocks.head(gr.sizeof_gr_complex, len(x_if))
    add = blocks.add_cc()
    bw = p["if_chan_bw_hz"]
    chan_taps = gr_filter.firdes.low_pass(1.0, IF_RATE, bw, bw * 0.25)
    chan = gr_filter.fft_filter_ccf(1, chan_taps)
    demod = analog.quadrature_demod_cf(IF_RATE / (2 * np.pi * dev))
    sink = blocks.vector_sink_f()
    tb.connect(tx_out, (add, 0))
    tb.connect(noise, head, (add, 1))
    tb.connect(add, chan, demod, sink)
    tb.run()
    y = np.array(sink.data(), dtype=np.float64) * clip
    y[:len(chan_taps)] = 0.0          # channel-filter warm-up transient
    return resample_poly(y, 1, IF_INTERP)[:len(x)]


def fm_hop(x, p, filters, if_noise, noise_seed, carrier_env=None,
           echoes=None):
    tx = filters.tx_audio(x, p["tx_clip"])
    rx = fm_if_stage(tx, p, if_noise, noise_seed, carrier_env, echoes)
    return filters.rx_audio(rx)


# ------------------------------------------------------------ clock drift

def apply_clock_drift(audio, sr, drift_ppm=0.0, thermal_ppm=0.0,
                      thermal_period_s=DRIFT_THERMAL_PERIOD_S):
    """Resample the timeline by a clock-rate offset d(t) (ppm):
    d(t) = drift_ppm + thermal_ppm * sin(2 pi t / thermal_period_s).
    A landmark at input time tau appears at output time tau / (1 - d).
    Cubic interpolation: linear interpolation adds broadband noise
    (~-7 dB MER) unrelated to the drift itself.
    """
    if drift_ppm == 0.0 and thermal_ppm == 0.0:
        return audio
    from scipy.interpolate import CubicSpline
    n = len(audio)
    t = np.arange(n) / sr
    rate = (drift_ppm + thermal_ppm * np.sin(2 * np.pi * t / thermal_period_s)) * 1e-6
    t_src = np.clip(t - np.cumsum(rate) / sr, 0.0, (n - 1) / sr)
    return CubicSpline(t, audio)(t_src)


# ----------------------------------------------------------- QO-100 link

QO100_TX_BW_HZ = 2700            # Pluto TX SSB bandwidth
QO100_RX_BW_HZ = 2700            # default RX filter bandwidth
QO100_SNR_REF_BW_HZ = 2700.0     # reference band of the QO-100 --snr-db


@dataclass
class Qo100Channel:
    """Impairments of the QO-100 link (see the module docstring).

    `pn_table`: (offset_hz, dbc_hz) arrays of the PSD-shaped phase noise,
    or None."""
    taps_dir: str
    cfo_hz: float = 0.0
    cfo_rate_hz_s: float = 0.0
    linewidth_hz: float = 0.0
    pn_table: tuple = None
    pn_csv: str = None
    rx_shift_hz: float = 0.0
    rx_bw_hz: float = QO100_RX_BW_HZ


def snr_2700_from_esn0(esn0_db, symbol_rate):
    """SNR in 2.7 kHz of Es/N0 at `symbol_rate`: S/(N0 B) = Es/N0 Rs/B."""
    return esn0_db + 10 * math.log10(symbol_rate / QO100_SNR_REF_BW_HZ)


def load_ssb_taps(taps_dir, bw_hz):
    """USB analytic band-pass taps written by the sdr-dsp `ssb_taps`
    example (`ssb_usb_<bw>.csv`, `re,im` per line)."""
    bw = int(round(bw_hz))
    path = os.path.join(taps_dir, f"ssb_usb_{bw}.csv")
    if not os.path.exists(path):
        raise FileNotFoundError(
            f"{path} missing: cargo run -p sdr-dsp --example ssb_taps -- "
            f"{taps_dir} {bw}")
    a = np.loadtxt(path, delimiter=",", ndmin=2)
    return a[:, 0] + 1j * a[:, 1]


def fir_aligned(x, taps):
    """Linear-phase FIR with its group delay (N - 1) / 2 removed, so the
    output is aligned on the input (landmarks unchanged)."""
    d = (len(taps) - 1) // 2
    return oaconvolve(x, taps)[d:d + len(x)]


def ssb_tx(audio, taps):
    """Real TX audio -> analytic USB signal (x2: Re = audio in band)."""
    return 2.0 * fir_aligned(np.asarray(audio, dtype=np.float64), taps)


def ssb_rx(z, taps):
    """Analytic signal -> RX audio: USB band-pass, real part."""
    return np.real(fir_aligned(z, taps))


def load_pn_csv(path):
    """Phase-noise table `offset_hz,dBc/Hz` (header and `#` lines skipped)
    -> (offsets, dbc) sorted by offset."""
    rows = []
    with open(path, newline="") as f:
        for line in f:
            parts = line.strip().split(",")
            if len(parts) < 2:
                continue
            try:
                rows.append((float(parts[0]), float(parts[1])))
            except ValueError:
                continue
    rows.sort()
    if not rows or rows[0][0] <= 0.0:
        raise ValueError(f"{path}: want rows offset_hz > 0, dBc/Hz")
    f, d = zip(*rows)
    return np.array(f), np.array(d)


def pn_dbc(f, table):
    """L(f) of the table: linear in dB vs log10(offset), held constant
    outside the table's offset range."""
    tf, td = table
    return np.interp(np.log10(f), np.log10(tf), td)


def shaped_phase(n, fs, table, rng):
    """Gaussian phase noise whose two-sided PSD is L(f) (rad^2/Hz) of
    `table`: white noise shaped in the frequency domain (DC removed)."""
    m = next_fast_len(n, real=True)
    f = rfftfreq(m, 1.0 / fs)
    g = np.zeros(len(f))
    g[1:] = np.sqrt(10 ** (pn_dbc(f[1:], table) / 10.0) * fs)
    return irfft(rfft(rng.standard_normal(m)) * g, m)[:n]


def wiener_phase(n, fs, linewidth_hz, rng):
    """Wiener phase noise: Lorentzian line of full width `linewidth_hz`
    (phase increment variance 2 pi linewidth / fs per sample)."""
    if linewidth_hz <= 0.0:
        return np.zeros(n)
    sd = math.sqrt(2 * np.pi * linewidth_hz / fs)
    return np.cumsum(rng.standard_normal(n) * sd)


def carrier_phase(n, fs, t_ref_s, ch, rng):
    """Phase (rad) applied to the analytic signal: offset cfo_hz +
    cfo_rate_hz_s (t - t_ref) plus phase noise."""
    t = np.arange(n) / fs - t_ref_s
    phi = 2 * np.pi * (ch.cfo_hz * t + 0.5 * ch.cfo_rate_hz_s * t * t)
    phi += wiener_phase(n, fs, ch.linewidth_hz, rng)
    if ch.pn_table is not None:
        phi += shaped_phase(n, fs, ch.pn_table, rng)
    return phi


def qo100_link(x, ch, burst_slice, t_burst_s, snr_db, seed, env=None):
    """The QO-100 chain on the whole timeline `x` (before the clock
    drift). `snr_db`: SNR in 2.7 kHz over the received burst
    (`burst_slice`), None for no noise. Returns (audio, measured SNR)."""
    fs = AUDIO_RATE
    n = len(x)
    taps_tx = load_ssb_taps(ch.taps_dir, QO100_TX_BW_HZ)
    taps_rx = load_ssb_taps(ch.taps_dir, ch.rx_bw_hz)
    z = ssb_tx(x, taps_tx)
    if env is not None:
        z = z * env
    rng = np.random.RandomState(seed)
    phi = carrier_phase(n, fs, t_burst_s, ch, rng)
    phi += 2 * np.pi * ch.rx_shift_hz * np.arange(n) / fs
    y = ssb_rx(z * np.exp(1j * phi), taps_rx)
    if snr_db is None:
        return y, None
    s = float(np.mean(y[burst_slice] ** 2))
    # Complex noise of variance v: Re{USB filter} has the one-sided
    # density N0 = v / (2 fs) in the passband.
    n0 = s / (10 ** (snr_db / 10.0) * QO100_SNR_REF_BW_HZ)
    v = 2 * fs * n0
    w = (rng.standard_normal(n) + 1j * rng.standard_normal(n)) * math.sqrt(v / 2)
    noise = ssb_rx(w, taps_rx)
    # Measured: realised noise power over the filter's noise bandwidth
    # (complex white -> real output: P = N0 fs sum |h|^2).
    n0_meas = float(np.mean(noise ** 2)) / (fs * float(np.sum(np.abs(taps_rx) ** 2)))
    got = 10 * np.log10(s / (n0_meas * QO100_SNR_REF_BW_HZ))
    return y + noise, got


# ------------------------------------------------------------------ link

def run_chain(x, p, filters, hops, if_noise, seed, relevel_ref, env=None,
              echoes=None):
    """Cascade `hops` FM hops. Intermediate hops are re-levelled so the
    next transmitter sees the burst at its original RMS (`relevel_ref`
    = (start, length, rms) of the burst in `x`). `echoes` apply to the
    first hop."""
    a, n, rms = relevel_ref
    for h in range(hops):
        last = h == hops - 1
        x = fm_hop(x, p, filters, if_noise, seed * 16 + h,
                   env if last else None, echoes if h == 0 else None)
        if not last:
            seg = x[a:a + n]
            x = x * (rms / max(float(np.sqrt(np.mean(seg ** 2))), 1e-12))
    return x * 10 ** (p["post_gain_db"] / 20.0)


def measure_snr_db(segment, p, filters, hops, if_noise, seed, echoes=None):
    """Output SNR of the chain on `segment`: clean vs noisy runs of the
    same chain (echoes included in both: their distortion is not
    counted as noise); noise = difference. Edges (filter transients)
    skipped."""
    ref = (0, len(segment), float(np.sqrt(np.mean(segment ** 2))))
    clean = run_chain(segment, p, filters, hops, 0.0, seed, ref, None, echoes)
    noisy = run_chain(segment, p, filters, hops, if_noise, seed, ref, None,
                      echoes)
    k = len(segment) // 8
    s = clean[k:-k]
    e = (noisy - clean)[k:-k]
    return 10 * np.log10(np.mean(s ** 2) / max(np.mean(e ** 2), 1e-30))


def calibrate_if_noise(burst, snr_db, p, filters, hops, seed, verbose=True,
                       echoes=None):
    """IF noise std giving `snr_db` at the output (bisection in log)."""
    n = min(len(burst), int(SNR_CAL_SEGMENT_S * AUDIO_RATE))
    a = (len(burst) - n) // 2
    seg = burst[a:a + n]
    lo, hi = -5.0, 1.0
    for _ in range(SNR_CAL_ITERS):
        mid = 0.5 * (lo + hi)
        if measure_snr_db(seg, p, filters, hops, 10 ** mid, seed,
                          echoes) > snr_db:
            lo = mid
        else:
            hi = mid
    v = 10 ** (0.5 * (lo + hi))
    got = measure_snr_db(seg, p, filters, hops, v, seed, echoes)
    if verbose:
        print(f"[sim] SNR {snr_db:.1f} dB -> IF noise {v:.5f} "
              f"(measured {got:.2f} dB)")
    return v, got


def simulate_link(burst, preset=DEFAULT_PRESET, hops=1, if_noise=None,
                  snr_db=None, prefix=None, prefix_gap_s=0.0,
                  truncate_head_s=0.0, gaps_rel=None, start_delay_s=None,
                  drift_ppm=DRIFT_PPM, thermal_ppm=DRIFT_THERMAL_PPM,
                  thermal_period_s=DRIFT_THERMAL_PERIOD_S, seed=0,
                  burst_gain_db=0.0, echoes=None, qo100=None, verbose=True):
    """Run the burst (with optional prefix) through the channel.

    `truncate_head_s` is cut from the head of the burst (repeater opening
    time). `gaps_rel`: list of (start_s, dur_s) relative to the start of
    the truncated burst; carrier dropouts on the last hop (open-squelch
    noise). Either `if_noise` or `snr_db` sets the noise; `snr_db` is the
    end-to-end output SNR over all hops (calibrated on the burst).
    `burst_gain_db` scales the burst at the station TX input (TX level,
    hence deviation below the limiter). `echoes`: RF multipath of the
    first hop, list of (delay_us, rel_db, doppler_hz).
    `qo100`: a Qo100Channel runs the QO-100 SSB link instead of the FM
    hops (no preset, hops, echoes or if_noise; `snr_db` = SNR in 2.7 kHz).
    Returns (audio_out, info).
    """
    if qo100 is not None and (hops != 1 or echoes or if_noise is not None):
        raise ValueError("QO-100: no hops, multipath or IF noise")
    rng = np.random.RandomState(seed)
    if start_delay_s is None:
        start_delay_s = float(rng.uniform(START_DELAY_MIN_S, START_DELAY_MAX_S))
    burst = np.asarray(burst, dtype=np.float64) * 10 ** (burst_gain_db / 20.0)
    n_trunc = int(round(truncate_head_s * AUDIO_RATE))
    burst = burst[n_trunc:]

    parts = [np.zeros(int(round(start_delay_s * AUDIO_RATE)))]
    if prefix is not None and len(prefix) > 0:
        parts.append(np.asarray(prefix, dtype=np.float64))
        parts.append(np.zeros(int(round(prefix_gap_s * AUDIO_RATE))))
    a_burst = sum(len(q) for q in parts)
    x = np.concatenate(parts + [burst])
    t_burst = a_burst / AUDIO_RATE

    env = None
    gaps_abs = [(t_burst + g0, gd) for g0, gd in (gaps_rel or [])]
    if gaps_abs:
        env = np.ones(len(x))
        for g0, gd in gaps_abs:
            i0 = max(0, int(round(g0 * AUDIO_RATE)))
            i1 = min(len(x), int(round((g0 + gd) * AUDIO_RATE)))
            env[i0:i1] = 0.0
            if verbose:
                print(f"[sim] carrier gap {g0:.3f} .. {g0 + gd:.3f} s")

    if qo100 is None:
        p = PRESETS[preset]
        filters = HopFilters(p)
        measured_snr = None
        if snr_db is not None:
            if_noise, measured_snr = calibrate_if_noise(
                burst, snr_db, p, filters, hops, seed, verbose, echoes)
        elif if_noise is None:
            if_noise = 0.0
        rms = float(np.sqrt(np.mean(burst ** 2))) if len(burst) else 1.0
        y = run_chain(x, p, filters, hops, if_noise, seed,
                      (a_burst, len(burst), rms), env, echoes)
    else:
        y, measured_snr = qo100_link(
            x, qo100, slice(a_burst, a_burst + len(burst)), t_burst, snr_db,
            seed, env)
        if verbose and snr_db is not None:
            print(f"[sim] QO-100 SNR in 2.7 kHz {snr_db:.1f} dB "
                  f"(measured {measured_snr:.2f} dB)")
    y = apply_clock_drift(y, AUDIO_RATE, drift_ppm, thermal_ppm,
                          thermal_period_s)

    def drifted(t):
        return t / (1.0 - drift_ppm * 1e-6)

    info = {
        "family": "fm" if qo100 is None else "qo100",
        "preset": preset if qo100 is None else None,
        "hops": hops,
        "if_noise": if_noise,
        "snr_db_target": snr_db,
        "snr_db_measured": measured_snr,
        "start_delay_s": start_delay_s,
        "prefix_s": (a_burst / AUDIO_RATE) - start_delay_s,
        "burst_start_s": t_burst,
        "burst_start_out_s": drifted(t_burst),
        "burst_len_s": len(burst) / AUDIO_RATE,
        "burst_end_out_s": drifted(t_burst + len(burst) / AUDIO_RATE),
        "truncate_head_s": n_trunc / AUDIO_RATE,
        "gaps_abs_s": gaps_abs,
        "drift_ppm": drift_ppm,
        "burst_gain_db": burst_gain_db,
        "multipath": [list(e) for e in (echoes or [])],
        "out_len_s": len(y) / AUDIO_RATE,
    }
    if qo100 is not None:
        burst_len_s = len(burst) / AUDIO_RATE
        info.update({
            "cfo_hz": qo100.cfo_hz,
            "cfo_rate_hz_s": qo100.cfo_rate_hz_s,
            "cfo_end_hz": qo100.cfo_hz + qo100.cfo_rate_hz_s * burst_len_s,
            "linewidth_hz": qo100.linewidth_hz,
            "pn_csv": qo100.pn_csv,
            "rx_shift_hz": qo100.rx_shift_hz,
            "rx_bw_hz": qo100.rx_bw_hz,
        })
    if verbose:
        for d, g, fd in echoes or []:
            print(f"[sim] hop 1 echo {d:g} us, {g:g} dB, Doppler {fd:g} Hz")
        chain = (f"{hops} hop(s), preset {preset}" if qo100 is None else
                 f"QO-100, CFO {qo100.cfo_hz:+g} Hz "
                 f"{qo100.cfo_rate_hz_s:+g} Hz/s, linewidth "
                 f"{qo100.linewidth_hz:g} Hz, RX shift {qo100.rx_shift_hz:+g} "
                 f"Hz, RX filter {qo100.rx_bw_hz:g} Hz")
        print(f"[sim] {chain}, burst at "
              f"{t_burst:.3f} s, {len(y) / AUDIO_RATE:.2f} s out")
    return y, info


def parse_gap(s):
    """'S@T' -> (T, S): dropout of S seconds at T s from the burst start."""
    dur, at = s.split("@")
    return float(at), float(dur)


def parse_echo(s):
    """'D:G[:F]' -> (D us, G dB, F Hz): echo of the first hop."""
    v = [float(q) for q in s.split(":")]
    if len(v) not in (2, 3):
        raise argparse.ArgumentTypeError(f"bad echo {s!r}, want D:G[:F]")
    return v[0], v[1], v[2] if len(v) == 3 else 0.0


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[1])
    ap.add_argument("input_wav")
    ap.add_argument("output_wav")
    ap.add_argument("--family", choices=["fm", "qo100"], default="fm",
                    help="Channel family: FM hops or the QO-100 SSB link")
    ap.add_argument("--preset", choices=sorted(PRESETS), default=DEFAULT_PRESET)
    noise = ap.add_mutually_exclusive_group()
    noise.add_argument("--snr-db", type=float, default=None,
                       help="FM: end-to-end output SNR (dB), calibrated on "
                            "the burst. QO-100: SNR in 2.7 kHz")
    noise.add_argument("--if-noise", type=float, default=None,
                       help="FM: complex IF noise std (raw)")
    noise.add_argument("--esn0-db", type=float, default=None,
                       help="QO-100: Es/N0 (dB), with --symbol-rate")
    ap.add_argument("--symbol-rate", type=float, default=None,
                    help="QO-100: symbol rate (Bd) of --esn0-db")
    qo = ap.add_argument_group("QO-100 link (--family qo100)")
    qo.add_argument("--ssb-taps-dir", default=None,
                    help="Directory of ssb_usb_<bw>.csv (sdr-dsp example "
                         "ssb_taps)")
    qo.add_argument("--cfo-hz", type=float, default=0.0,
                    help="Carrier offset at the burst start (Hz)")
    qo.add_argument("--cfo-rate-hz-s", type=float, default=0.0,
                    help="Linear carrier drift (Hz/s)")
    qo.add_argument("--linewidth-hz", type=float, default=0.0,
                    help="Wiener phase noise, Lorentzian full width (Hz)")
    qo.add_argument("--pn-csv", default=None,
                    help="Phase-noise PSD table offset_hz,dBc/Hz")
    qo.add_argument("--rx-shift-hz", type=float, default=0.0,
                    help="RX audio shift before the RX filter (Hz)")
    qo.add_argument("--rx-bw-hz", type=float, default=QO100_RX_BW_HZ,
                    help="RX filter bandwidth (Hz, 100 Hz .. bw)")
    ap.add_argument("--hops", type=int, default=1,
                    help="Number of FM hops (2 = repeater)")
    ap.add_argument("--prefix-wav", default=None,
                    help="Recording sent through the same chain before the burst")
    ap.add_argument("--prefix-gain-db", type=float, default=0.0)
    ap.add_argument("--prefix-gap", type=float, default=0.0,
                    help="Silence between prefix and burst (s)")
    ap.add_argument("--truncate-head", type=float, default=0.0, metavar="MS",
                    help="Cut the first MS milliseconds of the burst")
    ap.add_argument("--gap", action="append", default=[], metavar="S@T",
                    help="Carrier dropout of S seconds at T seconds from the "
                         "burst start (T may be negative; repeatable)")
    ap.add_argument("--multipath", action="append", default=[],
                    type=parse_echo, metavar="D:G[:F]",
                    help="RF echo on the first hop: delay D us, level G dB "
                         "vs the direct path, Doppler F Hz (repeatable)")
    ap.add_argument("--burst-gain-db", type=float, default=0.0,
                    help="Gain on the burst at the station TX input (dB)")
    ap.add_argument("--drift-ppm", type=float, default=DRIFT_PPM)
    ap.add_argument("--thermal-ppm", type=float, default=DRIFT_THERMAL_PPM)
    ap.add_argument("--thermal-period", type=float, default=DRIFT_THERMAL_PERIOD_S)
    ap.add_argument("--start-delay", type=float, default=None,
                    help="Carrier-only lead time before everything (s); "
                         f"random in [{START_DELAY_MIN_S}, {START_DELAY_MAX_S}] "
                         "when omitted")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--info-json", default=None,
                    help="Write the timeline landmarks and noise settings here")
    args = ap.parse_args()
    qo100 = None
    snr_db = args.snr_db
    if args.family == "qo100":
        if args.ssb_taps_dir is None:
            ap.error("--family qo100 needs --ssb-taps-dir")
        if args.esn0_db is not None:
            if args.symbol_rate is None:
                ap.error("--esn0-db needs --symbol-rate")
            snr_db = snr_2700_from_esn0(args.esn0_db, args.symbol_rate)
        qo100 = Qo100Channel(
            taps_dir=args.ssb_taps_dir, cfo_hz=args.cfo_hz,
            cfo_rate_hz_s=args.cfo_rate_hz_s, linewidth_hz=args.linewidth_hz,
            pn_table=load_pn_csv(args.pn_csv) if args.pn_csv else None,
            pn_csv=args.pn_csv, rx_shift_hz=args.rx_shift_hz,
            rx_bw_hz=args.rx_bw_hz)
    else:
        qo_set = (args.esn0_db is not None or args.ssb_taps_dir or
                  args.cfo_hz or args.cfo_rate_hz_s or args.linewidth_hz or
                  args.pn_csv or args.rx_shift_hz or
                  args.rx_bw_hz != QO100_RX_BW_HZ)
        if qo_set:
            ap.error("QO-100 options need --family qo100")

    burst, sr = load_wav(args.input_wav)
    if sr != AUDIO_RATE:
        raise ValueError(f"expected {AUDIO_RATE} Hz, got {sr}")
    prefix = None
    if args.prefix_wav:
        prefix = load_wav_48k(args.prefix_wav) * 10 ** (args.prefix_gain_db / 20.0)

    y, info = simulate_link(
        burst, preset=args.preset, hops=args.hops, if_noise=args.if_noise,
        snr_db=snr_db, prefix=prefix, prefix_gap_s=args.prefix_gap,
        truncate_head_s=args.truncate_head / 1000.0,
        gaps_rel=[parse_gap(g) for g in args.gap],
        start_delay_s=args.start_delay, drift_ppm=args.drift_ppm,
        thermal_ppm=args.thermal_ppm, thermal_period_s=args.thermal_period,
        seed=args.seed, burst_gain_db=args.burst_gain_db,
        echoes=args.multipath, qo100=qo100)
    peak = float(np.max(np.abs(y))) if len(y) else 0.0
    print(f"[sim] output peak {20 * np.log10(peak + 1e-12):.1f} dBFS")
    write_wav(args.output_wav, y, AUDIO_RATE)
    if args.info_json:
        with open(args.info_json, "w", newline="") as f:
            json.dump(info, f, indent=2)
            f.write("\n")


if __name__ == "__main__":
    main()
