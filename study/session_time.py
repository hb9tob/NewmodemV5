#!/usr/bin/env python3
"""Airtime model of a connected-mode Winlink session (docs/V5_CONNECTED_SPEC.md).

Computes, it does not measure: no loss, and the profile or level is assumed
to decode. VARA FM Narrow is modelled from the frame lengths and sizes
published in the xara project, with one acknowledgement per frame. Its
acknowledgement and decode times and its exchange of short texts are
assumptions (class Vara), so the whole-session tables are less certain than
the transfer ones until they are checked against recordings (step 5).

Usage: python study/session_time.py
"""
import math
from dataclasses import dataclass

T_BYTES = 216
CTRL = 128
N_MIN = 4
K_MIN = 4
GAP = 0.020
S_FRAME = 370 / 1500
L_FRAME = 1288 / 1500
PROBE = 5 * 400 * 18 / 48000
MAX_KEYDOWN = 30.0
OBJECT_MAX = 65535
INLINE_MAX, TEXT_MAX, TEXT_FRAMES = 18, 135, 16


@dataclass(frozen=True)
class Profile:
    name: str
    bps: int
    sps: int
    d: int = 32

    @property
    def rs(self):
        return 48000 / self.sps

    @property
    def l_cw(self):
        return math.ceil(math.ceil(2304 / self.bps) / self.d) * (self.d + 2)

    @property
    def n(self):
        return int((4.0 * self.rs - CTRL) // self.l_cw)

    def burst_s(self, n_cw):
        full, rest = divmod(n_cw, self.n)
        n_sf = max(1, full + (rest >= N_MIN))   # a short rest joins the last one
        return (n_sf * CTRL + n_cw * self.l_cw) / self.rs

    def net(self):
        return self.n * T_BYTES * 8 / self.burst_s(self.n)


PROFILES = [Profile("HIGH4", 2, 24), Profile("HIGH8", 3, 24),
            Profile("HIGH", 4, 24), Profile("HIGH+", 5, 24),
            Profile("HIGH++", 6, 24, 16), Profile("TURBO4", 2, 20),
            Profile("TURBO8", 3, 20), Profile("TURBO+", 5, 20),
            Profile("TURBO++", 6, 20, 16), Profile("INSANE4", 2, 18),
            Profile("INSANE8", 3, 18), Profile("INSANE+", 5, 18),
            Profile("INSANE++", 6, 18, 16)]


@dataclass(frozen=True)
class Path:
    name: str
    lead_in: float    # key-up to usable audio, adapted lead-in included (s)
    reaction: float   # end of reception to PTT (s)


PATHS = [Path("simplex", 0.25, 0.5), Path("repeater", 0.60, 0.8)]


class V5:
    def __init__(self, profile, repair=0.05):
        self.p, self.repair = profile, repair
        self.name = profile.name

    def connect(self, path):
        return 2 * (0.6 + S_FRAME + GAP + PROBE + path.reaction)

    def turn(self, size, path):
        """One transmission carrying `size` small bytes, then the turnaround."""
        t = path.lead_in + S_FRAME + path.reaction
        if size > INLINE_MAX:
            t += GAP + math.ceil(size / TEXT_MAX) * L_FRAME
        return t

    def packets(self, want):
        return max(N_MIN, want + max(2, math.ceil(want * self.repair)))

    def mail(self, size, path):
        """Transfer up to the report that frees the sender, report excluded."""
        t = 0.0
        head = path.lead_in + S_FRAME + GAP
        while size > 0:
            obj = min(size, OBJECT_MAX)
            size -= obj
            left = self.packets(max(K_MIN, math.ceil(obj / T_BYTES)))
            while left > 0:
                n = left
                while head + self.p.burst_s(n) > MAX_KEYDOWN:
                    n -= 1
                left -= n
                t += head + self.p.burst_s(n) + path.reaction
                if left > 0 or size > 0:
                    t += self.turn(0, path)
        return t

    def disconnect(self, path):
        return 2 * (path.lead_in + S_FRAME) + path.reaction


class Vara:
    """VARA FM Narrow at one speed level: (information bits, symbols)."""
    LEVELS = {4: (15226, 200), 6: (27212, 201), 8: (40824, 201), 10: (53583, 201)}
    ACK, DECODE, CONNECT = 0.40, 0.25, 0.67
    SHORT_BYTES, SHORT = 124, 82 * 9 * 128 / 48000

    def __init__(self, level):
        bits, spf = self.LEVELS[level]
        self.name = f"VARA level {level}"
        self.bytes, self.frame = bits // 8 - 10, (spf - 1) * 9 * 128 / 48000

    def cycle(self, frame, path):
        return 2 * path.lead_in + frame + self.ACK + self.DECODE + path.reaction - 0.35

    def connect(self, path):
        return self.cycle(self.CONNECT, path)

    def turn(self, size, path):
        return self.cycle(self.SHORT if size <= self.SHORT_BYTES else self.frame, path)

    def mail(self, size, path):
        return math.ceil(size / self.bytes) * self.cycle(self.frame, path)

    def disconnect(self, path):
        return self.cycle(self.SHORT, path)


# One client sending one message: gateway banner, client identification and
# proposal, gateway FS, [message], gateway FF, client FQ. Bytes of each text.
DIALOGUE = [60, 150, 9, 3, 3]


def session(modem, size, path):
    return (modem.connect(path) + sum(modem.turn(b, path) for b in DIALOGUE)
            + modem.mail(size, path) + modem.disconnect(path))


def check():
    expected = {"HIGH4": 2775, "TURBO4": 3338, "INSANE4": 3716, "HIGH8": 4163,
                "HIGH": 5550, "HIGH+": 6665, "HIGH++": 7870, "TURBO8": 5011,
                "TURBO+": 8020, "TURBO++": 9466, "INSANE8": 5574,
                "INSANE+": 8923, "INSANE++": 10537}
    for p in PROFILES:
        assert abs(p.net() - expected[p.name]) < 1, (p.name, p.net())


def main():
    check()
    sizes = [1000, 5000, 30000, 100000]
    modems = [Vara(lv) for lv in Vara.LEVELS] + [V5(p) for p in PROFILES]
    for what, f in (("Message transfer only", lambda m, s, p: m.mail(s, p)),
                    ("Whole session", session)):
        for path in PATHS:
            print(f"\n{what}, {path.name} (s)\n")
            print("| modem | " + " | ".join(f"{s // 1000} kB" for s in sizes) + " |")
            print("|---|" + "---:|" * len(sizes))
            for m in modems:
                print(f"| {m.name} | " + " | ".join(
                    f"{f(m, s, path):.1f}" for s in sizes) + " |")


if __name__ == "__main__":
    main()
