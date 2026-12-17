# NewModem V5

> **Ce projet remplace [NewModem](https://github.com/hb9tob/NewModem).**
> NewModem (versions 0.x) n'évolue plus ; V5 est son successeur. Les deux
> **ne sont pas compatibles** : les deux stations doivent utiliser V5.
>
> **This project replaces [NewModem](https://github.com/hb9tob/NewModem).**
> NewModem (0.x releases) is no longer developed; V5 is its successor. The two
> **do not interoperate**: both stations need V5.
>
> ℹ️ Dernière version publiée / latest release: **5.1.1** —
> [Releases](https://github.com/hb9tob/NewmodemV5/releases/latest)
> (Windows `.exe` et zip portable, Linux `.deb` et AppImage, Raspberry Pi `.deb`).
>
> 📖 **Installation pas à pas (débutants) : [INSTALL.md](INSTALL.md)**
> — step-by-step install guide (French).

[Français](#français) — [English](#english)

---

## Français

Modem audio pour transmettre des fichiers et des images par relais NBFM
radioamateur. Modem mono-porteuse en diffusion (point-multipoint, sans
retour ni ARQ) : de **404 bit/s** (ULTRA) à **7,9 kbit/s** net (HIGH++ à
2000 Bd, jusqu'à 10,5 kbit/s à 2666,67 Bd) dans la bande audio d'un relais FM. Les fichiers sont protégés par un code fontaine
RaptorQ : n'importe quel ensemble suffisant de blocs reçus reconstitue le
fichier, sans demander de répétition.

### Canal visé

Mesuré de bout en bout via le relais HB9MM (4 stations) :

| Paramètre | Valeur |
|---|---|
| Bande utile (-3 dB) | ~560 – 2200 Hz |
| SNR audio | 15 – 30 dB |
| Niveau TX optimal | -6 à -9 dBFS |
| Dérive d'horloge carte son | jusqu'à ±200 ppm (‑105 ppm mesuré OTA) |

### Profils

Tous les profils sont détectés automatiquement à la réception : il n'y a plus
de profil « forcé » ni expérimental.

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
| HIGH4   | QPSK     | 3/4 | 2000 | 1500 | 2 775 |
| TURBO4  | QPSK     | 3/4 | 2400 | 1740 | 3 338 |
| INSANE4 | QPSK     | 3/4 | 2666,67 | 1900 | 3 716 |

**Vitesses fixes.** Chaque profil a sa vitesse : la famille HIGH à 2000 Bd,
TURBO à 2400 Bd (bande 300 – 3180 Hz) et INSANE à 2666,67 Bd (300 – 3500 Hz).
Ces profils sont faits pour le FM : sur le relais HB9MM, les essais des 4 et
5 décembre 2026 n'ont perdu qu'un bloc sur 6762 de 1714 à 2667 Bd
([rapport](docs/symbol_rate_trials.html)). Le récepteur cherche tous les
profils cochés dans les Paramètres (tous par défaut) ; décocher ceux qu'on
n'utilise pas allège le calcul sur un Raspberry Pi.

**Profils 8PSK (HIGH8, TURBO8, INSANE8).** Plus lents que les APSK à la même
vitesse de symboles, mais bien plus tolérants à un niveau TX trop fort et
aux échos d'une station hors vue du relais : au banc, HIGH8 et TURBO8 ont
toujours reçu le fichier là où HIGH+ échouait. INSANE8 demande un bon
signal (échec à 15 dB).

LDPC WiMAX N=2304, constellations APSK DVB-S2/S2X. Le format de trame est
spécifié dans [`docs/V5_FRAME_SPEC.md`](docs/V5_FRAME_SPEC.md).

### Évolutions par rapport à NewModem (0.x)

**Nouvelle trame**
- **Plus de préambule ni de mots de synchronisation.** Des pilotes pseudo-aléatoires
  répartis dans tout le signal portent toute la synchronisation (détection,
  timing, dérive d'horloge, égalisation, phase). Les 400 ms d'ouverture ne
  servent qu'à ouvrir le relais et à stabiliser squelch et AGC.
- **Supertrames d'environ 4 s**, chacune ouverte par un **bloc CTRL** (profil,
  session, numéro du premier bloc, compteur). Le récepteur peut s'accrocher à
  n'importe quelle supertrame : rater le début d'une transmission ne fait
  perdre que les supertrames manquées.
- **En-tête applicatif (META) toujours en QPSK LDPC 1/2**, quel que soit le
  profil, donc décodable par tout récepteur capable de décoder les données.
- **Chaque bloc LDPC transporte un paquet RaptorQ identifié** (ESI). Les blocs
  sont dédoublonnés à la réception ; peu importe lesquels manquent. « TX more »
  envoie des blocs supplémentaires pour compléter les stations qui n'ont pas
  tout reçu.
- **Identifiant de session lié au profil** : le même fichier envoyé dans deux
  profils donne deux sessions distinctes, jamais mélangées.
- **Profils** : HIGH+56 et HIGH++ deviennent standard et auto-détectés ; les
  profils expérimentaux FAST et MEGA sont retirés.

**Nouveau récepteur**
- **Fenêtres d'analyse sans état** (environ 7 s, avançant de 1 s), chacune
  décodée de zéro : pas d'état de boucle qui dérive ou se perd au milieu d'une
  transmission.
- **Égaliseur T/2 calculé par moindres carrés** sur tous les symboles connus de
  la supertrame (pilotes et CTRL), sans phase de convergence ; **phase lissée
  par Kalman-RTS** au lieu d'une boucle à décision (DD-PLL).
- **Dérive d'horloge mesurée** par ajustement linéaire sur la supertrame,
  ±200 ppm.
- **Charge CPU très faible** : environ 2 à 5 % d'un cœur sur un i5 portable,
  contre près de 100 % pour l'ancien récepteur qui redécodait toute la capture.
  Contrepartie : le premier bloc décodé arrive environ 5 s après le début de la
  transmission (1 à 4 s avec l'ancien modem).
- **Plus robuste** : sur le banc du simulateur NBFM (17 scénarios, fichier de
  30 ko, RaptorQ 10 %), à 15 dB de SNR, HIGH+ reconstitue 16 fichiers sur 17
  contre 10 sur 17 pour l'ancien modem au même profil. Voir
  [`docs/BENCH.md`](docs/BENCH.md) et `results/`.
- **Sur l'air** : premiers essais via le relais HB9MM, les huit profils
  décodés, tous les blocs envoyés reçus, Es/N0 21 à 32 dB.

**Interface**
- Onglet RX : Es/N0 par bloc et moyen sur la transmission, nombre de blocs,
  blocs RaptorQ en surplus, constellation et suivi de phase.
- Journal technique du modem, proposé à l'envoi vers le collecteur en
  quittant (rien n'est envoyé sans accord).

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

**Secret du collecteur (facultatif)** : l'envoi des sondages et des journaux
est signé par un secret HMAC lu à la compilation dans
`apps/gui/src-tauri/secret.txt` (hors git). Sans ce fichier, un secret factice
est créé : la GUI fonctionne, mais le collecteur refuse les envois.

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
version 3 ou ultérieure** (`GPL-3.0-or-later`), comme NewModem. Voir le fichier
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

---

## English

Audio modem for sending files and pictures through amateur-radio NBFM
repeaters. Single-carrier broadcast modem (point-to-multipoint, no return
channel, no ARQ): from **404 bit/s** (ULTRA) to **7.9 kbit/s** net (HIGH++ at
2000 Bd, up to 10.5 kbit/s at 2666.67 Bd) inside the audio passband of an FM
repeater. Files are protected by a RaptorQ
fountain code: any large enough set of received blocks rebuilds the file, with
no repeat request.

### Target channel

Measured end to end through the HB9MM repeater (4 stations):

| Parameter | Value |
|---|---|
| Usable band (-3 dB) | ~560 – 2200 Hz |
| Audio SNR | 15 – 30 dB |
| TX sweet spot | -6 to -9 dBFS |
| Sound-card clock offset | up to ±200 ppm (-105 ppm measured on air) |

### Profiles

Every profile is detected automatically on receive: there are no "forced" or
experimental profiles any more.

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
| HIGH4   | QPSK     | 3/4 | 2000 | 1500 | 2,775 |
| TURBO4  | QPSK     | 3/4 | 2400 | 1740 | 3,338 |
| INSANE4 | QPSK     | 3/4 | 2666.67 | 1900 | 3,716 |

**Fixed rates.** Every profile has its own rate: the HIGH family at 2000 Bd,
TURBO at 2400 Bd (band 300 – 3180 Hz) and INSANE at 2666.67 Bd
(300 – 3500 Hz). These profiles target FM: through the HB9MM repeater, the
trials of 4 and 5 December 2026 lost one block in 6762 from 1714 to 2667 Bd
([report](docs/symbol_rate_trials.html)). The receiver searches every profile
ticked in the Settings (all by default); unticking the unused ones lightens
the load on a Raspberry Pi.

**8PSK profiles (HIGH8, TURBO8, INSANE8).** Slower than the APSK profiles at
the same symbol rate, but far more tolerant of an overdriven TX and of the
echoes of a station out of sight of the repeater: on the bench HIGH8 and
TURBO8 always received the file where HIGH+ failed. INSANE8 needs a good
signal (fails at 15 dB).

WiMAX LDPC N=2304, DVB-S2/S2X APSK constellations. The frame format is
specified in [`docs/V5_FRAME_SPEC.md`](docs/V5_FRAME_SPEC.md).

### What changed from NewModem (0.x)

**New frame**
- **No preamble and no sync words.** Pseudo-random pilots spread over the
  whole signal carry all of the synchronisation (detection, timing, clock
  offset, equalisation, phase). The 400 ms lead-in only opens the repeater and
  settles squelch and AGC.
- **Superframes of about 4 s**, each opened by a **CTRL block** (profile,
  session, index of its first block, counter). The receiver can lock onto any
  superframe: missing the start of a transmission only loses the superframes
  missed.
- **Application header (META) always in QPSK with LDPC 1/2**, whatever the
  profile, so any receiver able to decode the data can decode it.
- **Every LDPC block carries one identified RaptorQ packet** (ESI). Blocks are
  de-duplicated on receive; it does not matter which ones are lost. "TX more"
  sends further blocks to top up the stations that missed some.
- **Session identifier tied to the profile**: the same file sent with two
  profiles gives two separate sessions that never merge.
- **Profiles**: HIGH+56 and HIGH++ become standard and auto-detected; the
  experimental FAST and MEGA profiles are dropped.

**New receiver**
- **Stateless analysis windows** (about 7 s, advancing by 1 s), each decoded
  from scratch: no loop state that drifts or gets lost in the middle of a
  transmission.
- **T/2 equaliser solved by least squares** on every known symbol of the
  superframe (pilots and CTRL), with no convergence phase; **phase smoothed by
  Kalman-RTS** instead of a decision-directed loop (DD-PLL).
- **Clock offset measured** by a line fit over the superframe, ±200 ppm.
- **Very low CPU load**: about 2 to 5 % of one core on a laptop i5, against
  close to 100 % for the previous receiver, which re-decoded the whole capture.
  Trade-off: the first block is decoded about 5 s after the transmission
  starts (1 to 4 s with the previous modem).
- **More robust**: on the NBFM simulator bench (17 scenarios, 30 kB file,
  RaptorQ 10 %), at 15 dB SNR, HIGH+ rebuilds 16 files out of 17 against 10
  out of 17 for the previous modem at the same profile. See
  [`docs/BENCH.md`](docs/BENCH.md) and `results/`.
- **On air**: first tests through the HB9MM repeater, all eight profiles
  decoded, every block sent received, Es/N0 21 to 32 dB.

**User interface**
- RX tab: Es/N0 per block and averaged over the transmission, block count,
  surplus RaptorQ blocks, constellation and phase tracking.
- Technical modem journal, offered for upload to the collector on exit
  (nothing is sent without consent).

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

**Collector secret (optional)**: sounding and journal uploads are signed with
an HMAC secret read at build time from `apps/gui/src-tauri/secret.txt` (not in
git). Without it a placeholder is created: the GUI works, but the collector
refuses the uploads.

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
License version 3 or later** (`GPL-3.0-or-later`), like NewModem. See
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
