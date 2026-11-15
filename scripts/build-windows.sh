#!/usr/bin/env bash
# Cross-compile Entropy for Windows x86-64 (UCRT) from Linux.
#
# Requires:
#   - llvm-mingw UCRT toolchain (https://github.com/mstorsjo/llvm-mingw)
#   - MSYS2 UCRT64 sysroot from scripts/fetch-msys2.py --from-lock
#     packaging/windows/msys2.lock.json
#   - rustup target x86_64-pc-windows-gnullvm
#
# Usage:
#   LLVM_MINGW=/path/to/llvm-mingw WIN_SYSROOT=/path/to/sysroot \
#     scripts/build-windows.sh [cargo args, default: build --release -p entropy-app]
set -euo pipefail

: "${LLVM_MINGW:?set LLVM_MINGW to the llvm-mingw toolchain directory}"
: "${WIN_SYSROOT:?set WIN_SYSROOT to the MSYS2 UCRT64 sysroot}"
target=x86_64-pc-windows-gnullvm
triple=x86_64-w64-mingw32
upper=X86_64_PC_WINDOWS_GNULLVM

export PATH="$LLVM_MINGW/bin:$PATH"
export "CARGO_TARGET_${upper}_LINKER=$triple-clang"
export "CC_x86_64_pc_windows_gnullvm=$triple-clang"
export "CXX_x86_64_pc_windows_gnullvm=$triple-clang++"
export "AR_x86_64_pc_windows_gnullvm=llvm-ar"
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_SYSROOT_DIR="$WIN_SYSROOT"
export PKG_CONFIG_LIBDIR="$WIN_SYSROOT/ucrt64/lib/pkgconfig:$WIN_SYSROOT/ucrt64/share/pkgconfig"
unset PKG_CONFIG_PATH
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/entropy-win/target}"
# Host build scripts (glib-compile-resources) still run natively.
# gtk4.pc asks for -lvulkan, but MSYS2 ships the import library as
# libvulkan-1.dll.a; expose it under the requested name.
shim="$CARGO_TARGET_DIR/linkshim"
mkdir -p "$shim"
cp -f "$WIN_SYSROOT/ucrt64/lib/libvulkan-1.dll.a" "$shim/libvulkan.dll.a"
export "CARGO_TARGET_${upper}_RUSTFLAGS=-L native=$WIN_SYSROOT/ucrt64/lib -L native=$shim"
if [ $# -eq 0 ]; then
  set -- build --release --locked -p entropy-app
fi
subcommand=$1; shift
exec cargo "$subcommand" --target "$target" "$@"
