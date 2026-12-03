#!/usr/bin/env bash
# Build the experimental Tauri-frontend Ubuntu package (entropy-tauri_<debversion>_amd64.deb).
#
#   scripts/ci/build-tauri-linux.sh <version> <outdir> [--stage <engine-stage-dir>]
#
# The retained GTK release (scripts/ci/build-linux-release.sh, package `entropy`, /opt/entropy) is
# not touched: this package is `entropy-tauri`, installs under /opt/entropy-tauri and ships
# /usr/bin/entropy-tauri. Steps:
#   1. engine stage: --stage <dir> reuses an already staged and verified tree (engines/, lib/,
#      share/ beside share/entropy/engine-manifest.json). Without it the pinned Ubuntu 24.04
#      container of the GTK release builds one (docker required): every engine pin and every
#      locked Ubuntu .deb is SHA-256 checked, exactly as for the GTK package.
#   2. frontend: `npm ci --ignore-scripts` + `npm run build` in crates/entropy-tauri/ui
#      (ENTROPY_SKIP_NPM_CI=1 keeps an existing node_modules). The lockfile pins every package.
#   3. Build the locked release binaries in their own target dir (default <repo>/target/tauri)
#      without replacing the GTK binary of the same name. `custom-protocol` embeds ui/dist
#      into entropy-tauri; entropy-input is the separate Wayland helper.
#   4. scripts/package-tauri-deb.py re-verifies the stage manifest/hashes and assembles the .deb.
#
# The host needs: node + npm, rust (rust-version from Cargo.toml), python3, dpkg-deb, readelf and
# the Tauri development libraries:
#   sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev
# The package depends on the distribution's WebKitGTK 4.1, GTK 3 and ayatana appindicator (see
# scripts/package-tauri-deb.py); nothing is downloaded at install or run time. The libc6
# requirement is the higher of Ubuntu 24.04's (2.39) and the two binaries' requirements.
#
# Environment: CARGO_TARGET_DIR, ENTROPY_CACHE_DIR / ENTROPY_WORK_DIR (forwarded to the
# container build), SOURCE_DATE_EPOCH (default: HEAD commit time), ENTROPY_SKIP_NPM_CI.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
die() { echo "build-tauri-linux: $*" >&2; exit 1; }
step() { echo; echo "=== $* ($(date +%H:%M:%S))"; }

[ $# -ge 2 ] || die "usage: $0 <version> <outdir> [--stage <engine-stage-dir>]"
version=$1 out=$(realpath -m "$2"); shift 2
stage=""
while [ $# -gt 0 ]; do
  case "$1" in
    --stage) [ $# -ge 2 ] || die "--stage needs a directory"; stage=$(realpath "$2"); shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[[ $version =~ ^[0-9][0-9A-Za-z.+~-]*$ ]] || die "version '$version' is not a valid package version"
debversion=${version/-/\~}
deb="$out/entropy-tauri_${debversion}_amd64.deb"
[ ! -e "$deb" ] || die "$deb already exists; refusing to overwrite"

for tool in node npm cargo python3 dpkg-deb readelf pkg-config; do
  command -v "$tool" >/dev/null 2>&1 || die "required tool not found: $tool"
done
for module in webkit2gtk-4.1 gtk+-3.0; do
  pkg-config --exists "$module" \
    || die "$module development files not found; sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev"
done

if [ -z "$stage" ]; then
  command -v docker >/dev/null 2>&1 || die "no --stage given and docker is unavailable for the pinned engine build"
  holder=$(mktemp -d "${TMPDIR:-/tmp}/entropy-tauri-stage.XXXXXX")
  trap 'rm -rf "$holder"' EXIT
  stage="$holder/stage"
  step "Building the pinned private engine stage"
  "$repo/scripts/ci/build-linux-release.sh" --stage-only "$stage"
fi
[ -f "$stage/share/entropy/engine-manifest.json" ] || die "$stage has no share/entropy/engine-manifest.json"

step "Building the frontend"
if [ "${ENTROPY_SKIP_NPM_CI:-0}" != 1 ]; then
  npm --prefix "$repo/crates/entropy-tauri/ui" ci --ignore-scripts
fi
npm --prefix "$repo/crates/entropy-tauri/ui" run build

step "Building entropy-tauri (release, locked, embedded frontend)"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target/tauri}
(cd "$repo" && cargo build --release --locked -p entropy-tauri --features custom-protocol)
binary="$CARGO_TARGET_DIR/release/entropy"
[ -x "$binary" ] || die "cargo did not produce $binary"

step "Building entropy-input (release, locked)"
(cd "$repo" && cargo build --release --locked -p entropy-input)
input_helper="$CARGO_TARGET_DIR/release/entropy-input"
[ -x "$input_helper" ] || die "cargo did not produce $input_helper"

step "Packaging the .deb"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 1700000000)}
python3 "$repo/scripts/package-tauri-deb.py" --binary "$binary" --input-helper "$input_helper" \
  --staged-engines "$stage" --version "$debversion" --output-dir "$out"
sha256sum "$deb"
