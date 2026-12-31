# NewModem V5

Files and pictures over amateur radio: FM repeaters and the QO-100 satellite.
*Fichiers et images en radioamateur : relais FM et satellite QO-100.*

**Download / téléchargement: [latest release / dernière version](https://github.com/hb9tob/NewmodemV5/releases/latest)**
— Windows (installer, portable zip), Linux (`.deb`, AppImage, Flatpak).

**Winlink over FM / Winlink en FM:** separate program *NewModem V5 TNC*, for Pat
and Winlink Express — [docs/TNC.md](docs/TNC.md).

**Installation: [INSTALL.md](INSTALL.md)** — step-by-step guide, in French /
guide pas à pas pour débutants.

**New in 5.9.2:** list of Plutos with a name and their own levels, QO-100
frequency memories; in the TNC, every session starts at the level of the
settings. — **Nouveau en 5.9.2 :** liste des Pluto avec un nom et leurs propres
niveaux, mémoires de fréquences QO-100 ; dans le TNC, chaque liaison repart du
niveau des réglages.

![An image received / une image reçue](docs/rx.png)

[English](#english) — [Français](#français)

---

## English

Modem for sending files and pictures over amateur radio, through **NBFM
repeaters** or through the **QO-100 satellite** (narrowband transponder).
Single-carrier broadcast modem (point-to-multipoint, no return channel, no
ARQ), from **404 bit/s** to **10.5 kbit/s** net in FM and to **9.5 kbit/s** on
QO-100. Files are protected by a RaptorQ fountain code: any large enough set
of received blocks rebuilds the file, with no repeat request.

| Mode | Channel | Radio |
|---|---|---|
| **FM** (default) | NBFM repeater or simplex | FM transceiver on a sound card, or SDR |
| **QO-100** | NB transponder of QO-100, SSB (USB) | SDR receiver behind an LNB, ADALM-Pluto or SSB transmitter |

> **⚠ The mode is chosen in the Settings.** The program starts in FM. To work
> on QO-100: *Settings → Channel family → **QO-100 (NB transponder, USB)***.
> The two modes do not use the same profiles and the mode is not transmitted:
> **transmitter and receiver must be set to the same one**, otherwise nothing
> is decoded.

### FM mode

**Target channel.** Measured end to end through the HB9MM repeater (4 stations):

| Parameter | Value |
|---|---|
| Usable band (-3 dB) | ~560 – 2200 Hz |
| Audio SNR | 15 – 30 dB |
| TX sweet spot | -6 to -9 dBFS |
| Sound-card clock offset | up to ±200 ppm (-105 ppm measured on air) |

**FM profiles.** Every ticked profile is detected automatically on receive.

| Profile | Constellation | LDPC | Rs (Bd) | Centre (Hz) | Net (bit/s) |
|---|---|---|---|---|---|
| ULTRA   | QPSK     | 1/2 | 500  | 1200 | 404 |
| ROBUST  | QPSK     | 1/2 | 1000 | 1300 | 909 |
| NORMAL  | 8-PSK    | 1/2 | 1500 | 1400 | 2,071 |
| HIGH    | 16-APSK  | 3/4 | 2000 | 1500 | 5,550 |
| HIGH56  | 16-APSK  | 5/6 | 2000 | 1500 | 6,167 |
| HIGH+   | 32-APSK  | 3/4 | 2000 | 1500 | 6,665 |
| HIGH+56 | 32-APSK  | 5/6 | 2000 | 1500 | 7,406 |
| HIGH++  | 64-APSK  | 3/4 | 2000 | 1500 | 7,870 |
| TURBO+  | 32-APSK  | 3/4 | 2400 | 1740 | 8,020 |
| TURBO++ | 64-APSK  | 3/4 | 2400 | 1740 | 9,466 |
| INSANE+ | 32-APSK  | 3/4 | 2666.67 | 1900 | 8,923 |
| INSANE++| 64-APSK  | 3/4 | 2666.67 | 1900 | 10,537 |
| HIGH8   | 8-PSK    | 3/4 | 2000 | 1500 | 4,163 |
| TURBO8  | 8-PSK    | 3/4 | 2400 | 1740 | 5,011 |
| INSANE8 | 8-PSK    | 3/4 | 2666.67 | 1900 | 5,574 |
| HIGH128 | 128-APSK | 3/4 | 2000 | 1500 | 8,991 |
| HIGH256 | 256-APSK | 3/4 | 2000 | 1500 | 10,494 |
| TURBO128 | 128-APSK | 3/4 | 2400 | 1740 | 10,825 |
| TURBO256 | 256-APSK | 3/4 | 2400 | 1740 | 12,628 |
| INSANE128 | 128-APSK | 3/4 | 2666.67 | 1900 | 12,039 |
| INSANE256 | 256-APSK | 3/4 | 2666.67 | 1900 | 14,049 |
| HIGH4   | QPSK     | 3/4 | 2000 | 1500 | 2,775 |
| TURBO4  | QPSK     | 3/4 | 2400 | 1740 | 3,338 |
| INSANE4 | QPSK     | 3/4 | 2666.67 | 1900 | 3,716 |

**Fixed rates.** Every profile has its own rate: the HIGH family at 2000 Bd,
TURBO at 2400 Bd (band 300 – 3180 Hz) and INSANE at 2666.67 Bd
(300 – 3500 Hz). These profiles target FM: through the HB9MM repeater, the
trials of 4 and 5 December 2026 lost one block in 6762 from 1714 to 2667 Bd
([report](docs/symbol_rate_trials.html)). The receiver searches every profile
ticked in the Settings (by default all but HIGH56, HIGH+56 and the 128/256APSK
profiles); unticking the
unused ones lightens the load on a Raspberry Pi.

**8PSK profiles (HIGH8, TURBO8, INSANE8).** Slower than the APSK profiles at
the same symbol rate, but far more tolerant of an overdriven TX and of the
echoes of a station out of sight of the repeater: on the bench HIGH8 and
TURBO8 always received the file where HIGH+ failed. INSANE8 needs a good
signal (fails at 15 dB).

**128APSK and 256APSK profiles (HIGH, TURBO, INSANE 128/256).** The fastest
ones, for a very clean channel. Not searched by default: in full duplex on a
repeater the station's own carrier (145.000) gets into its receiver. Tick them
in the Settings on both stations to use them.

### QO-100 mode

**First change the mode**: *Settings → Channel family → QO-100 (NB
transponder, USB)*. Stop any transmission before; a running reception is
restarted. Each mode keeps its own settings (devices, PTT, levels, image,
profiles, radio) and gets them back when you return to it. To go back to the
repeaters, choose *FM (NBFM repeater)* again.

**Station**
- **Receive**: an SDR (ADALM-Pluto, SDRplay or RTL-SDR) behind a 10 GHz LNB.
  The frequencies shown are those of the satellite (10489.5 – 10490 MHz); the
  LNB oscillator (9750 MHz by default) is set in the Radio tab.
- **Transmit**: an ADALM-Pluto followed by a 2.4 GHz amplifier, or an SSB
  transmitter (USB) on a sound card.
- **The power limit of the Pluto** (*Max TX power*, -20 dB by default)
  protects the amplifier: nothing ever goes over it. On the downlink, stay
  below the level of the beacon.
- **Several Plutos**: add each one by its IP address in the Settings (SDR
  backends), with a name, or let *Search for Plutos* find those at the usual
  addresses. The automatic search can be turned off. Each Pluto keeps its own
  max TX power, TX powers, RX gain, squelch and S-meter settings, in each mode.

**Radio tab**
- **Frequency memories**: *NM CQ* tunes to 10489.934 MHz, the calling
  frequency. **+** keeps the present frequency under a short name; **✎**, then
  a memory, changes or deletes it.
- **Beacon lock**: with the LNB enabled, the receiver locks on the middle
  beacon (10489.750 MHz) and follows the drift of the LNB.
- **Tuning**: with an SDR receiver, a station up to 2 kHz off the tuning is
  found and decoded (*Band* 7 kHz, *RX shift* 2200 Hz). Closest to the tuning
  first: beyond 300 Hz, the strongest signal hides the others.
- **Band plan**: files can only be sent in the digimode (10489.580 –
  10489.650 MHz) and mixed (10489.865 – 10489.990 MHz) segments. Anywhere else
  the transmission is refused, with the reason.
- **Tune** sends a carrier to set the power.
- **SSB phone** (Pluto transmitter), in the SSB and mixed segments:
  microphone with its gain and level meter, speech compressor, its own power
  (*Voice power*, separate from the digital *TX power*), PTT by button or
  space bar held, 5 minutes at most.

**QO-100 profiles**

| Profile | Constellation | LDPC | Rs (Bd) | Centre (Hz) | Net (bit/s) |
|---|---|---|---|---|---|
| ULTRA   | QPSK    | 1/2 | 500 | 1450 | 404 |
| ROBUST  | QPSK    | 1/2 | 1000 | 1450 | 909 |
| NORMAL  | 8-PSK   | 1/2 | 1500 | 1450 | 2,071 |
| HIGH4   | QPSK    | 3/4 | 2000 | 1450 | 2,775 |
| HIGH8   | 8-PSK   | 3/4 | 2000 | 1450 | 4,163 |
| HIGH    | 16-APSK | 3/4 | 2000 | 1450 | 5,550 |
| HIGH+   | 32-APSK | 3/4 | 2000 | 1450 | 6,665 |
| TURBO4  | QPSK    | 3/4 | 2400 | 1500 | 3,338 |
| TURBO8  | 8-PSK   | 3/4 | 2400 | 1500 | 5,011 |
| TURBO   | 16-APSK | 3/4 | 2400 | 1500 | 6,683 |
| TURBO+  | 32-APSK | 3/4 | 2400 | 1500 | 8,020 |
| TURBO++ | 64-APSK | 3/4 | 2400 | 1500 | 9,466 |

The 2000 Bd profiles fit in an SSB filter of 2.7 kHz (300 – 2600 Hz). The
TURBO profiles (120 – 2880 Hz) need a wider receiver, an SDR. Some names also
exist in FM: they are different profiles, which do not interoperate.

### How it works

- **No preamble and no sync words.** Pseudo-random pilots spread over the
  whole signal carry all of the synchronisation. The 400 ms lead-in only opens
  the repeater and settles squelch and AGC.
- **Superframes of about 4 s**, each opened by a **CTRL block** (profile,
  session, index of its first block, counter). The receiver can lock onto any
  of them: missing the start of a transmission only loses the superframes
  missed.
- **Every LDPC block carries one identified RaptorQ packet.** It does not
  matter which ones are lost. "TX more" sends further blocks to top up the
  stations that missed some, also in another profile of the same LDPC rate.
- **Stateless receiver**: analysis windows of about 7 s, advancing by 1 s,
  each decoded from scratch. Equaliser solved by least squares on the known
  symbols, phase smoothed by Kalman-RTS, clock offset measured up to
  ±200 ppm.

WiMAX LDPC N=2304, DVB-S2/S2X APSK constellations. The frame format is
specified in [`docs/V5_FRAME_SPEC.md`](docs/V5_FRAME_SPEC.md), the simulator
bench in [`docs/BENCH.md`](docs/BENCH.md).

### ⚠ Sound card on Windows — make sure the default format is 48 kHz

**Symptom**: your sound card (typically a **SignaLink USB**, or any other
CM119-class USB box) shows up in *Settings → Receive device (RX)* without the
*✓48k* tag, and the *Start* button stays greyed out. The GUI shows for
instance `44100–44100 Hz` instead of `48000–48000 Hz`.

**Cause**: on Windows, the audio API (shared-mode WASAPI) does not expose the
real hardware formats — it only returns the **default format** set in the
device's Windows properties. If Windows is set to 44.1 kHz, the modem sees
44.1 kHz, full stop. The SignaLink's CM119 supports 48 kHz natively, but the
shared layer hides it.

**Fix (once per sound card):**

1. Right-click the speaker icon (notification area) → *Sounds*
   (or: Control Panel → Hardware and Sound → Sound).
2. **Recording** tab → double-click the card's entry (often
   `Microphone (USB Audio CODEC)`) → **Advanced** tab → *Default Format* →
   **"2 channel, 16 bit, 48000 Hz (DVD Quality)"** → *Apply* / *OK*.
3. **Playback** tab → same on the card's output (otherwise the transmitted
   signal is resampled 48 → 44.1 → 48 kHz, which damages the modem signal).
