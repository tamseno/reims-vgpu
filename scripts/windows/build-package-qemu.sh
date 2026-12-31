#!/usr/bin/env bash
# MSYS2 CLANG64. Use the same QEMU options as the LTO build in a separate
# directory, with compiler path remapping for redistributable executables.
set -euo pipefail
export PATH="/clang64/bin:/usr/bin:$PATH"
root="$(cd "$(dirname "$0")/../.." && pwd)"
build="$root/target/qemu-package-windows-x86_64"
mkdir -p "$build"
# Invalidate any prior package before testing inputs or changing shared outputs.
printf '%s\n' incomplete >"$build/release-mode"
revision="$(git -C "$root" rev-parse HEAD)"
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
source "$root/scripts/windows/windows-pgo.sh"
check_release_inputs() {
  [[ "$(release_revision "$root")" == "$revision" ]] && release_matches "$root" "$revision" ||
    { echo "Rebuild the clean checkout with --release-lto --no-debug" >&2; exit 2; }
}
mode="$(cat "$root/target/.last-build-mode")"
dist="$root/target/dist-vulkan"
if [[ $# == 2 && $1 == --pgo-use && $2 =~ ^[a-f0-9]{64}$ ]]; then
  test "$mode" = "release-lto-pgo-$2"
  stage="$root/target/windows-pgo/use"
  test "$(cat "$stage/key")" = "$2"
  test "$(cat "$stage/revision")" = "$revision"
  (cd "$stage" && sha256sum -c release.sha256)
  dist="$stage/dist-vulkan"
else
  test $# == 0 && test "$mode" = release-lto || { echo "Expected a matching release build" >&2; exit 2; }
  check_release_inputs
fi
pc="$dist/lib/pkgconfig"
test -s "$pc/reims-vgpu.pc"
test "$mode" = release-lto || test "$(sha256sum "$root/target/windows-pgo/profiles/$2.profdata" | cut -d' ' -f1)" = "$2"
IFS= read -r configured < "$root/target/qemu-build-windows-x86_64/configured-with"
prefix="PKG_CONFIG_PATH=$pc $root/vendor/qemu/configure "
# The incremental PGO link can use an include-only view of this package.
# Reuse just its configure flags. Packaging reads the original package above.
if [[ $mode != release-lto && $configured != "$prefix"* ]]; then
  prefix="PKG_CONFIG_PATH=$dist/lib/pkgconfig-qemu $root/vendor/qemu/configure "
fi
[[ $configured == "$prefix"* ]] || { echo "Run the matching LTO build first" >&2; exit 1; }
# Only the fixed configure switches are space-separated. Preserve both paths.
read -ra flags <<< "${configured#"$prefix"}"
opts=()
for flag in "${flags[@]}"; do
  if [[ "$flag" == --extra-cflags=* ]]; then
    flag="$flag -ffile-prefix-map=$(cygpath -m "$root")=src -ffile-prefix-map=$root=src"
  fi
  opts+=("$flag")
done
cd "$build"
export PKG_CONFIG_PATH="$pc${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
RUSTFLAGS=-Zthreads=4 "$root/vendor/qemu/configure" "${opts[@]}"
RUSTFLAGS=-Zthreads=4 nice -n 10 ninja -j "$REIMS_NINJA_JOBS" qemu-system-x86_64.exe qemu-img.exe
pgo_check_link "$build" "$dist/lib/libreims_vgpu.a"
if [[ $mode != release-lto ]]; then
  (cd "$stage" && sha256sum -c release.sha256)
fi

# stage-runtime.py ships this QEMU stripped. Bind the launcher to the
# stripped image, keeping the regular deployment ready for hot builds.
cd "$root"
source "$root/scripts/windows/release-paths.sh"
reims_release_paths "$root"
python3 -B scripts/windows/qemu-properties.py "$build/qemu-system-x86_64.exe" \
  "$root/target/ctl-help-package.json" --strip /clang64/bin/llvm-strip.exe
export REIMS_CTL_BUILT_QEMU_HELP="$(cygpath -m "$root/target/ctl-help-package.json")"
export CARGO_PROFILE_RELEASE_DEBUG=0 SCCACHE_ALLOW_INCREMENTAL=1 CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-1}"
# The packaged controller embeds a different QEMU digest from the local build.
ctl="$root/target/ctl-package-target"
CARGO_TARGET_DIR="$ctl" nice -n 10 cargo build --release --locked \
  --manifest-path crates/reims-ctl/Cargo.toml
# The digest order is shared with stage-runtime.py. Do not store local paths.
temporary="$(mktemp "$build/release-mode.XXXXXXXX")"
trap 'rm -f -- "$temporary"' EXIT
{
  printf '%s %s\n' "$mode" "$revision"
  for input in "$build/qemu-system-x86_64.exe" "$build/qemu-img.exe" \
               "$ctl/release/reims-ctl.exe" "$dist/bin/reims-vgpu-compile.exe"; do
    test -s "$input"
    sha256sum <"$input" | cut -d' ' -f1
  done
} >"$temporary"
test "$(git -C "$root" rev-parse HEAD)" = "$revision"
test "$(cat "$root/target/.last-build-mode")" = "$mode"
if [[ $mode == release-lto ]]; then check_release_inputs; fi
mv -f -- "$temporary" "$build/release-mode"
trap - EXIT
