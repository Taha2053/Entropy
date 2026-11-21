#!/usr/bin/env bash
# Cross-build the Entropy Windows x64 installer on a clean Ubuntu 24.04 machine.
#
# Usage: scripts/ci/build-windows-release.sh <version> <outdir>
#
# Produces <outdir>/Entropy-<version>-x64-setup.exe (+ .sha256) and prints its
# SHA-256. Everything runs on Linux: llvm-mingw cross-compiles the app, the
# Windows runtime comes from the pinned MSYS2 UCRT64 sysroot, engines are the
# pinned upstream Windows builds, and Inno Setup runs under wine.
#
# Every download is pinned and checksum-verified by a lock file:
#   packaging/windows/llvm-mingw.lock.json   packaging/windows/msys2.lock.json
#   packaging/windows/engines.lock.json      packaging/windows/innosetup.lock.json
# Nothing is taken from the developer machine or from PATH engines.
#
# Environment:
#   ENTROPY_CACHE_DIR    download cache (default ~/.cache/entropy-ci). Holds
#                        downloads/{llvm-mingw,innosetup,engines} and msys2/;
#                        safe to persist between runs (all entries re-verified).
#   CARGO_TARGET_DIR     cargo target dir (default: scratch dir, deleted on exit);
#                        set it to a persistent path to reuse compilation.
#   ENTROPY_WORK_DIR     scratch parent (default $TMPDIR or /tmp).
#   ENTROPY_SKIP_APT=1   do not install apt packages (they must already exist).
#   ENTROPY_SKIP_SMOKE=1 skip the silent install + `entropy.exe --version`
#                        check under wine.
#   ENTROPY_KEEP_WORK=1  keep the scratch directory (debugging).
#
# apt packages are installed as root, or via `sudo -n` when not root.
# Refuses to overwrite existing output.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
log() { printf '\n==> %s\n' "$*" >&2; }

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <version> <outdir>" >&2
    exit 2
fi
version="$1"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.]+)?$ ]] || die "bad version: $version"
outdir="$(realpath -m "$2")"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cache="$(realpath -m "${ENTROPY_CACHE_DIR:-$HOME/.cache/entropy-ci}")"
installer="Entropy-${version}-x64-setup.exe"
# A release mirror prefetched by scripts/ci/prefetch-mirror.sh; every download is still SHA-256 verified.
if [ -z "${ENTROPY_ENGINE_MIRROR:-}" ] && [ -d "$cache/mirror" ]; then export ENTROPY_ENGINE_MIRROR="$cache/mirror"; fi

for f in "$outdir/$installer" "$outdir/$installer.sha256"; do
    [ ! -e "$f" ] && [ ! -L "$f" ] || die "$f exists; refusing to overwrite"
done

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo -n "$@"
    else
        die "need root (or passwordless sudo) to run: $*"
    fi
}

# ---------------------------------------------------------------- apt packages
install_apt_packages() {
    local pkgs=(
        ca-certificates curl xz-utils zstd python3 python3-olefile
        build-essential pkg-config
        libglib2.0-bin libglib2.0-dev-bin   # glib-compile-schemas / glib-compile-resources
        wine wine64 wine32:i386             # Inno Setup's ISCC.exe is a 32-bit program
        xvfb xauth                          # the Inno Setup installer and ISCC need a (virtual) display
    )
    command -v 7z >/dev/null 2>&1 || pkgs+=(7zip)
    command -v rustup >/dev/null 2>&1 || pkgs+=(rustup)
    local missing=() p
    for p in "${pkgs[@]}"; do
        dpkg-query -W -f='${Status}' "$p" 2>/dev/null | grep -q '^install ok installed' || missing+=("$p")
    done
    [ "${#missing[@]}" -gt 0 ] || return 0
    log "installing apt packages: ${missing[*]}"
    dpkg --print-foreign-architectures | grep -qx i386 || as_root dpkg --add-architecture i386
    as_root env DEBIAN_FRONTEND=noninteractive apt-get update -qq -o Acquire::Retries=5
    as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends -o Acquire::Retries=5 "${missing[@]}"
}
if [ "${ENTROPY_SKIP_APT:-0}" != 1 ]; then
    install_apt_packages
