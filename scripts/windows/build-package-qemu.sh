#!/usr/bin/env bash
# MSYS2 CLANG64. Use the same QEMU options as the LTO build in a separate
# directory, with compiler path remapping for redistributable executables.
set -euo pipefail
export PATH="/clang64/bin:/usr/bin:$PATH"
# Honour a smaller build budget without inheriting a global Cargo override.
export REIMS_BUILD_JOBS="${REIMS_BUILD_JOBS:-6}"
export REIMS_NINJA_JOBS="${REIMS_NINJA_JOBS:-$REIMS_BUILD_JOBS}"
for jobs in "$REIMS_BUILD_JOBS" "$REIMS_NINJA_JOBS"; do
  if [[ ! "$jobs" =~ ^[1-6]$ ]]; then
    echo "Set REIMS_BUILD_JOBS and REIMS_NINJA_JOBS to integers from 1 to 6" >&2
    exit 2
  fi
done
export CARGO_BUILD_JOBS="$REIMS_BUILD_JOBS" REIMS_RUSTC_THREADS=4
export RUSTC_WRAPPER="${RUSTC_WRAPPER:-sccache}"
export CARGO_PROFILE_DEV_RUSTFLAGS=-Zthreads=4 CARGO_PROFILE_RELEASE_RUSTFLAGS=-Zthreads=4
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
RUSTFLAGS=-Zthreads=4 "$root/vendor/qemu/configure" "${opts[@]}"
RUSTFLAGS=-Zthreads=4 nice -n 10 ninja -j "$REIMS_NINJA_JOBS" qemu-system-x86_64.exe qemu-img.exe

# stage-runtime.py ships this QEMU stripped. Bind the launcher to the
# stripped image, keeping the regular deployment ready for hot builds.
cd "$root"
source "$root/scripts/windows/release-paths.sh"
reims_release_paths "$root"
python3 -B scripts/windows/qemu-properties.py "$build/qemu-system-x86_64.exe" \
  "$root/target/ctl-help-package.json" --strip /clang64/bin/llvm-strip.exe
export REIMS_CTL_BUILT_QEMU_HELP="$(cygpath -m "$root/target/ctl-help-package.json")"
export CARGO_PROFILE_RELEASE_DEBUG=0 SCCACHE_ALLOW_INCREMENTAL=1 CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-1}"
CARGO_TARGET_DIR="$root/target/ctl-target" nice -n 10 cargo build --release --locked \
  --manifest-path crates/reims-ctl/Cargo.toml
