# Building the Flatpak

The Flatpak of the GUI is built from source, offline, the way Flathub builds
it. App id: `io.github.hb9tob.NewModemV5`.

The TNC window has its own Flatpak, app id `io.github.hb9tob.NewModemV5.TNC`,
with the same files under that name (`packaging/flatpak/io.github.hb9tob.NewModemV5.TNC.*`)
and the same `cargo-sources.json`. Build it with the app id as second argument:

```bash
scripts/build_flatpak.sh dist/<ver>/NewModemV5-TNC_<ver>_x86_64.flatpak io.github.hb9tob.NewModemV5.TNC
```

It gives X11 (the TNC forces `GDK_BACKEND=x11`, like the modem),
sound, devices (serial and CM108 PTT) and the network (TCP port 8300 for Pat);
no librtlsdr, no home folder. Its settings live in
`~/.var/app/io.github.hb9tob.NewModemV5.TNC/config/newmodem-v5-tnc/`.

Files:

| File | Role |
|---|---|
| `packaging/flatpak/io.github.hb9tob.NewModemV5.yml` | Manifest (builds the local checkout, `type: dir`) |
| `packaging/flatpak/cargo-sources.json` | Every crate of `Cargo.lock`, vendored for the offline build |
| `packaging/flatpak/io.github.hb9tob.NewModemV5.desktop` | Desktop entry |
| `packaging/flatpak/io.github.hb9tob.NewModemV5.metainfo.xml` | AppStream metadata (description, screenshot, releases) |
| `docs/rx.png` | Screenshot referenced by the metainfo (raw GitHub URL on `main`) |
| `scripts/build_flatpak.sh` | Build + bundle |

What the Flatpak contains and does not contain:

- The GUI built with `--no-default-features`: **no SDRplay** (its closed SDK
  headers cannot be in the build; the `sdrplay` cargo feature is the single
  exception of CLAUDE.md rule 2). RTL-SDR, Pluto and sound cards work.
- librtlsdr from the RTL-SDR Blog fork (V4 support), built in the manifest.
- Runtime GNOME 51 (freedesktop 26.08), which provides WebKitGTK 4.1.

## 1. One-time setup

Everything goes in the user installation, no root needed:

```bash
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.flatpak.Builder \
    org.gnome.Platform//51 org.gnome.Sdk//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
```

Use `org.flatpak.Builder` (the flatpak-builder Flathub uses, with
`flatpak-builder-lint`), not the distro `flatpak-builder`: Debian 12 ships
1.2.3, which calls `appstream-compose`, gone from current SDKs.

On a runtime bump, the rust-stable branch must match the freedesktop base of
the GNOME runtime: `flatpak remote-info --user --show-metadata flathub
org.gnome.Platform//<N>` lists it (e.g. GNOME 51 -> 26.08).

## 2. After a Cargo.lock change: regenerate cargo-sources.json

The build is offline: a crate missing from `cargo-sources.json` fails the
build. Regenerate it whenever `Cargo.lock` changes, with
`flatpak-cargo-generator.py` from
<https://github.com/flatpak/flatpak-builder-tools> (`cargo/`). It needs
`aiohttp`, `PyYAML` and `tomlkit`; the host has no pip, so run it with the
Python of the GNOME SDK (network access needed to fetch crate checksums):

```bash
S=$(mktemp -d)
git clone --depth 1 https://github.com/flatpak/flatpak-builder-tools "$S/fbt"
flatpak run --user --share=network --filesystem="$S" --filesystem="$PWD" \
    --command=sh org.gnome.Sdk//51 -c "
  python3 -m pip install -q --target $S/pylib 'aiohttp<4' 'PyYAML<7' 'tomlkit>=0.13.3,<1' &&
  PYTHONPATH=$S/pylib python3 $S/fbt/cargo/flatpak-cargo-generator.py \
      Cargo.lock -o packaging/flatpak/cargo-sources.json"
```

Commit the new `cargo-sources.json` with the `Cargo.lock` change.

## 3. Build

```bash
scripts/build_flatpak.sh dist/<ver>/NewModemV5_<ver>_x86_64.flatpak
```

- Cargo runs with `$CARGO_BUILD_JOBS` jobs, default 2: the release profile is
  fat LTO and the Surface has little RAM. A full build takes about 10 to
  20 minutes there.
- Work files go to `target/flatpak/` (state, build dir, ostree repo). Delete
  `target/flatpak/repo` before a lint run so that it holds only this app.
- The build copies the checkout minus `target`, `dist`, `results`, `study`.
- To pause a long build (to free the CPU), send `SIGSTOP` to the children of
  `flatpak-builder` and `SIGCONT` later. Stopping it restarts the cargo build
  from scratch: only finished modules are cached.

