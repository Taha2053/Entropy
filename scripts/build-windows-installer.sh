#!/usr/bin/env bash
# Build the Entropy Windows installer with Inno Setup under wine.
# Usage: scripts/build-windows-installer.sh <prefix-tree> <version> <outdir>
# Needs scripts/fetch-innosetup.py to have been run. Refuses to overwrite output.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: $0 <prefix-tree> <version> <outdir>" >&2
    exit 2
fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
prefix_tree="$(realpath "$1")"
version="$2"
outdir="$(realpath -m "$3")"

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.]+)?$ ]] || { echo "error: bad version: $version" >&2; exit 2; }
[ -d "$prefix_tree" ] && [ ! -L "$prefix_tree" ] || { echo "error: prefix tree must be a real directory" >&2; exit 1; }
for f in bin/entropy.exe share/entropy/engine-manifest.json share/licenses/entropy/LICENSE; do
    [ -f "$prefix_tree/$f" ] || { echo "error: prefix tree lacks $f" >&2; exit 1; }
done
if find "$prefix_tree" -type l | grep -q .; then
    echo "error: prefix tree contains symlinks" >&2
    exit 1
fi

wineprefix="${ENTROPY_WINE_INNO:-/tmp/entropy-win/wine-inno}"
iscc="$wineprefix/drive_c/InnoSetup/ISCC.exe"
[ -f "$iscc" ] || { echo "error: $iscc missing; run scripts/fetch-innosetup.py" >&2; exit 1; }

name="Entropy-${version}-x64-setup.exe"
mkdir -p "$outdir"
[ ! -e "$outdir/$name" ] && [ ! -L "$outdir/$name" ] || { echo "error: $outdir/$name exists; refusing to overwrite" >&2; exit 1; }

# Compile into a private temp dir, then publish with no-clobber.
work="$(mktemp -d /tmp/entropy-iss.XXXXXX)"
trap 'rm -rf "$work"' EXIT

win() { printf 'Z:%s' "$1" | tr '/' '\\'; }

WINEPREFIX="$wineprefix" WINEDEBUG=-all wine "$iscc" /Qp \
    "/DPrefix=$(win "$prefix_tree")" \
    "/DAppVersion=$version" \
    "/DOutDir=$(win "$work")" \
    "$(win "$root/packaging/windows/entropy.iss")"

[ -f "$work/$name" ] || { echo "error: ISCC did not produce $name" >&2; exit 1; }
mv -n "$work/$name" "$outdir/$name"
[ ! -e "$work/$name" ] || { echo "error: $outdir/$name appeared concurrently" >&2; exit 1; }
chmod 0644 "$outdir/$name"
sha256sum "$outdir/$name"