4. Close and reopen NewModem V5: the input now shows
   `48000–48000 Hz ✓48k` and *Start* becomes clickable.

This applies to every class-compliant USB audio interface (SignaLink,
RIGblaster, DigiRig, CM108/CM119 cables, etc.). The setting persists: redo it
only after changing the card or reinstalling Windows.

### Repository layout

```
crates/v5-dsp        Generic DSP (constellations, RRC, FFE, LDPC, ...)
crates/v5-phy        V5 physical layer (frame, transmitter, window decoder)
crates/v5-framing    Payload envelope, application header, RaptorQ
crates/v5-link       File -> packets -> PHY burst
crates/v5-worker     Real-time orchestration (streaming RX, TX, sessions, journal)
crates/io-audio      Sound cards (ALSA, cpal)
crates/sdr-*         SDR backends (PlutoSDR, RTL-SDR, SDRplay)
crates/collector     Collector server (soundings, journals)
apps/cli             `v5-modem` CLI (tx, rx, profiles, devices, sound)
apps/gui             `v5-modem-gui` Tauri 2 GUI
apps/bench           Comparison bench on the NBFM simulator
docs/                Frame spec, architecture, bench, changelog
study/               NBFM channel simulator (GNU Radio) and study tools
```

Details: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

### Build — Linux (Debian 12 / Ubuntu 22.04+)

