#!/usr/bin/env bash
# Produce the verified Windows x64 private-engine stage for the Tauri NSIS installer.
#
#   scripts/ci/build-tauri-windows-stage.sh <outdir>
#
# Runs on Linux (it only downloads, SHA-256 verifies, extracts and stages; no Windows binary is
# executed and no Wine is involved) and writes <outdir>/entropy-windows-engine-stage.tar plus its
# .sha256. The installer itself is built from that tar on a native Windows runner by
# scripts/build-tauri-windows.py. The pins are the same ones the GTK installer uses:
#   packaging/windows/engines.lock.json   packaging/windows/msys2.lock.json
#
# Environment: ENTROPY_CACHE_DIR (default ~/.cache/entropy-ci; downloads/engines and msys2 are
# re-verified on every use), ENTROPY_ENGINE_MIRROR (a prefetched release mirror; fetchers still
# verify every SHA-256), ENTROPY_WORK_DIR (scratch parent, default $TMPDIR or /tmp).
# Needs: python3, 7z, curl, zstd, xz, tar (apt: python3 python3-olefile 7zip curl zstd xz-utils).
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
log() { printf '\n==> %s\n' "$*" >&2; }

[ $# -eq 1 ] || { echo "usage: $0 <outdir>" >&2; exit 2; }
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
outdir=$(realpath -m "$1")
cache=$(realpath -m "${ENTROPY_CACHE_DIR:-$HOME/.cache/entropy-ci}")
tarball="$outdir/entropy-windows-engine-stage.tar"
[ ! -e "$tarball" ] && [ ! -L "$tarball" ] || die "$tarball exists; refusing to overwrite"
if [ -z "${ENTROPY_ENGINE_MIRROR:-}" ] && [ -d "$cache/mirror" ]; then export ENTROPY_ENGINE_MIRROR="$cache/mirror"; fi
for tool in python3 7z curl zstd tar; do
  command -v "$tool" >/dev/null 2>&1 || die "required tool not found: $tool"
done

work=$(mktemp -d "${ENTROPY_WORK_DIR:-${TMPDIR:-/tmp}}/entropy-tauri-winstage.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$cache/downloads/engines" "$cache/msys2" "$outdir"

log "MSYS2 UCRT64 sysroot (codec CLIs only; pinned)"
python3 "$root/scripts/fetch-msys2.py" --sysroot "$work/sysroot" --cache "$cache/msys2" \
  --from-lock "$root/packaging/windows/msys2.lock.json"

log "Windows engines (pinned upstream archives)"
python3 "$root/scripts/fetch-windows-engines.py" --cache "$cache/downloads/engines" \
  --extract-dir "$work/extracted" --sysroot "$work/sysroot"
python3 "$root/scripts/stage-windows-engines.py" --dest-dir "$work/stage" \
  --cache "$cache/downloads/engines" --extract-dir "$work/extracted" --sysroot "$work/sysroot"
python3 "$root/scripts/stage-windows-engines.py" --verify "$work/stage"
python3 - "$root/scripts" "$work/stage" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
import tauri_stage
summary = tauri_stage.verify_stage(__import__("pathlib").Path(sys.argv[2]))
print(f"stage verified: {summary['files']} files, {summary['entries']} manifest entries", file=sys.stderr)
PY

log "Packing the stage"
tar -cf "$work/stage.tar" -C "$work/stage" .
mv "$work/stage.tar" "$tarball"
(cd "$outdir" && sha256sum "$(basename "$tarball")" > "$(basename "$tarball").sha256")
cat "$tarball.sha256"
