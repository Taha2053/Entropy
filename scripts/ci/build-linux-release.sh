#!/usr/bin/env bash
# Build the Entropy Ubuntu .deb from a clean checkout, with no input from the developer machine.
#
#   scripts/ci/build-linux-release.sh <version> <outdir>
#   scripts/ci/build-linux-release.sh --stage-only <stage-dir>   # only the verified private engine stage
#   scripts/ci/build-linux-release.sh --refresh-lock     # maintainers: re-resolve ubuntu-debs.lock.json
#
# Produces <outdir>/entropy_<debversion>_amd64.deb and prints its SHA-256. <version> is the
# upstream version (e.g. 0.2.0, 0.2.0-rc.1); a "-" becomes "~" so prereleases sort before the
# release (0.2.0~rc.1).
#
# The build runs inside the Ubuntu 24.04 image pinned by digest in packaging/engines/ubuntu-debs.lock.json,
# so the host (a CI runner or a developer machine) contributes nothing but docker and the checkout.
# Inside the container, as root:
#   1. every apt package (toolchain, GTK runtime, LibreOffice, libheif, libarchive, jpegtran and all
#      their libraries) is installed at the exact version of a dated Ubuntu snapshot, and its .deb
#      SHA-256 is checked against packaging/engines/ubuntu-debs.lock.json first;
#   2. rustup-init (checksum pinned in packaging/engines/linux-toolchain.lock.json) installs the toolchain;
#   3. FFmpeg, PDFium (pinned binaries), QPDF and Ghostscript (pinned sources, built here) are fetched
#      through scripts/fetch-*.py, which verify their SHA-256 pins;
#   4. scripts/ci/component_metadata.py derives provenance for the Ubuntu-sourced libraries from dpkg and
#      refuses to bundle any file that no locked package owns;
#   5. scripts/stage-engines.py stages the private engine bundle, `cargo build --release --locked`
#      builds the app, scripts/package-appimage.py assembles and smoke-tests the AppDir, and
#      scripts/package-deb.py wraps it.
#
# Environment:
#   ENTROPY_CACHE_DIR   downloads and build caches (default ~/.cache/entropy-ci): apt archives, rustup,
#                       cargo registry, verified engine downloads/builds. Safe to cache between runs.
#   CARGO_TARGET_DIR    cargo target directory (default <repo>/target, which CI caches).
#   ENTROPY_WORK_DIR    scratch space for staging and packaging (default a fresh mktemp dir; removed on
#                       exit unless ENTROPY_KEEP_WORK=1). Needs about 5 GiB.
#   SOURCE_DATE_EPOCH   packaging timestamp (default: the HEAD commit time).
#   RUSTUP_DIST_SERVER  optional rustup mirror, forwarded into the container.
#   ENTROPY_KEEP_CONTAINER=1  keep the stopped container (entropy-ci-linux-build) for debugging.
# A source archive already present in $ENTROPY_CACHE_DIR/downloads under its lock-file name is used for
# QPDF/Ghostscript instead of being downloaded again (its SHA-256 is still verified).
set -euo pipefail
shopt -s inherit_errexit

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
debs_lock="$repo/packaging/engines/ubuntu-debs.lock.json"
toolchain_lock="$repo/packaging/engines/linux-toolchain.lock.json"

die() { echo "build-linux-release: $*" >&2; exit 1; }
step() { echo; echo "=== $* ($(date +%H:%M:%S))"; }

