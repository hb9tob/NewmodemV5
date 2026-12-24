#!/usr/bin/env python3
"""Two v5-tnc and two Pat on this computer, joined by two virtual cables.

Exchanges messages both ways, one session per line of --sizes, compares the
attachments byte by byte and reads the times in the logs of the TNCs:

    python study/tnc_pair.py --pat PATH/pat.exe --work DIR --sizes 1000,30000:5000

`a:b`: a message of `a` bytes from the caller and one of `b` bytes from the
called station; 0 for none, `a+b+c` for several. --show gives the dialogue. Nothing outside --work is written, and the
programs started are stopped at the end.
"""

import argparse
import json
import os
import re
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CALLS = ("HB9TOB", "HB9TOB-2")
PORTS = (8300, 8310)
GROUP = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)


class Station:
    def __init__(self, args, i):
        self.i, self.args = i, args
        self.dir = args.work / "ab"[i]
        self.dir.mkdir(parents=True, exist_ok=True)
        self.log = self.dir / "tnc.log"
        example = ROOT / "apps/tnc/examples" / f"cable-{'ab'[i]}.toml"
        toml = self.dir / "tnc.toml"
        toml.write_text(f"{example.read_text()}log = '{self.log}'\n")
        config = {
            "mycall": CALLS[i],
            "locator": "JN36",
            "http_addr": f"localhost:{8091 + i}",
            "varafm": {"addr": f"localhost:{PORTS[i]}"},
            "version_reporting_disabled": True,
        }
        (self.dir / "pat.json").write_text(json.dumps(config))
        cmd = [args.tnc, "run", toml]
        if args.record:
            cmd += ["--record", self.dir / "rx.wav"]
        self.cmd = cmd
        self.start()

    def start(self):
        out = open(self.dir / "tnc.out", "a")
        self.tnc = subprocess.Popen(self.cmd, stdout=out, stderr=out, creationflags=GROUP)

    def pat(self, *more):
        d = self.dir
        return [
            self.args.pat, "--config", d / "pat.json", "--mbox", d / "mailbox",
            "--log", d / "pat.log", "--event-log", d / "pat-events.json",
            "--forms", d / "forms", "--prehooks", d / "prehooks", *more,
        ]

    def compose(self, name, size):
        """A message to the other station; its attachment."""
        data = os.urandom(size)
        path = self.dir / f"{name}.bin"
        path.write_bytes(data)
        cmd = self.pat("compose", "--p2p-only", "-s", name, "-a", path, CALLS[1 - self.i])
        subprocess.run(cmd, input=b"Test of the V5 TNC\n", check=True, capture_output=True)
        return data

    def files(self, box):
        return [f for f in (self.dir / "mailbox").glob(f"*/{box}/*") if f.is_file()]

    def received(self, data):
        """Exactly once."""
        return sum(data in f.read_bytes() for f in self.files("in")) == 1


def wait_port(port):
    for _ in range(100):
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return
        time.sleep(0.1)
    sys.exit(f"nothing on port {port}")


def times(log, start):
    """(time in s, text) of the lines of a TNC log from byte `start` on."""
    out = []
    for line in log.read_text(encoding="utf-8")[start:].splitlines():
        h, m, s = line[:12].split(":")
        out.append((int(h) * 3600 + int(m) * 60 + float(s), line[13:]))
    return out


def report(logs):
    """Length of the session, and time from each frame received without
    anything behind it to the transmission that answers it at once."""
    a = logs[0]
    first = next(t for t, l in a if l.startswith("host: CONNECT"))
    last = next((t for t, l in a if "DISCONNECTED" in l), None)
    bursts = [int(n) for log in logs for _, l in log for n in re.findall(r"TX.* \+ (\d+) x", l)]
    keyed = sum(l.startswith("TX") for log in logs for _, l in log)
    polls = sum(" poll" in l and l.startswith("TX") for _, l in a)
    host = []
    for log in logs:
        for (t, l), (u, m) in zip(log, log[1:]):
            if re.match(r"to host: \d+ bytes", l) and re.match(r"host: \d+ bytes", m):
                host.append(u - t)
    lasted = f"{last - first:6.1f} s" if last else "no end"
    answer = f"{1000 * max(host):.0f} ms at most" if host else "-"
    print(f"  {lasted}, {keyed} transmissions, {polls} polls, bursts {bursts}, host answers {answer}")


def dialogue(logs):
    """Who transmitted what, and the lines of the hosts behind it."""
    lines = sorted((t, i, l) for i, log in enumerate(logs) for t, l in log)
    first = next(t for t, _, l in lines if l.startswith("host: CONNECT"))
    for t, i, l in lines:
        if l.startswith(("TX", "to host: CONNECTED", "to host: DISCONNECTED", "host: DISCONNECT")):
            what = re.sub(r"[-+.\d]+ dBFS, lead-in [\d.]+ s, |\(asks.*?\) ?", "", l)
            print(f"    {t - first:6.1f}  {'          ' * i}{'AB'[i]} {what}")