**System packages:**

```bash
sudo apt update
sudo apt install -y \
    build-essential curl wget file pkg-config git clang \
    libwebkit2gtk-4.1-dev libxdo-dev libssl-dev \
    libayatana-appindicator3-dev librsvg2-dev \
    libasound2-dev squashfs-tools
```

`libwebkit2gtk-4.1-dev` is required by Tauri 2 (not `-4.0`), `libasound2-dev`
by ALSA audio, `clang` by `bindgen` (SDRplay headers), `squashfs-tools` by the
AppImage fix.

**SDRplay API (required to build the GUI)**: the GUI includes the SDRplay
backend, whose C headers are read at build time. Install the SDRplay API 3.x
from <https://www.sdrplay.com/api/> (headers in `/usr/local/include`, or
`SDRPLAY_API_INCLUDE_DIR=...`). At run time the library is loaded
dynamically: the GUI works without SDRplay installed. The CLI does not need
it.

**Rust toolchain** (through rustup; apt versions are too old):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
cargo install tauri-cli --version "^2" --locked
```

**CLI** (`v5-modem`, TX/RX through WAV files or a sound card):

```bash
cargo build --release -p v5-cli
./target/release/v5-modem --help
./target/release/v5-modem profiles
```

**GUI** (`v5-modem-gui`):

```bash
cd apps/gui/src-tauri
cargo tauri build --bundles deb,appimage
ls ../../../target/release/bundle/deb/ ../../../target/release/bundle/appimage/
```

**AppImage fix** (recent distributions: Arch, Fedora…). The AppImage built by
Tauri bundles part of the display stack but leaves EGL/Mesa to the host; that
mixture makes WebKitGTK abort (`EGL_BAD_PARAMETER`). The script strips those
libraries and repacks the AppImage:

```bash
scripts/fix_appimage_egl.sh \
    target/release/bundle/appimage/newmodem-v5_<ver>_amd64.AppImage \
    dist/<ver>/newmodem-v5_<ver>_amd64.AppImage
