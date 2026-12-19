#!/usr/bin/env bash
# Build the Flatpak bundle of the GUI from a release .deb.
#   scripts/build_flatpak.sh <newmodem-v5_X_amd64.deb> <out.flatpak>
# Needs flatpak-builder and, in the user installation:
#   flatpak install --user flathub org.gnome.Platform//50 org.gnome.Sdk//50
set -euo pipefail

if [ $# -ne 2 ]; then
    echo "usage: $0 <deb> <out.flatpak>" >&2
    exit 1
fi
deb=$(realpath "$1")
out=$(realpath -m "$2")
root=$(cd "$(dirname "$0")/.." && pwd)
dir="$root/packaging/flatpak"
work="$root/target/flatpak"
app_id=org.hb9tob.newmodem-v5

mkdir -p "$work"
cp "$deb" "$dir/newmodem-v5.deb"
trap 'rm -f "$dir/newmodem-v5.deb"' EXIT

flatpak-builder --user --force-clean --disable-rofiles-fuse \
    --state-dir="$work/state" --repo="$work/repo" \
    "$work/build" "$dir/$app_id.yml"
mkdir -p "$(dirname "$out")"
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    "$work/repo" "$out" "$app_id"
echo "$out"
