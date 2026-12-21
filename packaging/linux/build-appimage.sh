#!/usr/bin/env bash
# Builds dist/steamshelve-<version>-x86_64.AppImage from a release build of the GUI.
# Usage: packaging/linux/build-appimage.sh <version>
# Builds the app with STEAMSHELVE_VERSION set to <version>.
# Downloads appimagetool into the user cache on first use. Bundles no system libraries:
# eframe loads X11, Wayland and GL from the host at runtime.
set -euo pipefail

version="${1:?usage: $0 <version>}"
root="$(cd "$(dirname "$0")/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
out="$root/dist"
tool_dir="${XDG_CACHE_HOME:-$HOME/.cache}/steamshelve-packaging"
tool="$tool_dir/appimagetool-x86_64.AppImage"

STEAMSHELVE_VERSION="$version" cargo build --release --locked -p steamshelve-gui --manifest-path "$root/Cargo.toml"

if [ ! -x "$tool" ]; then
    mkdir -p "$tool_dir"
    curl -fsSL -o "$tool.part" \
        https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
    chmod +x "$tool.part"
    mv "$tool.part" "$tool"
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
appdir="$work/SteamShelve.AppDir"
mkdir -p "$appdir/usr/bin"
install -m 755 "$target_dir/release/steamshelve" "$appdir/usr/bin/steamshelve"
ln -s usr/bin/steamshelve "$appdir/AppRun"
install -m 644 "$root/packaging/linux/steamshelve.desktop" "$appdir/steamshelve.desktop"
install -m 644 "$root/assets/steamshelve.png" "$appdir/steamshelve.png"
install -Dm 644 -t "$appdir/usr/share/licenses/steamshelve" \
    "$root/LICENSE" "$root/THIRD-PARTY-LICENSES.txt"

mkdir -p "$out"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream "$appdir" \
    "$out/steamshelve-$version-x86_64.AppImage"