# ------------------------------------------------------------------------------------------ host side
host_main() {
  command -v docker >/dev/null 2>&1 || die "docker is required (the build runs in a pinned ubuntu:24.04 container)"
  command -v python3 >/dev/null 2>&1 || die "python3 is required on the host to read the lock"
  local image refresh=0 version="" out="" stage_only=0 stage_out="" inner_mode=build
  image=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["base_image"])' "$debs_lock")

  if [ "${1:-}" = "--refresh-lock" ]; then
    refresh=1
  elif [ "${1:-}" = "--stage-only" ]; then
    # Engine stage only (no app build, no package): consumed by scripts/ci/build-tauri-linux.sh.
    [ $# -eq 2 ] || die "usage: $0 --stage-only <stage-dir>"
    stage_only=1 inner_mode=stage
    stage_out=$(realpath -m "$2")
    out=$(dirname "$stage_out")
  else
    [ $# -eq 2 ] || die "usage: $0 <version> <outdir> | --stage-only <stage-dir> | --refresh-lock"
    version=$1
    [[ $version =~ ^[0-9][0-9A-Za-z.+~-]*$ ]] || die "version '$version' is not a valid package version"
    out=$(realpath -m "$2")
  fi

  local cache work target
  cache=$(realpath -m "${ENTROPY_CACHE_DIR:-$HOME/.cache/entropy-ci}")
  target=$(realpath -m "${CARGO_TARGET_DIR:-$repo/target}")
  mkdir -p "$cache"
  # A release mirror prefetched by scripts/ci/prefetch-mirror.sh; fetchers verify every SHA-256 anyway.
  if [ -z "${ENTROPY_ENGINE_MIRROR:-}" ] && [ -d "$cache/mirror" ]; then export ENTROPY_ENGINE_MIRROR="$cache/mirror"; fi

  if [ "$refresh" = 1 ]; then
    exec docker run --rm --init -e ENTROPY_CI_INNER=refresh -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
      -v "$repo:$repo" -w "$repo" "$image" bash "$repo/scripts/ci/build-linux-release.sh" --refresh-lock
  fi

  local debversion=${version/-/\~}
  if [ "$stage_only" = 1 ]; then
    [ ! -e "$stage_out" ] && [ ! -L "$stage_out" ] || die "$stage_out already exists; refusing to overwrite"
  else
    [ ! -e "$out/entropy_${debversion}_amd64.deb" ] || die "$out/entropy_${debversion}_amd64.deb already exists; refusing to overwrite"
  fi
  mkdir -p "$out" "$target"
  work=$(realpath -m "${ENTROPY_WORK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/entropy-ci-work.XXXXXX")}")
  mkdir -p "$work"

  local epoch=${SOURCE_DATE_EPOCH:-$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 1700000000)}
  local mounts=(-v "$repo:$repo:ro" -v "$cache:$cache" -v "$out:$out" -v "$work:$work")
  mounts+=(-v "$target:$target")   # may be nested inside the read-only repo mount
  local passthrough=()
  if [ -n "${ENTROPY_ENGINE_MIRROR:-}" ]; then
    local mirror
    mirror=$(realpath -m "$ENTROPY_ENGINE_MIRROR")
    mounts+=(-v "$mirror:$mirror:ro")
    passthrough+=(-e "ENTROPY_ENGINE_MIRROR=$mirror")
  fi
  [ -z "${RUSTUP_DIST_SERVER:-}" ] || passthrough+=(-e "RUSTUP_DIST_SERVER=$RUSTUP_DIST_SERVER")

  # ENTROPY_KEEP_CONTAINER=1 keeps the stopped container (named entropy-ci-linux-build) so a failed
  # build can be rerun with `docker start -a entropy-ci-linux-build` without reinstalling packages.
  local lifetime=(--rm)
  [ "${ENTROPY_KEEP_CONTAINER:-0}" != 1 ] || lifetime=(--name entropy-ci-linux-build)
  set +e
  docker run "${lifetime[@]}" --init \
    -e ENTROPY_CI_INNER="$inner_mode" -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -e ENTROPY_CACHE_DIR="$cache" -e CARGO_TARGET_DIR="$target" -e ENTROPY_WORK_DIR="$work" \
    -e SOURCE_DATE_EPOCH="$epoch" -e ENTROPY_VERSION="$version" -e ENTROPY_OUT="${stage_out:-$out}" \
    "${passthrough[@]}" "${mounts[@]}" -w "$repo" "$image" bash "$repo/scripts/ci/build-linux-release.sh"
  status=$?
  set -e
  if [ "${ENTROPY_KEEP_WORK:-0}" != 1 ]; then rm -rf "$work"; fi
  [ $status -eq 0 ] || exit $status

  if [ "$stage_only" = 1 ]; then
    [ -f "$stage_out/share/entropy/engine-manifest.json" ] || die "stage build finished without a manifest in $stage_out"
    echo
    echo "Staged engines at $stage_out"
    return
  fi
  local deb="$out/entropy_${debversion}_amd64.deb"
  [ -f "$deb" ] || die "build finished without producing $deb"
  echo
  echo "Built $deb"
  sha256sum "$deb"
}

