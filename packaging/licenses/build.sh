#!/usr/bin/env bash
# Writes THIRD-PARTY-LICENSES.txt for the libraries and fonts in the Linux and Windows
# builds. Run it after a dependency change. Needs cargo-about and python3:
# cargo install cargo-about --version 0.9.3 --features cli --locked
# Usage: bash packaging/licenses/build.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
here="$root/packaging/licenses"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cd "$root"
cargo fetch --locked
cargo about generate --frozen --fail --workspace -c "$here/about.toml" --format json -o "$work/report.json"
python3 -I "$here/notices.py" "$work/report.json" > "$work/out.txt"
cp "$work/out.txt" "$root/THIRD-PARTY-LICENSES.txt"
