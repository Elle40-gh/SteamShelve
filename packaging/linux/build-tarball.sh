#!/usr/bin/env bash
# Builds dist/steamshelve-<version>-linux-x86_64.tar.gz from a release build: one folder
# with steamshelve, steamshelve-cli, the desktop file, the icon and the licenses.
# Usage: packaging/linux/build-tarball.sh <version>
# Builds the app with STEAMSHELVE_VERSION set to <version>.
set -euo pipefail

version="${1:?usage: $0 <version>}"
root="$(cd "$(dirname "$0")/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
out="$root/dist"
name="steamshelve-$version-linux-x86_64"

STEAMSHELVE_VERSION="$version" cargo build --release --locked --workspace --manifest-path "$root/Cargo.toml"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
dir="$work/$name"
mkdir -p "$dir"
install -m 755 "$target_dir/release/steamshelve" "$dir/steamshelve"
install -m 755 "$target_dir/release/steamshelve-cli" "$dir/steamshelve-cli"
install -m 644 "$root/packaging/linux/steamshelve.desktop" "$dir/steamshelve.desktop"
install -m 644 "$root/assets/steamshelve.png" "$dir/steamshelve.png"
install -m 644 -t "$dir" "$root/LICENSE" "$root/THIRD-PARTY-LICENSES.txt"

mkdir -p "$out"
tar -C "$work" -czf "$out/$name.tar.gz" "$name"
echo "$out/$name.tar.gz"
