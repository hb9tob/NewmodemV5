#!/usr/bin/env bash
# Build a Flatpak bundle from source (the local checkout): the modem GUI by
# default, or the TNC window with app id io.github.hb9tob.NewModemV5.TNC.
#   scripts/build_flatpak.sh <out.flatpak> [app-id]
# Full procedure (setup, test, lint, Flathub): docs/FLATPAK.md
# Needs, in the user installation (org.flatpak.Builder is the flatpak-builder
# Flathub uses; the distro one may be too old for the current SDKs):
#   flatpak install --user flathub org.flatpak.Builder org.gnome.Platform//51 \
#       org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08
# After a Cargo.lock change, regenerate packaging/flatpak/cargo-sources.json
# with flatpak-cargo-generator.py (github.com/flatpak/flatpak-builder-tools):
#   flatpak-cargo-generator.py Cargo.lock -o packaging/flatpak/cargo-sources.json
# Cargo runs with $CARGO_BUILD_JOBS jobs (default 2: the release profile is
# fat LTO, memory-hungry).
set -euo pipefail

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
    echo "usage: $0 <out.flatpak> [app-id]" >&2
    exit 1
fi
out=$(realpath -m "$1")
root=$(cd "$(dirname "$0")/.." && pwd)
work="$root/target/flatpak"
app_id=${2:-io.github.hb9tob.NewModemV5}

mkdir -p "$work" "$(dirname "$out")"
flatpak run org.flatpak.Builder --user --force-clean --disable-rofiles-fuse \
    --jobs="${CARGO_BUILD_JOBS:-2}" \
    --state-dir="$work/state" --repo="$work/repo" \
    "$work/build" "$root/packaging/flatpak/$app_id.yml"
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    "$work/repo" "$out" "$app_id"
echo "$out"