fi
for tool in curl tar xz zstd 7z python3 pkg-config glib-compile-schemas glib-compile-resources wine rustup; do
    command -v "$tool" >/dev/null 2>&1 || die "required tool not found: $tool"
done

# Wine's Inno Setup programs create windows even when silent; give them a private
# virtual display (never the caller's), by re-running this script under xvfb-run.
if [ -z "${ENTROPY_UNDER_XVFB:-}" ]; then
    command -v xvfb-run >/dev/null 2>&1 || die "required tool not found: xvfb-run"
    exec env ENTROPY_UNDER_XVFB=1 xvfb-run -a -s "-screen 0 1280x1024x24" "$0" "$@"
fi

# ------------------------------------------------------------------ scratch dir
work="$(mktemp -d "${ENTROPY_WORK_DIR:-${TMPDIR:-/tmp}}/entropy-ci-win.XXXXXX")"
cleanup() {
    local status=$?
    if [ -d "$work/wine-inno" ]; then WINEPREFIX="$work/wine-inno" wineserver -k >/dev/null 2>&1 || true; fi
    if [ -d "$work/wine-smoke" ]; then WINEPREFIX="$work/wine-smoke" wineserver -k >/dev/null 2>&1 || true; fi
    if [ "${ENTROPY_KEEP_WORK:-0}" = 1 ]; then
        echo "kept scratch dir: $work" >&2
    else
        rm -rf "$work"
    fi
    exit "$status"
}
trap cleanup EXIT
mkdir -p "$cache/downloads/llvm-mingw" "$cache/downloads/innosetup" "$cache/downloads/engines" "$cache/msys2"

# ------------------------------------------------------------------ rust
log "rust toolchain"
rust_version="$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n 1)"
[ -n "$rust_version" ] || die "cannot read rust-version from Cargo.toml"
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install "$rust_version" --profile minimal --no-self-update \
    --target x86_64-pc-windows-gnullvm
export RUSTUP_TOOLCHAIN="$rust_version"
rustc --version >&2

# ------------------------------------------------------------------ llvm-mingw
log "llvm-mingw toolchain"
lock_field() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$1" "$2"; }
llvm_lock="$root/packaging/windows/llvm-mingw.lock.json"
llvm_file="$cache/downloads/llvm-mingw/$(lock_field "$llvm_lock" filename)"
llvm_sha="$(lock_field "$llvm_lock" sha256)"
if [ ! -f "$llvm_file" ] || [ "$(sha256sum "$llvm_file" | cut -d' ' -f1)" != "$llvm_sha" ]; then
    rm -f "$llvm_file.part"
    mirror_file="${ENTROPY_ENGINE_MIRROR:+$ENTROPY_ENGINE_MIRROR/$(basename "$llvm_file")}"
    if [ -n "$mirror_file" ] && [ -f "$mirror_file" ] && [ ! -L "$mirror_file" ] \
        && [ "$(sha256sum "$mirror_file" | cut -d' ' -f1)" = "$llvm_sha" ]; then
        log "using mirror copy of $(basename "$llvm_file")"
        cp "$mirror_file" "$llvm_file.part"
    else
        curl --fail --location --silent --show-error --retry 3 --output "$llvm_file.part" "$(lock_field "$llvm_lock" url)"
        [ "$(sha256sum "$llvm_file.part" | cut -d' ' -f1)" = "$llvm_sha" ] \
            || { rm -f "$llvm_file.part"; die "checksum mismatch for $(lock_field "$llvm_lock" url)"; }
    fi
    mv -f "$llvm_file.part" "$llvm_file"