# ---------------------------------------------------------------------------------------- inner (root)
# The base image strips /usr/share/doc; LibreOffice's registry links its .xcd.sample files there.
apt_opts=(-o APT::Sandbox::User=root -o Dpkg::Use-Pty=0 -o Dpkg::Options::=--force-unsafe-io
  '-o' 'Dpkg::Options::=--path-include=/usr/share/doc/libreoffice-common/examples/*')

bootstrap_apt() {
  step "Bootstrapping ca-certificates and python3 (reinstalled from the lock below)"
  dpkg-query -W -f '${Package} ${Version}\n' > /tmp/pristine-packages.txt
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends ca-certificates python3 >/dev/null
}

# Every .deb the build installs is fetched by URL from the snapshot pool, checked against the
# lock's SHA-256 and installed from local files, so no package index is consulted at build time.
install_locked_packages() {
  local archives="$cache/apt-archives"
  mkdir -p "$archives"
  step "Downloading locked Ubuntu packages (snapshot $(json_get "$debs_lock" snapshot))"
  python3 "$repo/scripts/ci/ubuntu_debs.py" download --lock "$debs_lock" --archives "$archives"
  local debs
  mapfile -t debs < <(python3 "$repo/scripts/ci/ubuntu_debs.py" paths --lock "$debs_lock" --archives "$archives")
  step "Installing ${#debs[@]} locked Ubuntu packages"
  apt-get install -y -qq --allow-downgrades --no-install-recommends "${apt_opts[@]}" \
    -o Dir::Cache::Archives="$archives" "${debs[@]}" >/dev/null
  python3 "$repo/scripts/ci/ubuntu_debs.py" verify-installed --lock "$debs_lock"
}

json_get() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); [d := d[k] for k in sys.argv[2].split(".")]; print(d)' "$1" "$2"; }

install_rust() {
  step "Installing the pinned Rust toolchain"
  export RUSTUP_HOME="$cache/rustup" CARGO_HOME="$cache/cargo-home"
  export PATH="$CARGO_HOME/bin:$PATH"
  mkdir -p "$RUSTUP_HOME" "$CARGO_HOME"
  if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    local init="$cache/downloads/rustup-init-$(json_get "$toolchain_lock" rustup.version)" url sha
    url=$(json_get "$toolchain_lock" rustup.url); sha=$(json_get "$toolchain_lock" rustup.sha256)
    mkdir -p "$cache/downloads"
    if ! echo "$sha  $init" | sha256sum -c - >/dev/null 2>&1; then
      curl -fsSL --retry 3 "$url" -o "$init"
      echo "$sha  $init" | sha256sum -c -
    fi
    chmod +x "$init"
    "$init" -y --no-modify-path --profile minimal --default-toolchain none
  fi
  rust_version=$(json_get "$toolchain_lock" rust_toolchain)
  rustup toolchain install "$rust_version" --profile minimal --no-self-update
  export RUSTUP_TOOLCHAIN="$rust_version"
  rustc --version
}

# Prints the directory holding an engine build, fetching/building it on a cache miss.
# $1 name, $2 lock, $3 fetch script; remaining args: the fetch command, to which the output path is appended.
cached_engine() {
  local name=$1 lock=$2 script=$3; shift 3
  local key dir
  key=$(cat "$lock" "$script" "$debs_lock" | sha256sum | cut -c1-16)
  dir="$cache/engines/$name-$key"
  if [ ! -d "$dir" ]; then
    mkdir -p "$cache/engines/.scratch"
    local tmp="$cache/engines/.tmp-$name-$$"
    rm -rf "$tmp"
    # The fetch scripts publish with os.replace, which cannot cross filesystems (the cache is a mount).
    TMPDIR="$cache/engines/.scratch" "$@" "$tmp" >&2
    mv "$tmp" "$dir"
  else
    echo "using cached $name ($dir)" >&2
  fi
  echo "$dir"
}