## 4. Test

```bash
flatpak install --user -y --reinstall dist/<ver>/NewModemV5_<ver>_x86_64.flatpak
flatpak run io.github.hb9tob.NewModemV5
```

Check:

- **GPU rendering**: the Radio-tab spectrum must be fluid. The web process
  (`WebKitWebProcess`) must map `libgallium` and stay well under 100 % CPU:
  ```bash
  for p in $(pgrep -f WebKitWebProcess); do
    tr '\0' '\n' </proc/$p/environ | grep -q FLATPAK_ID=io.github || continue
    ps -o %cpu= -p $p; grep -oE '/[^ ]*gallium[^ ]*\.so' /proc/$p/maps | sort -u
  done
  ```
- **RTL-SDR**: the dongle shows in the Settings device list and opens. Close
  any other instance first (one process at a time can hold the dongle). A
  quick check without the GUI, with a small ctypes script that calls
  `rtlsdr_get_device_count` / `rtlsdr_open` on `librtlsdr.so.0`:
  `flatpak run --filesystem=<dir>:ro --command=python3 io.github.hb9tob.NewModemV5 -I <dir>/probe.py`.
- Settings and journals live in `~/.var/app/io.github.hb9tob.NewModemV5/`,
  apart from the .deb ones. Mark the journal of a smoke run handled
  (`touch .../journals/journal-*/handled`).

## 5. Lint

```bash
flatpak run --command=flatpak-builder-lint org.flatpak.Builder \
    manifest packaging/flatpak/io.github.hb9tob.NewModemV5.yml
flatpak run --command=flatpak-builder-lint org.flatpak.Builder repo target/flatpak/repo
```

The manifest check must be clean. The repo check reports
`appstream-external-screenshot-url` and
`appstream-screenshots-not-mirrored-in-ostree` on a local build: the
screenshot is mirrored by the Flathub build itself, ignore those two.
`runtime-update-available-*` means a newer GNOME runtime exists: bump
`runtime-version` (and the rust-stable branch, section 1).

## 6. Attach to a GitHub release

```bash
gh release upload <ver> dist/<ver>/NewModemV5_<ver>_x86_64.flatpak --clobber
```

and list it in the `## Artifacts` section of the release notes:
`flatpak install --user ./NewModemV5_<ver>_x86_64.flatpak` (the GNOME runtime
is fetched from Flathub). Release 5.5.0 still carries the older
`newmodem-v5_5.5.0_x86_64.flatpak` (app id `org.hb9tob.newmodem-v5`, the .deb
binary repackaged); it is not built any more.

## 7. Flathub submission (first time)

1. Tag a version that contains the packaging (`packaging/flatpak/`).
2. Add a `<release>` entry for it in the metainfo.
3. Fork <https://github.com/flathub/flathub>, branch from `new-pr`, add:
   - the manifest, with the `type: dir` source of the `newmodem-v5` module
     replaced by
     ```yaml
     - type: git
       url: https://github.com/hb9tob/NewmodemV5
       tag: <ver>
       commit: <full sha of the tag>
     ```
     and `cargo-sources.json` next to it;
   - nothing else (the desktop file, metainfo and icons come from the tag).
4. Open the PR against `new-pr`. Expect questions on the permissions:
   - `--device=all`: SDR USB dongles (RTL-SDR), serial and CM108 HID PTT;
   - `--filesystem=home`: the folder where received files are saved is
     chosen by the user, anywhere in the home folder;
   - `--share=network`: ADALM-Pluto over iiod/TCP and the collector uploads;
   - `--socket=x11` without Wayland: the GUI forces `GDK_BACKEND=x11`
     (WebKitGTK rendering issues under native Wayland);
   - `--env=WEBKIT_DISABLE_DMABUF_RENDERER=0`: the GUI disables the DMA-BUF
     renderer by default (Raspberry Pi issue); the runtime WebKitGTK falls back
     to software rendering without it.
5. Once merged, Flathub creates `flathub/io.github.hb9tob.NewModemV5`; each
   new version is a PR there updating `tag`, `commit` and
   `cargo-sources.json`, plus a `<release>` in the metainfo upstream.

## Pitfalls met

- `--socket=fallback-x11` with `--socket=wayland` crashes GTK init: the GUI
  forces X11, so the Flatpak gives the X11 socket.
- Without `--env=WEBKIT_DISABLE_DMABUF_RENDERER=0` the web view renders in
  software: 100 % CPU, slow spectrum. The GUI keeps a value set by the
  environment (`main.rs`).
- librtlsdr installs into `lib64` by default, which is not on the loader
  path: the manifest passes `-DCMAKE_INSTALL_LIBDIR=lib`.
- `apt` through `pkexec` has no TTY: add `-y`.