```

**Collector secret**: sounding and journal uploads are signed with an HMAC
secret read at build time from `apps/gui/src-tauri/secret.txt`. The file is
public and committed; it will be replaced if the collector gets abused.

**Flatpak**: see [`docs/FLATPAK.md`](docs/FLATPAK.md) (built from source,
without SDRplay).

**Binary tuned for the local machine** (not for distribution):

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --release -p v5-cli
```

### Build — Windows 10/11 (MSVC)

**Prerequisites:**

- Visual Studio 2022 Build Tools, *Desktop development with C++* workload.
- Microsoft Edge WebView2 Runtime (pre-installed on Windows 11).
- [rustup](https://rustup.rs/), toolchain `stable-x86_64-pc-windows-msvc`.
- LLVM for `bindgen`: `winget install --id LLVM.LLVM -e`
  (or point `LIBCLANG_PATH` at the folder holding `libclang.dll`).
- SDRplay API 3.x (`.msi` installer from <https://www.sdrplay.com/api/>):
  headers required to build the GUI, DLL optional at run time.
- Git for Windows.

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo install tauri-cli --version "^2" --locked

cargo build --release -p v5-cli          # target\release\v5-modem.exe

cd apps\gui\src-tauri
cargo tauri build --bundles nsis          # target\release\bundle\nsis\*-setup.exe
```

### Checks

```bash
scripts/check.sh      # rustfmt, clippy -D warnings, tests, forbidden terms
```

### License

NewModem V5 is free software, distributed under the **GNU General Public
License version 3 or later** (`GPL-3.0-or-later`). See
[LICENSE](LICENSE).

This is deliberate: the GPL guarantees that **every fork stays free**. If you
distribute a modified version — binaries included — you must provide its
source code under the same licence.

Two specifics, detailed in [NOTICE](NOTICE):

- **`crates/collector/` is AGPL-3.0-or-later.** It is an HTTP service meant to
  be hosted: the AGPL requires publishing modifications even when the software
  is only *made available over a network*, which the GPL alone does not. The
  collector is a standalone binary; this does not affect the modem's licence.
- **Additional permission under GPLv3 §7 for the SDRplay API**, which is
  proprietary. It explicitly allows distributing a build with SDRplay support.
  The API is loaded dynamically at run time and never included in the
  distributed binaries — users install it themselves.

The native libraries the program can use (librtlsdr, libiio, ALSA) are all
GPL-compatible; the list is in [NOTICE](NOTICE).

To contribute, see [CONTRIBUTING.md](CONTRIBUTING.md): the project uses a
**DCO** (`Signed-off-by`), not a CLA, so that nobody — not even the lead
author — can close the project unilaterally.

---

## Français

Modem pour transmettre des fichiers et des images en radioamateur, par les
**relais NBFM** ou par le **satellite QO-100** (transpondeur à bande étroite).
Modem mono-porteuse en diffusion (point-multipoint, sans retour ni ARQ), de
**404 bit/s** à **10,5 kbit/s** net en FM et à **9,5 kbit/s** sur QO-100. Les
fichiers sont protégés par un code fontaine RaptorQ : n'importe quel ensemble
suffisant de blocs reçus reconstitue le fichier, sans demander de répétition.

| Mode | Canal | Radio |
|---|---|---|
| **FM** (par défaut) | relais NBFM ou simplex | poste FM sur carte son, ou SDR |
| **QO-100** | transpondeur NB de QO-100, BLU (USB) | récepteur SDR derrière un LNB, émetteur ADALM-Pluto ou BLU |

> **⚠ Le mode se choisit dans les Paramètres.** Le programme démarre en FM.
> Pour aller sur QO-100 : *Paramètres → Famille de canal → **QO-100
> (transpondeur NB, USB)***. Les deux modes n'ont pas les mêmes profils et le
> mode n'est pas transmis : **l'émetteur et le récepteur doivent être réglés
> sur le même**, sinon rien n'est décodé.

### Mode FM

**Canal visé.** Mesuré de bout en bout via le relais HB9MM (4 stations) :

| Paramètre | Valeur |
|---|---|
| Bande utile (-3 dB) | ~560 – 2200 Hz |
| SNR audio | 15 – 30 dB |
| Niveau TX optimal | -6 à -9 dBFS |
| Dérive d'horloge carte son | jusqu'à ±200 ppm (‑105 ppm mesuré OTA) |

**Profils FM.** Tous les profils cochés sont détectés automatiquement à la
réception.

| Profil | Constellation | LDPC | Rs (Bd) | Centre (Hz) | Net (bit/s) |
|---|---|---|---|---|---|
| ULTRA   | QPSK     | 1/2 | 500  | 1200 | 404 |
| ROBUST  | QPSK     | 1/2 | 1000 | 1300 | 909 |
| NORMAL  | 8-PSK    | 1/2 | 1500 | 1400 | 2 071 |
| HIGH    | 16-APSK  | 3/4 | 2000 | 1500 | 5 550 |
| HIGH56  | 16-APSK  | 5/6 | 2000 | 1500 | 6 167 |
| HIGH+   | 32-APSK  | 3/4 | 2000 | 1500 | 6 665 |
| HIGH+56 | 32-APSK  | 5/6 | 2000 | 1500 | 7 406 |
| HIGH++  | 64-APSK  | 3/4 | 2000 | 1500 | 7 870 |
| TURBO+  | 32-APSK  | 3/4 | 2400 | 1740 | 8 020 |
| TURBO++ | 64-APSK  | 3/4 | 2400 | 1740 | 9 466 |
| INSANE+ | 32-APSK  | 3/4 | 2666,67 | 1900 | 8 923 |
| INSANE++| 64-APSK  | 3/4 | 2666,67 | 1900 | 10 537 |
| HIGH8   | 8-PSK    | 3/4 | 2000 | 1500 | 4 163 |
| TURBO8  | 8-PSK    | 3/4 | 2400 | 1740 | 5 011 |
| INSANE8 | 8-PSK    | 3/4 | 2666,67 | 1900 | 5 574 |
| HIGH128 | 128-APSK | 3/4 | 2000 | 1500 | 8 991 |
| HIGH256 | 256-APSK | 3/4 | 2000 | 1500 | 10 494 |
| TURBO128 | 128-APSK | 3/4 | 2400 | 1740 | 10 825 |
| TURBO256 | 256-APSK | 3/4 | 2400 | 1740 | 12 628 |
| INSANE128 | 128-APSK | 3/4 | 2666,67 | 1900 | 12 039 |
| INSANE256 | 256-APSK | 3/4 | 2666,67 | 1900 | 14 049 |
| HIGH4   | QPSK     | 3/4 | 2000 | 1500 | 2 775 |
| TURBO4  | QPSK     | 3/4 | 2400 | 1740 | 3 338 |
| INSANE4 | QPSK     | 3/4 | 2666,67 | 1900 | 3 716 |

**Vitesses fixes.** Chaque profil a sa vitesse : la famille HIGH à 2000 Bd,
TURBO à 2400 Bd (bande 300 – 3180 Hz) et INSANE à 2666,67 Bd (300 – 3500 Hz).
Ces profils sont faits pour le FM : sur le relais HB9MM, les essais des 4 et
5 décembre 2026 n'ont perdu qu'un bloc sur 6762 de 1714 à 2667 Bd
([rapport](docs/symbol_rate_trials.html)). Le récepteur cherche tous les
profils cochés dans les Paramètres (par défaut tous sauf HIGH56, HIGH+56 et
les profils 128/256APSK) ;
décocher ceux qu'on n'utilise pas allège le calcul sur un Raspberry Pi.

**Profils 8PSK (HIGH8, TURBO8, INSANE8).** Plus lents que les APSK à la même
vitesse de symboles, mais bien plus tolérants à un niveau TX trop fort et
aux échos d'une station hors vue du relais : au banc, HIGH8 et TURBO8 ont
toujours reçu le fichier là où HIGH+ échouait. INSANE8 demande un bon
signal (échec à 15 dB).

**Profils 128APSK et 256APSK (HIGH, TURBO, INSANE 128/256).** Les plus
rapides, pour un canal très propre. Pas cherchés par défaut : en full duplex
sur un relais, la porteuse de la station (145.000) revient dans son
récepteur. Les cocher dans les Paramètres, sur les deux stations, pour les
utiliser.

### Mode QO-100

**D'abord changer de mode** : *Paramètres → Famille de canal → QO-100
(transpondeur NB, USB)*. Arrêter l'émission avant ; la réception en cours est
relancée. Chaque mode garde ses propres réglages (périphériques, PTT, niveaux,
image, profils, radio) et les retrouve quand on y revient. Pour retourner sur
les relais, choisir de nouveau *FM (relais NBFM)*.

**Station**
- **Réception** : un SDR (ADALM-Pluto, SDRplay ou RTL-SDR) derrière un LNB
  10 GHz. Les fréquences affichées sont celles du satellite (10489,5 –
  10490 MHz) ; l'oscillateur du LNB (9750 MHz par défaut) se règle dans
  l'onglet Radio.
- **Émission** : un ADALM-Pluto suivi d'un amplificateur 2,4 GHz, ou un
  émetteur BLU (USB) sur carte son.
- **La limite de puissance du Pluto** (*Puissance TX max*, -20 dB par défaut)
  protège l'amplificateur : rien ne la dépasse jamais. Sur la descente, rester
  sous le niveau de la balise.
- **Plusieurs Pluto** : ajouter chacun par son adresse IP dans les Paramètres
  (backends SDR), avec un nom, ou laisser *Rechercher les Pluto* trouver ceux aux
  adresses habituelles. La recherche automatique peut être désactivée. Chaque
  Pluto garde sa puissance TX max, ses puissances d'émission, son gain RX, son
  squelch et ses réglages de S-mètre, dans chaque mode.

**Onglet Radio**
- **Mémoires de fréquences** : *NM CQ* accorde sur 10489,934 MHz, la fréquence
  d'appel. **+** garde la fréquence en cours sous un nom court ; **✎**, puis une
  mémoire, la modifie ou la supprime.
- **Verrouillage sur la balise** : LNB activé, le récepteur s'accroche à la
  balise du milieu (10489,750 MHz) et suit la dérive du LNB.
- **Accord** : avec un récepteur SDR, une station jusqu'à 2 kHz de l'accord
  est trouvée et décodée (*Bande* 7 kHz ; le *Décal. RX*, 2200 Hz, suit la
  bande). Le plus près de
  l'accord passe d'abord ; au-delà de 300 Hz, le signal le plus fort masque les
  autres.
- **Plan de bande** : les fichiers ne s'émettent que dans les segments
  digimodes (10489,580 – 10489,650 MHz) et mixte (10489,865 – 10489,990 MHz).
  Ailleurs, l'émission est refusée et la raison affichée.
- **Tune** émet une porteuse pour régler la puissance.
- **Phonie BLU** (émission par Pluto), dans les segments SSB et mixte : micro
  avec gain et vumètre, compresseur de parole, puissance propre (*Puiss.
  voix*, séparée de la *Puiss. TX* du numérique), PTT par bouton ou barre
  d'espace maintenue, 5 minutes au plus.

**Profils QO-100**

| Profil | Constellation | LDPC | Rs (Bd) | Centre (Hz) | Net (bit/s) |
|---|---|---|---|---|---|
| ULTRA   | QPSK    | 1/2 | 500 | 1450 | 404 |
| ROBUST  | QPSK    | 1/2 | 1000 | 1450 | 909 |
| NORMAL  | 8-PSK   | 1/2 | 1500 | 1450 | 2 071 |
| HIGH4   | QPSK    | 3/4 | 2000 | 1450 | 2 775 |
| HIGH8   | 8-PSK   | 3/4 | 2000 | 1450 | 4 163 |
| HIGH    | 16-APSK | 3/4 | 2000 | 1450 | 5 550 |
| HIGH+   | 32-APSK | 3/4 | 2000 | 1450 | 6 665 |
| TURBO4  | QPSK    | 3/4 | 2400 | 1500 | 3 338 |
| TURBO8  | 8-PSK   | 3/4 | 2400 | 1500 | 5 011 |
| TURBO   | 16-APSK | 3/4 | 2400 | 1500 | 6 683 |
| TURBO+  | 32-APSK | 3/4 | 2400 | 1500 | 8 020 |
| TURBO++ | 64-APSK | 3/4 | 2400 | 1500 | 9 466 |

Les profils à 2000 Bd passent dans un filtre BLU de 2,7 kHz (300 – 2600 Hz).
Les profils TURBO (120 – 2880 Hz) demandent un récepteur plus large, un SDR.
Certains noms existent aussi en FM : ce sont des profils différents, qui ne
sont pas compatibles entre eux.

### Fonctionnement

- **Ni préambule ni mots de synchronisation.** Des pilotes pseudo-aléatoires
  répartis dans tout le signal portent toute la synchronisation. Les 400 ms
  d'ouverture ne servent qu'à ouvrir le relais et à stabiliser squelch et AGC.
- **Supertrames d'environ 4 s**, chacune ouverte par un **bloc CTRL** (profil,
  session, numéro du premier bloc, compteur). Le récepteur peut s'accrocher à
  n'importe laquelle : rater le début d'une transmission ne fait perdre que
  les supertrames manquées.
- **Chaque bloc LDPC transporte un paquet RaptorQ identifié.** Peu importe
  lesquels manquent. « TX more » envoie des blocs supplémentaires pour
  compléter les stations qui n'ont pas tout reçu, aussi dans un autre profil
  de même taux LDPC.
- **Récepteur sans état** : fenêtres d'analyse d'environ 7 s, avançant de 1 s,
  chacune décodée de zéro. Égaliseur calculé par moindres carrés sur les
  symboles connus, phase lissée par Kalman-RTS, dérive d'horloge mesurée
  jusqu'à ±200 ppm.

LDPC WiMAX N=2304, constellations APSK DVB-S2/S2X. Le format de trame est
spécifié dans [`docs/V5_FRAME_SPEC.md`](docs/V5_FRAME_SPEC.md), le banc sur
simulateur dans [`docs/BENCH.md`](docs/BENCH.md).

### ⚠ Carte son sous Windows — vérifier le format à 48 kHz

**Symptôme** : votre carte son (typiquement **SignaLink USB**, ou tout autre
boîtier USB de type CM119) apparaît dans *Paramètres → Périphérique réception
(RX)* sans le tag *✓48k*, et le bouton *Démarrer* reste grisé. La GUI affiche
par exemple `44100–44100 Hz` au lieu de `48000–48000 Hz`.

**Cause** : sur Windows, l'API audio (WASAPI partagé) n'expose pas les
formats réels du matériel — elle ne renvoie que le **format par défaut**
configuré dans les propriétés Windows du périphérique. Si Windows est réglé en
44,1 kHz, le modem voit 44,1 kHz, point. Le CM119 du SignaLink supporte
nativement 48 kHz, mais la couche partagée le masque.

**Correctif (une fois par carte son) :**

1. Clic droit sur l'icône haut-parleur (zone de notification) → *Sons*
   (ou : Panneau de configuration → Matériel et audio → Son).
2. Onglet **Enregistrement** → double-clic sur l'entrée de la carte
   (souvent `Microphone (USB Audio CODEC)`) → onglet **Avancé** → liste
   *Format par défaut* → **« 2 canaux, 16 bits, 48000 Hz (qualité DVD) »**
   → *Appliquer* / *OK*.
3. Onglet **Lecture** → même chose sur la sortie de la carte (sinon l'émission
   est rééchantillonnée 48 → 44,1 → 48 kHz, ce qui abîme le signal modem).
4. Fermer puis rouvrir NewModem V5 : l'entrée affiche maintenant
   `48000–48000 Hz ✓48k` et *Démarrer* devient cliquable.

Valable pour toutes les interfaces audio USB de classe standard (SignaLink,
RIGblaster, DigiRig, câbles CM108/CM119, etc.). Le réglage est persistant : à
refaire seulement en cas de changement de carte ou de réinstallation de
Windows.

### Structure du dépôt

```
crates/v5-dsp        DSP générique (constellations, RRC, FFE, LDPC, ...)
crates/v5-phy        Couche physique V5 (trame, émetteur, décodeur de fenêtre)
crates/v5-framing    Enveloppe, en-tête applicatif, RaptorQ
crates/v5-link       Fichier -> paquets -> rafale PHY
crates/v5-worker     Orchestration temps réel (RX en flux, TX, sessions, journal)
crates/io-audio      Cartes son (ALSA, cpal)
crates/sdr-*         Backends SDR (PlutoSDR, RTL-SDR, SDRplay)
crates/collector     Serveur collecteur (sondages, journaux)
apps/cli             CLI `v5-modem` (tx, rx, profiles, devices, sound)
apps/gui             GUI Tauri 2 `v5-modem-gui`
apps/bench           Banc de comparaison sur simulateur NBFM
docs/                Spécification de trame, architecture, banc, changelog
study/               Simulateur de canal NBFM (GNU Radio) et outils d'étude
```

Détails : [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

### Build — Linux (Debian 12 / Ubuntu 22.04+)

**Dépendances système :**

```bash
sudo apt update
sudo apt install -y \
    build-essential curl wget file pkg-config git clang \
    libwebkit2gtk-4.1-dev libxdo-dev libssl-dev \
    libayatana-appindicator3-dev librsvg2-dev \
    libasound2-dev squashfs-tools
```

`libwebkit2gtk-4.1-dev` est requis par Tauri 2 (pas `-4.0`), `libasound2-dev`
par l'audio ALSA, `clang` par `bindgen` (en-têtes SDRplay), `squashfs-tools`
par le correctif de l'AppImage.

**API SDRplay (requise pour compiler la GUI)** : la GUI inclut le backend
SDRplay, dont les en-têtes C sont lus à la compilation. Installer l'API
SDRplay 3.x depuis <https://www.sdrplay.com/api/> (en-têtes dans
`/usr/local/include`, ou `SDRPLAY_API_INCLUDE_DIR=...`). À l'exécution, la
bibliothèque est chargée dynamiquement : la GUI fonctionne sans SDRplay
installé. Le CLI n'en a pas besoin.

**Toolchain Rust** (via rustup ; les versions apt sont trop anciennes) :

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
cargo install tauri-cli --version "^2" --locked
```

**CLI** (`v5-modem`, TX/RX par WAV ou carte son) :

```bash
cargo build --release -p v5-cli
./target/release/v5-modem --help
./target/release/v5-modem profiles
```

**GUI** (`v5-modem-gui`) :

```bash
cd apps/gui/src-tauri
cargo tauri build --bundles deb,appimage
ls ../../../target/release/bundle/deb/ ../../../target/release/bundle/appimage/
```

**Correctif AppImage** (distributions récentes : Arch, Fedora…). L'AppImage
produite par Tauri embarque une partie de la pile d'affichage mais laisse
EGL/Mesa à l'hôte ; ce mélange fait planter WebKitGTK (`EGL_BAD_PARAMETER`).
Le script retire ces bibliothèques et reconstruit l'AppImage :

```bash
scripts/fix_appimage_egl.sh \
    target/release/bundle/appimage/newmodem-v5_<ver>_amd64.AppImage \
    dist/<ver>/newmodem-v5_<ver>_amd64.AppImage
```

**Secret du collecteur** : l'envoi des sondages et des journaux est signé par
un secret HMAC lu à la compilation dans `apps/gui/src-tauri/secret.txt`. Ce
fichier est public et versionné ; il sera changé si le collecteur est abusé.

**Flatpak** : voir [`docs/FLATPAK.md`](docs/FLATPAK.md) (compilé depuis les
sources, sans SDRplay).

**Binaire optimisé pour la machine locale** (non distribuable) :

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --release -p v5-cli
```

### Build — Windows 10/11 (MSVC)

**Pré-requis :**

- Visual Studio 2022 Build Tools, workload *Desktop development with C++*.
- Microsoft Edge WebView2 Runtime (pré-installé sur Windows 11).
- [rustup](https://rustup.rs/), toolchain `stable-x86_64-pc-windows-msvc`.
- LLVM pour `bindgen` : `winget install --id LLVM.LLVM -e`
  (sinon `LIBCLANG_PATH` vers le dossier de `libclang.dll`).
- API SDRplay 3.x (installeur `.msi` de <https://www.sdrplay.com/api/>) :
  en-têtes requis pour compiler la GUI, DLL facultative à l'exécution.
- Git for Windows.

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo install tauri-cli --version "^2" --locked

cargo build --release -p v5-cli          # target\release\v5-modem.exe

cd apps\gui\src-tauri
cargo tauri build --bundles nsis          # target\release\bundle\nsis\*-setup.exe
```

### Vérifications

```bash
scripts/check.sh      # rustfmt, clippy -D warnings, tests, termes interdits
```

### Licence

NewModem V5 est un logiciel libre, distribué sous **GNU General Public License
version 3 ou ultérieure** (`GPL-3.0-or-later`). Voir le fichier
[LICENSE](LICENSE).

Ce choix est délibéré : la GPL garantit que **tout fork reste libre**. Si vous
distribuez une version modifiée — binaire compris — vous devez en fournir le
code source sous la même licence.

Deux particularités, détaillées dans [NOTICE](NOTICE) :

- **`crates/collector/` est sous AGPL-3.0-or-later.** C'est un service HTTP
  destiné à être hébergé : l'AGPL impose de publier les modifications même
  lorsque le logiciel n'est que *mis à disposition par le réseau*, ce que la
  GPL seule n'exige pas. Le collecteur est un binaire autonome, cela n'affecte
  pas la licence du modem.
- **Permission additionnelle GPLv3 §7 pour l'API SDRplay**, qui est
  propriétaire. Elle autorise explicitement la distribution d'un build avec
  support SDRplay. L'API est chargée dynamiquement à l'exécution et n'est
  jamais incluse dans les binaires distribués — l'utilisateur l'installe
  lui-même.

Les bibliothèques natives utilisables (librtlsdr, libiio, ALSA) sont toutes
compatibles GPL ; la liste figure dans [NOTICE](NOTICE).

Pour contribuer, voir [CONTRIBUTING.md](CONTRIBUTING.md) : le projet utilise un
**DCO** (`Signed-off-by`) et non un CLA, afin que personne — pas même l'auteur
principal — ne puisse refermer le projet unilatéralement.
