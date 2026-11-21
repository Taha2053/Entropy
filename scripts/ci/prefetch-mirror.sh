#!/usr/bin/env bash
# Download the `engine-mirror` release assets into <cache-dir>/mirror for the fetch scripts
# (they read it through ENTROPY_ENGINE_MIRROR and still verify every SHA-256 against the locks).
# Best effort: without an authenticated gh the build falls back to the upstream URLs.
set -uo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <cache-dir>" >&2; exit 2; }
dest="$1/mirror"

if ! command -v gh >/dev/null 2>&1; then
    echo "warning: gh not found; skipping engine mirror prefetch" >&2
    exit 0
fi
if ! gh auth status >/dev/null 2>&1 && [ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}" ]; then
    echo "warning: gh is not authenticated; skipping engine mirror prefetch" >&2
    exit 0
fi

mkdir -p "$dest"
gh release download engine-mirror --dir "$dest" --skip-existing \
    || echo "warning: engine mirror prefetch failed; falling back to upstream URLs" >&2
exit 0
