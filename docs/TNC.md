# v5-tnc: connected mode for Winlink programs

`v5-tnc` joins a radio (sound card and PTT line) to a Winlink program over TCP.
It understands the published VARA command set, so Pat and Winlink Express
drive it as they drive that modem. On the air it speaks only to another
`v5-tnc` (`V5_CONNECTED_SPEC.md`).

## Running a station

    cargo build --release -p v5-tnc
    v5-tnc devices                  # names of the sound cards and serial ports
    v5-tnc run station.toml         # Ctrl-C to stop
    v5-tnc run station.toml --record received.wav

`apps/tnc/examples/radio.toml` shows the settings. The callsign comes from the
Winlink program. The log has one line per frame, command and transmission,
times in UTC.

| Setting | Default | |
|---|---|---|
| `address`, `port` | 127.0.0.1, 8300 | control port; data on `port + 1` |
| `input`, `output` | | sound cards, exact names |
| `level_dbfs` | -8 | peak level of the first session, -25 to 0; the peer adjusts it |
| `max_keydown_s` | 30 | longest transmission |
| `opening_s` | 0 | for a repeater that stays open only after a transmission of this length: the caller makes its first one that long |
| `max_rate` | 2667 | highest symbol rate received: 2000, 2400, 2667 |
| `preemphasis` | false | true for a radio whose audio input has none |
| `output_buffer_ms` | 40 | output buffer, part of the turnaround |
| `[ptt] port`, `line` | none | serial port; `rts`, `dtr` or `both` |
| `[ptt] active_low` | false | TX is the low level |
| `[ptt] guard_ms` | 50 | between PTT and audio, at both ends |

The level found by a session is kept in a file beside the settings
(`station.level`), and the next session starts there. Changing `level_dbfs` or
`output` drops it.

- `level ... lower the audio into the radio`: the level is -12 dBFS or less.
  The link works, but the audio gain (sound card volume, input gain of the
  radio) is too high.
- `ended: TooLoud`: distorted even at -25 dBFS, the call was given up.
  `ended: Disconnected(Overmodulated)`: the same at the other station.
- `the input clips`: the audio out of the radio is too high.

Without `[ptt]`, the Winlink program may key the radio itself: it is told
`PTT ON` and `PTT OFF`.

## The window

    cargo build --release -p v5-tnc-gui
    v5-tnc-gui                      # station "station"
    v5-tnc-gui radio-2              # another radio, in its own window
    v5-tnc-gui path/station.toml

It runs the same TNC (not beside `v5-tnc run` on the same port) and shows the
state of the link, the modes, the levels, the constellation of the last
superframe and the log. `Settings` sets the sound cards, the COM port of the
PTT and the rest of the table above, in
`newmodem-v5-tnc/<station>.toml` of the user's configuration directory
(`%APPDATA%` on Windows). Two radios on one computer need two TCP ports.

`PTT test` keys the radio for one second, without audio. Settings and test are
refused while a link is up.

## Winlink programs

- No other modem may hold port 8300.
- Pat: `"varafm": {"addr": "localhost:8300"}` in its configuration, then
  `pat connect varafm:///CALLSIGN`, or `pat --listen varafm http` to be
  called. Released versions work as they are.
- Winlink Express: a VARA FM session (Winlink or P2P), with the automatic
  launch of the modem off and the TCP port of the TNC in its settings.
- `BUSY` tells V5 transmissions only. Listen before calling.

## Two stations on one computer

`apps/tnc/examples/cable-a.toml` and `cable-b.toml` use two virtual audio
cables (48 kHz), one per direction. `study/tnc_pair.py` runs two TNCs and two
Pat on them, compares the messages and gives the times:

    python study/tnc_pair.py --pat pat.exe --work DIR --sizes 1000:1000,30000
    python study/tnc_pair.py --pat pat.exe --work DIR --faults

A cable has no noise: this checks the exchange and its times, not the choice
of the profile.