def heard(logs):
    """Every transmission of each station was received by the other one."""
    def count(log, start):
        return sum(bool(re.match(start, l)) for _, l in log)
    return all(count(logs[i], "TX") == count(logs[1 - i], r"RX [-\d.]+ dB, lead-in") for i in (0, 1))


def wait_line(log, start, text, limit):
    """Seconds until `text` is in the log after byte `start`."""
    begin = time.time()
    while time.time() - begin < limit:
        if text in log.read_text(encoding="utf-8")[start:]:
            return time.time() - begin
        time.sleep(0.2)
    return None


def faults(a, b, started):
    """What each side does when the other one vanishes."""
    call = a.pat("connect", f"varafm:///{CALLS[1]}")
    failed = 0

    def check(what, seconds, more=True):
        nonlocal failed
        good = seconds is not None and more
        failed += not good
        after = "never" if seconds is None else f"after {seconds:.1f} s"
        print(f"{what}: {after}{'' if good else '  FAILED'}", flush=True)

    begin = time.time()
    r = subprocess.run(a.pat("connect", "varafm:///HB9TOB-9"), capture_output=True, timeout=90)
    check("nobody answers, Pat gives up", time.time() - begin, r.returncode != 0)

    for n, what in enumerate(("Pat", "TNC")):
        a.compose(f"cut{n}", 60_000)
        marks = [len(x.log.read_text(encoding="utf-8")) for x in (a, b)]
        pat = subprocess.Popen(call, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        started.append(pat)
        if wait_line(a.log, marks[0], " x INSANE", 30) is None:
            sys.exit("no burst")
        time.sleep(8)
        (pat if what == "Pat" else a.tnc).kill()
        free = wait_line(b.log, marks[1], "to host: DISCONNECTED", 110)
        check(f"{what} of the caller killed in a burst, the called station is free", free)
        if what == "Pat":
            check("  its own TNC too", wait_line(a.log, marks[0], "to host: DISCONNECTED", 60))
        pat.kill()
        pat.wait()
    a.start()
    started.append(a.tnc)
    wait_port(PORTS[0])
    time.sleep(2)
    data = a.compose("after", 5000)
    begin = time.time()
    r = subprocess.run(call, capture_output=True, timeout=200)
    (a.dir / "pat.out").write_bytes(r.stdout + r.stderr)
    lasted = time.time() - begin
    time.sleep(1.5)
    check("next session, new message exact", lasted, r.returncode == 0 and b.received(data))
    return failed


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--pat", type=Path, required=True)
    p.add_argument("--work", type=Path, required=True)
    p.add_argument("--tnc", type=Path, default=ROOT / "target/release-fast/v5-tnc.exe")
    p.add_argument("--sizes", default="1000:1000")
    p.add_argument("--faults", action="store_true", help="vanishing stations instead")
    p.add_argument("--show", action="store_true", help="print the dialogue")
    p.add_argument("--record", action="store_true")
    args = p.parse_args()
    args.work = args.work.resolve()

    started, failed = [], 0
    try:
        stations = [Station(args, i) for i in range(2)]
        started += [s.tnc for s in stations]
        for port in PORTS:
            wait_port(port)
        a, b = stations
        out = open(b.dir / "pat.out", "w")
        cmd = b.pat("--listen", "varafm", "http")
        started.append(subprocess.Popen(cmd, stdout=out, stderr=out, creationflags=GROUP))
        time.sleep(3)
        if args.faults:
            failed = faults(a, b, started)
            args.sizes = ""
        for n, pair in enumerate(filter(None, args.sizes.split(","))):
            sides = [[int(z) for z in x.split("+") if int(z)] for x in (pair + ":0").split(":")[:2]]
            sent = [
                [s.compose(f"t{n}-{k}", z) for k, z in enumerate(sizes)]
                for s, sizes in zip(stations, sides)
            ]
            marks = [len(s.log.read_text(encoding="utf-8")) for s in stations]
            cmd = a.pat("connect", f"varafm:///{CALLS[1]}")
            r = subprocess.run(cmd, capture_output=True, timeout=600)
            (a.dir / "pat.out").write_bytes(r.stdout + r.stderr)
            time.sleep(1.5)
            exact = all(stations[1 - i].received(d) for i, m in enumerate(sent) for d in m)
            left = sum(len(s.files("out")) for s in stations)
            logs = [times(s.log, m) for s, m in zip(stations, marks)]
            failed += not (r.returncode == 0 and exact and left == 0)
            print(
                f"{pair}: {'each received once, exact' if exact else 'NOT RECEIVED'}, "
                f"{left} left to send, Pat exit {r.returncode}, "
                f"{'every' if heard(logs) else 'NOT EVERY'} transmission heard"
            )
            report(logs)
            if args.show:
                dialogue(logs)
            sys.stdout.flush()
    finally:
        for proc in reversed(started):
            if proc.poll() is None:
                proc.send_signal(getattr(signal, "CTRL_BREAK_EVENT", signal.SIGINT))
                try:
                    proc.wait(5)
                except subprocess.TimeoutExpired:
                    proc.kill()
    sys.exit(failed > 0)


if __name__ == "__main__":
    main()