fi
mkdir -p "$work/toolchain"
tar -xJf "$llvm_file" -C "$work/toolchain"
export LLVM_MINGW="$work/toolchain/$(lock_field "$llvm_lock" top_dir)"
[ -x "$LLVM_MINGW/bin/x86_64-w64-mingw32-clang" ] || die "llvm-mingw layout unexpected in $LLVM_MINGW"

# ------------------------------------------------------------------ sysroot + engines
log "MSYS2 UCRT64 sysroot"
export WIN_SYSROOT="$work/sysroot"
python3 "$root/scripts/fetch-msys2.py" --sysroot "$WIN_SYSROOT" --cache "$cache/msys2" \
    --from-lock "$root/packaging/windows/msys2.lock.json"

log "Windows engines"
python3 "$root/scripts/fetch-windows-engines.py" --cache "$cache/downloads/engines" \
    --extract-dir "$work/extracted" --sysroot "$WIN_SYSROOT"
python3 "$root/scripts/stage-windows-engines.py" --dest-dir "$work/engines-stage" \
    --cache "$cache/downloads/engines" --extract-dir "$work/extracted" --sysroot "$WIN_SYSROOT"
rm -rf "$work/extracted"

# ------------------------------------------------------------------ build
log "cargo build (x86_64-pc-windows-gnullvm)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
(cd "$root" && scripts/build-windows.sh build --release --locked -p entropy-app)
exe="$CARGO_TARGET_DIR/x86_64-pc-windows-gnullvm/release/entropy.exe"
[ -f "$exe" ] || die "build produced no $exe"

# ------------------------------------------------------------------ package
log "install tree"
mkdir -p "$work/package"
python3 "$root/scripts/package-windows.py" --exe "$exe" --sysroot "$WIN_SYSROOT" \
    --llvm-mingw "$LLVM_MINGW" --engines "$work/engines-stage" -o "$work/package"
prefix_tree="$work/package/Entropy"
python3 "$root/scripts/package-windows.py" --verify "$prefix_tree"
rm -rf "$work/engines-stage" "$work/sysroot" "$work/toolchain"
if [ "$CARGO_TARGET_DIR" = "$work/target" ]; then rm -rf "$work/target"; fi

# ------------------------------------------------------------------ installer (Inno Setup under wine)
log "Inno Setup under wine"
export WINEDEBUG=-all
export WINEDLLOVERRIDES="mscoree,mshtml="
iscc="$(python3 "$root/scripts/fetch-innosetup.py" --cache "$cache/downloads/innosetup" --prefix "$work/wine-inno")"
[ -f "$iscc" ] || die "ISCC.exe missing: $iscc"
mkdir -p "$outdir"
ENTROPY_WINE_INNO="$work/wine-inno" "$root/scripts/build-windows-installer.sh" "$prefix_tree" "$version" "$outdir" >/dev/null
[ -f "$outdir/$installer" ] || die "installer build produced no $outdir/$installer"
rm -rf "$work/package" "$work/wine-inno"

# ------------------------------------------------------------------ smoke: silent install under wine
if [ "${ENTROPY_SKIP_SMOKE:-0}" != 1 ]; then
    log "silent install smoke test under wine"
    export WINEPREFIX="$work/wine-smoke"
    wine "$(printf 'Z:%s' "$outdir/$installer" | tr '/' '\\')" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /NOICONS
    app="$WINEPREFIX/drive_c/Program Files/Entropy/bin/entropy.exe"
    [ -f "$app" ] || die "installer did not install $app"
    wine 'C:\Program Files\Entropy\bin\entropy.exe' --version | tee "$work/version.txt" >&2
    grep -q . "$work/version.txt" || die "entropy.exe --version printed nothing"
    wineserver -k >/dev/null 2>&1 || true
    unset WINEPREFIX
fi

# ------------------------------------------------------------------ result
(cd "$outdir" && sha256sum "$installer" > "$installer.sha256")
ls -l "$outdir/$installer" >&2
cat "$outdir/$installer.sha256"
