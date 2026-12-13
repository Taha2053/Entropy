#!/usr/bin/env bash
# Build the verified private Linux engine stage in the pinned Ubuntu 24.04 container.
#
#   scripts/ci/stage-linux-engines.sh <stage-dir>
#   scripts/ci/stage-linux-engines.sh --refresh-lock
#
# ENTROPY_CACHE_DIR caches downloaded archives; ENTROPY_WORK_DIR overrides the
# scratch directory. Set ENTROPY_KEEP_WORK=1 or ENTROPY_KEEP_CONTAINER=1 to retain them.
set -euo pipefail
shopt -s inherit_errexit

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
debs_lock="$repo/packaging/engines/ubuntu-debs.lock.json"

die() { echo "stage-linux-engines: $*" >&2; exit 1; }
step() { echo; echo "=== $* ($(date +%H:%M:%S))"; }

# ------------------------------------------------------------------------------------------ host side
host_main() {
  command -v docker >/dev/null 2>&1 || die "docker is required (the build runs in a pinned ubuntu:24.04 container)"
  command -v python3 >/dev/null 2>&1 || die "python3 is required on the host to read the lock"
  local image
  image=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["base_image"])' "$debs_lock")
  [ $# -eq 1 ] || die "usage: $0 <stage-dir> | --refresh-lock"
  if [ "$1" = "--refresh-lock" ]; then
    exec docker run --rm --init -e ENTROPY_CI_INNER=refresh -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
      -v "$repo:$repo" -w "$repo" "$image" bash "$repo/scripts/ci/stage-linux-engines.sh"
  fi
  local stage_out out cache work
  stage_out=$(realpath -m "$1")
  [ ! -e "$stage_out" ] && [ ! -L "$stage_out" ] || die "$stage_out already exists; refusing to overwrite"
  out=$(dirname "$stage_out")
  cache=$(realpath -m "${ENTROPY_CACHE_DIR:-$HOME/.cache/entropy-ci}")
  mkdir -p "$cache" "$out"
  # A release mirror prefetched by scripts/ci/prefetch-mirror.sh; fetchers verify every SHA-256 anyway.
  if [ -z "${ENTROPY_ENGINE_MIRROR:-}" ] && [ -d "$cache/mirror" ]; then export ENTROPY_ENGINE_MIRROR="$cache/mirror"; fi
  work=$(realpath -m "${ENTROPY_WORK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/entropy-ci-work.XXXXXX")}")
  mkdir -p "$work"
  local mounts=(-v "$repo:$repo:ro" -v "$cache:$cache" -v "$out:$out" -v "$work:$work")
  local passthrough=()
  # ENTROPY_UBUNTU_PACKAGES=latest installs the current Ubuntu 24.04 versions of the locked roots
  # instead of the pinned snapshot set (see resolve_latest_packages).
  [ -z "${ENTROPY_UBUNTU_PACKAGES:-}" ] || passthrough+=(-e "ENTROPY_UBUNTU_PACKAGES=$ENTROPY_UBUNTU_PACKAGES")
  if [ -n "${ENTROPY_ENGINE_MIRROR:-}" ]; then
    local mirror
    mirror=$(realpath -m "$ENTROPY_ENGINE_MIRROR")
    mounts+=(-v "$mirror:$mirror:ro")
    passthrough+=(-e "ENTROPY_ENGINE_MIRROR=$mirror")
  fi

  # ENTROPY_KEEP_CONTAINER=1 keeps the stopped container (named entropy-ci-linux-build) so a failed
  # build can be rerun with `docker start -a entropy-ci-linux-build` without reinstalling packages.
  local lifetime=(--rm)
  [ "${ENTROPY_KEEP_CONTAINER:-0}" != 1 ] || lifetime=(--name entropy-ci-linux-build)
  set +e
  docker run "${lifetime[@]}" --init \
    -e ENTROPY_CI_INNER=stage -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -e ENTROPY_CACHE_DIR="$cache" -e ENTROPY_WORK_DIR="$work" -e ENTROPY_OUT="$stage_out" \
    "${passthrough[@]}" "${mounts[@]}" -w "$repo" "$image" bash "$repo/scripts/ci/stage-linux-engines.sh"
  local status=$?
  set -e
  if [ "${ENTROPY_KEEP_WORK:-0}" != 1 ]; then rm -rf "$work"; fi
  [ $status -eq 0 ] || exit $status

  [ -f "$stage_out/share/entropy/engine-manifest.json" ] || die "stage build finished without a manifest in $stage_out"
  echo
  echo "Staged engines at $stage_out"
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

# Resolve the lock's roots against the current, signed Ubuntu 24.04 archive and use that
# build-local lock from here on: downloads, installed-version checks and license metadata all
# follow it. The repository lock is untouched.
resolve_latest_packages() {
  step "Resolving current Ubuntu packages (not the pinned snapshot)"
  local live_lock="$work/ubuntu-debs.lock.json"
  python3 "$repo/scripts/ci/ubuntu_debs.py" refresh --live --lock "$debs_lock" --out "$live_lock" \
    --pristine /tmp/pristine-packages.txt
  debs_lock=$live_lock
}

# Use an optional locally seeded archive; the fetcher still verifies its locked SHA-256.
fetch_source_engine() {
  local name=$1 prefix=$2 jobs=$3
  local lock_file="$repo/packaging/engines/$name.lock.json" archive
  archive="$cache/downloads/$(json_get "$lock_file" name)"
  local archive_args=()
  if [ -f "$archive" ]; then archive_args=(--archive "$archive"); fi
  python3 "$repo/scripts/fetch-$name.py" --lock "$lock_file" --build-prefix "$prefix" \
    --jobs "$jobs" "${archive_args[@]}"
}

build_engines() {
  step "Fetching pinned engines"
  # Never reuse an extracted or built tree. Keep TMPDIR on the same filesystem as the
  # destinations so the fetchers can publish with os.replace.
  local build_dir
  build_dir=$(mktemp -d "$work/engines.XXXXXX")
  local TMPDIR="$build_dir"
  export TMPDIR
  local fetch="$repo/scripts" lock="$repo/packaging/engines"
  ffmpeg_dir="$build_dir/ffmpeg"
  pdfium_dir="$build_dir/pdfium"
  python3 "$fetch/fetch-ffmpeg.py" --lock "$lock/ffmpeg.lock.json" --dest-dir "$ffmpeg_dir"
  python3 "$fetch/fetch-pdfium.py" --lock "$lock/pdfium.lock.json" --dest-dir "$pdfium_dir"
  step "Building QPDF and Ghostscript from pinned sources"
  local jobs
  jobs=$(nproc)
  qpdf_dir="$build_dir/qpdf"
  gs_dir="$build_dir/ghostscript"
  fetch_source_engine qpdf "$qpdf_dir" "$jobs"
  fetch_source_engine ghostscript "$gs_dir" "$jobs"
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

fix_ownership() {
  [ -n "${HOST_UID:-}" ] || return 0
  chown -R "$HOST_UID:$HOST_GID" "$cache" "$work" "$ENTROPY_OUT" 2>/dev/null || true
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
  bootstrap_apt
  if [ "${ENTROPY_UBUNTU_PACKAGES:-pinned}" = latest ]; then resolve_latest_packages; fi
  install_locked_packages
  build_engines
  stage_engines
  step "Publishing the engine stage"
  mv "$stage" "$ENTROPY_OUT"
}

if [ -n "${ENTROPY_CI_INNER:-}" ]; then inner_main "$@"; else host_main "$@"; fi