# `--archive <file>` for a source archive already in $ENTROPY_CACHE_DIR/downloads (the fetch scripts
# still verify its SHA-256 against the lock); nothing when it is absent, so they download it.
seeded_archive() {
  local archive="$cache/downloads/$(json_get "$1" name)"
  if [ -f "$archive" ]; then echo "--archive $archive"; fi
}

build_engines() {
  step "Fetching pinned engines"
  local fetch="$repo/scripts" lock="$repo/packaging/engines"
  ffmpeg_dir=$(cached_engine ffmpeg "$lock/ffmpeg.lock.json" "$fetch/fetch-ffmpeg.py" \
    python3 "$fetch/fetch-ffmpeg.py" --lock "$lock/ffmpeg.lock.json" --dest-dir)
  pdfium_dir=$(cached_engine pdfium "$lock/pdfium.lock.json" "$fetch/fetch-pdfium.py" \
    python3 "$fetch/fetch-pdfium.py" --lock "$lock/pdfium.lock.json" --dest-dir)
  step "Building QPDF and Ghostscript from pinned sources"
  qpdf_dir=$(cached_engine qpdf "$lock/qpdf.lock.json" "$fetch/fetch-qpdf.py" \
    python3 "$fetch/fetch-qpdf.py" --lock "$lock/qpdf.lock.json" --jobs "$(nproc)" $(seeded_archive "$lock/qpdf.lock.json") --build-prefix)
  gs_dir=$(cached_engine ghostscript "$lock/ghostscript.lock.json" "$fetch/fetch-ghostscript.py" \
    python3 "$fetch/fetch-ghostscript.py" --lock "$lock/ghostscript.lock.json" --jobs "$(nproc)" $(seeded_archive "$lock/ghostscript.lock.json") --build-prefix)
}

