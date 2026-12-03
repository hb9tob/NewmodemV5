# Tauri config overlays

Overlays merged on top of `../tauri.conf.json` at build time via
`cargo tauri build --config <path>`.

## `tauri.pi.conf.json`: Raspberry Pi 7" touchscreen variant

For the 800x480 official Pi touchscreen (DSI). Sets
`bundle.linux.deb.desktopTemplate = "templates/main.desktop"`: the menu
launcher starts the GUI with `--kiosk` (borderless fullscreen, on-screen
exit button). Screens of at most 900x600 logical pixels engage kiosk mode
on their own, the argument only forces it.

```bash
cd apps/gui/src-tauri
cargo tauri build --bundles deb --config configs/tauri.pi.conf.json
```

Standard Linux and Windows builds do not pass `--config`.
