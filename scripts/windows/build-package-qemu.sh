#!/usr/bin/env bash
# MSYS2 CLANG64. Use the same QEMU options as the LTO build in a separate
# directory, with compiler path remapping for redistributable executables.
set -euo pipefail
export PATH="/clang64/bin:/usr/bin:$PATH"
export CARGO_BUILD_JOBS=6 REIMS_BUILD_JOBS=6 REIMS_NINJA_JOBS=6 REIMS_RUSTC_THREADS=4
export RUSTFLAGS=-Zthreads=4 RUSTC_WRAPPER=sccache
export CC=clang CXX=clang++ AR=llvm-ar PYTHONUTF8=1
root="$(cd "$(dirname "$0")/../.." && pwd)"
build="$root/target/qemu-package-windows-x86_64"
pc="$root/target/dist-vulkan/lib/pkgconfig"
test "$(cat "$root/target/.last-build-mode")" = release-lto
test -s "$pc/reims-vgpu.pc"
read -ra flags < "$root/target/qemu-build-windows-x86_64/configured-with"
[[ "${flags[1]}" = "$root/vendor/qemu/configure" ]] || { echo "Run the LTO build first"; exit 1; }
opts=()
for flag in "${flags[@]:2}"; do
  if [[ "$flag" == --extra-cflags=* ]]; then
    flag="$flag -ffile-prefix-map=$(cygpath -m "$root")=src -ffile-prefix-map=$root=src"
  fi
  opts+=("$flag")
done
mkdir -p "$build"
cd "$build"
export PKG_CONFIG_PATH="$pc${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
"$root/vendor/qemu/configure" "${opts[@]}"
nice -n 10 ninja -j "$REIMS_NINJA_JOBS" qemu-system-x86_64.exe qemu-img.exe