stage_engines() {
  step "Deriving provenance for Ubuntu-sourced libraries"
  local arch_lib=/usr/lib/x86_64-linux-gnu
  # The stager rejects group-writable inputs, and checkout modes follow the user's umask.
  local fonts="$work/fonts"
  mkdir -p "$fonts"
  cp "$repo"/crates/entropy-engine/assets/fonts/{*.ttf,*.otf,OFL.txt} "$fonts/"
  chmod 755 "$fonts"
  chmod 644 "$fonts"/*
  local office_sources=(/usr/share/libreoffice /var/lib/libreoffice /etc/libreoffice
    /var/spool/libreoffice/uno_packages/cache /usr/share/doc/libreoffice-common/examples)
  local office_flags=() src
  for src in "${office_sources[@]}"; do [ -e "$src" ] && office_flags+=(--libreoffice-resource-source "$src"); done

  licenses="$work/licenses"
  python3 "$repo/scripts/ci/component_metadata.py" --lock "$debs_lock" \
    --seed "$ffmpeg_dir/ffmpeg" --seed "$ffmpeg_dir/ffprobe" --seed "$qpdf_dir/bin/qpdf" \
    --seed "$gs_dir/engines/gs" --seed "$pdfium_dir/libpdfium.so" \
    --engine jpegtran /usr/bin/jpegtran "IJG AND BSD-3-Clause" \
    --engine heif-dec /usr/bin/heif-convert MIT \
    --engine heif-enc /usr/bin/heif-enc MIT \
    --engine bsdtar /usr/bin/bsdtar BSD-2-Clause \
    --explicit-library "libheif.so.1=$arch_lib/libheif.so.1" \
    --explicit-library "libarchive.so.13=$arch_lib/libarchive.so.13" \
    --libreoffice-root /usr/lib/libreoffice "${office_flags[@]}" \
    --heif-plugins "$arch_lib/libheif/plugins" --office-fonts "$fonts" \
    --out-metadata "$work/component-metadata.json" --out-licenses "$licenses" --out-allow "$work/allow-dependencies.txt"

  # Licenses of the engines built or downloaded from pinned upstream releases.
  mkdir -p "$licenses"/{ffmpeg,ffprobe,pdfium,qpdf,ghostscript}
  cp "$ffmpeg_dir/LICENSE" "$licenses/ffmpeg/LICENSE"
  cp "$ffmpeg_dir/LICENSE" "$licenses/ffprobe/LICENSE"
  cp "$pdfium_dir/LICENSE" "$licenses/pdfium/LICENSE"
  cp "$qpdf_dir"/share/licenses/qpdf/* "$licenses/qpdf/"
  cp "$gs_dir"/share/licenses/ghostscript/* "$licenses/ghostscript/"

  local allow=() soname
  while read -r soname; do allow+=(--allow-dependency "$soname"); done < "$work/allow-dependencies.txt"

  step "Staging the private engine bundle"
  stage="$work/stage"
  python3 "$repo/scripts/stage-engines.py" --dest-dir "$stage" \
    --ffmpeg "$ffmpeg_dir/ffmpeg" --ffprobe "$ffmpeg_dir/ffprobe" \
    --qpdf "$qpdf_dir/bin/qpdf" --gs "$gs_dir/engines/gs" --libpdfium "$pdfium_dir/libpdfium.so" \
    --jpegtran /usr/bin/jpegtran --heif-dec /usr/bin/heif-convert --heif-enc /usr/bin/heif-enc \
    --bsdtar /usr/bin/bsdtar \
    --libheif "$arch_lib/libheif.so.1" --libarchive "$arch_lib/libarchive.so.13" \
    --heif-plugins "$arch_lib/libheif/plugins" \
    --ghostscript-resources "$gs_dir/share/ghostscript" \
    --libreoffice-root /usr/lib/libreoffice "${office_flags[@]}" \
    --liblangtag-data /usr/share/liblangtag \
    --office-fonts "$fonts" \
    --component-metadata "$work/component-metadata.json" \
    --license-dir "$licenses" \
    --patchelf "$(command -v patchelf)" \
    "${allow[@]}"
}

build_app() {
  step "Building entropy-app (release, locked)"
  export PKG_CONFIG_PATH=/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig
  export LIBRARY_PATH=/usr/lib/x86_64-linux-gnu
  # build.rs stamps the commit; the checkout belongs to another user inside this container.
  export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
  (cd "$repo" && cargo build --release --locked -p entropy-app)
  binary="$CARGO_TARGET_DIR/release/entropy"
  [ -x "$binary" ] || die "cargo did not produce $binary"
}

package_deb() {
  step "Assembling and smoke-testing the AppDir"
  appdir_root="$work/appimage"
  python3 "$repo/scripts/package-appimage.py" --binary "$binary" --staged-engines "$stage" \
    --output-dir "$appdir_root" --patchelf "$(command -v patchelf)" --source-date-epoch "$SOURCE_DATE_EPOCH"
  rm -rf "$stage"
  step "Building the .deb"
  python3 "$repo/scripts/package-deb.py" --appdir "$appdir_root/io.entropy.Entropy.AppDir" \
    --version "${ENTROPY_VERSION/-/\~}" --output-dir "$ENTROPY_OUT"
  rm -rf "$appdir_root"
}

fix_ownership() {
  [ -n "${HOST_UID:-}" ] || return 0
  chown -R "$HOST_UID:$HOST_GID" "$cache" "$CARGO_TARGET_DIR" "$work" "$ENTROPY_OUT" 2>/dev/null || true
}

inner_main() {
  export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
  if [ "${ENTROPY_CI_INNER}" = refresh ]; then
    bootstrap_apt
    python3 "$repo/scripts/ci/ubuntu_debs.py" refresh --lock "$debs_lock" --pristine /tmp/pristine-packages.txt
    chown "$HOST_UID:$HOST_GID" "$debs_lock"
    return
  fi
  cache=$ENTROPY_CACHE_DIR work=$ENTROPY_WORK_DIR
  trap fix_ownership EXIT
  mkdir -p "$cache" "$work"
  [ "${ENTROPY_CI_INNER}" = stage ] || mkdir -p "$ENTROPY_OUT"
  bootstrap_apt
  install_locked_packages
  build_engines
  stage_engines
  if [ "${ENTROPY_CI_INNER}" = stage ]; then
    step "Publishing the engine stage"
    mv "$stage" "$ENTROPY_OUT"
    return
  fi
  install_rust
  build_app
  package_deb
}

if [ -n "${ENTROPY_CI_INNER:-}" ]; then inner_main "$@"; else host_main "$@"; fi
