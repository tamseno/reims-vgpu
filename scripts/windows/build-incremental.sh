#!/usr/bin/env bash
# Portable incremental build + staging/hot-swap pipeline for Windows (MSYS2 CLANG64).
# Defaults to --fast mode (no-LTO, opt-level=2, debug=0, codegen-units=256, CARGO_INCREMENTAL=1,
# CARGO_BUILD_JOBS=6, -Zthreads=4, nice -n 10, auto sccache) for ~15-25s incremental dev rebuilds
# while keeping host desktop & VMs smooth. Pass --release-lto for final -O3 + ThinLTO release builds.
#
# Usage:
#   bash scripts/windows/build-incremental.sh [--fast | --release-lto] [--dry-run] [--deploy]
#                                             [--full-stage] [--portable DIR] [--no-debug] [--force]
#                                             [--pgo-generate | --pgo-use SHA256]
set -euo pipefail

FAST_MODE=1
DRY_RUN=0
DEPLOY=0
FULL_STAGE=0
NO_DEBUG=0
FORCE=0
PGO_PHASE=
PGO_KEY=
PORTABLE="${REIMS_PORTABLE_DIR:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --fast)        FAST_MODE=1; shift ;;
    --release-lto) FAST_MODE=0; shift ;;
    --dry-run)     DRY_RUN=1; shift ;;
    --deploy)      DEPLOY=1; shift ;;
    --full-stage)  FULL_STAGE=1; shift ;;
    --no-debug)    NO_DEBUG=1; shift ;;
    --force)       FORCE=1; shift ;;
    --pgo-generate)
      [[ -z "$PGO_PHASE" ]] || { echo "Choose one PGO phase" >&2; exit 2; }
      PGO_PHASE=generate; shift ;;
    --pgo-use)
      [[ -z "$PGO_PHASE" && $# -ge 2 ]] ||
        { echo "Choose one PGO phase and supply a SHA-256" >&2; exit 2; }
      PGO_PHASE=use; PGO_KEY="$2"; shift 2 ;;
    --portable)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --portable requires a directory path" >&2
        exit 2
      fi
      PORTABLE="$2"
      shift 2
      ;;
    -h|--help)
      sed -n '2,11p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown flag: $1" >&2
      exit 2
      ;;
  esac
done

# Ensure MSYS2 coreutils & CLANG64 tools are on PATH even when invoked without a login shell (`bash -l`).
export PATH="/clang64/bin:/usr/local/bin:/usr/bin:/bin:$PATH"

# Auto-detect repo root from this script's location (scripts/windows/build-incremental.sh).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Auto-detect Cargo / Rustup without hardcoding any username.
if [[ -z "${CARGO_HOME:-}" ]]; then
  if [[ -n "${USERPROFILE:-}" ]]; then
    CARGO_HOME="$(cygpath -m "$USERPROFILE/.cargo" 2>/dev/null || echo "$HOME/.cargo")"
  else
    CARGO_HOME="$HOME/.cargo"
  fi
fi
if [[ -z "${RUSTUP_HOME:-}" ]]; then
  if [[ -n "${USERPROFILE:-}" ]]; then
    RUSTUP_HOME="$(cygpath -m "$USERPROFILE/.rustup" 2>/dev/null || echo "$HOME/.rustup")"
  else
    RUSTUP_HOME="$HOME/.rustup"
  fi
fi
export CARGO_HOME RUSTUP_HOME
CARGO_BIN_UNIX="$(cygpath -u "$CARGO_HOME/bin" 2>/dev/null || echo "$HOME/.cargo/bin")"
export PATH="$CARGO_BIN_UNIX:/clang64/bin:$PATH"

export CC=clang CXX=clang++ AR=llvm-ar CMAKE_GENERATOR="MSYS Makefiles"
export CC_x86_64_pc_windows_gnullvm=clang
export CXX_x86_64_pc_windows_gnullvm=clang++
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CMAKE_GENERATOR_x86_64_pc_windows_gnullvm="MSYS Makefiles"
export PYTHONUTF8=1

# Cap parallelism & CPU priority by default (overriding .cargo/config.toml's `-Zthreads=0` and
# any high host-wide `CARGO_BUILD_JOBS`) so host desktop and running VMs stay smooth during builds.
# Override explicitly with `REIMS_BUILD_JOBS=N` / `REIMS_RUSTC_THREADS=N` if desired.
export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-1}"
export CARGO_BUILD_JOBS="${REIMS_BUILD_JOBS:-6}"
RUSTC_THREADS="${REIMS_RUSTC_THREADS:-4}"
export CARGO_PROFILE_DEV_RUSTFLAGS="${CARGO_PROFILE_DEV_RUSTFLAGS:--Zthreads=${RUSTC_THREADS}}"
export CARGO_PROFILE_RELEASE_RUSTFLAGS="${CARGO_PROFILE_RELEASE_RUSTFLAGS:--Zthreads=${RUSTC_THREADS}}"
NINJA_JOBS="${REIMS_NINJA_JOBS:-$CARGO_BUILD_JOBS}"

# Auto-enable sccache when available on PATH and not explicitly overridden.
# Convert POSIX path via `cygpath -m` so native Windows cargo.exe can exec it cleanly.
if [[ -z "${RUSTC_WRAPPER:-}" ]] && [[ "${REIMS_NO_SCCACHE:-0}" != "1" ]] && command -v sccache >/dev/null 2>&1; then
  SCCACHE_BIN="$(command -v sccache)"
  if command -v cygpath >/dev/null 2>&1; then
    SCCACHE_BIN="$(cygpath -m "$SCCACHE_BIN")"
  fi
  export RUSTC_WRAPPER="$SCCACHE_BIN"
  export SCCACHE_ALLOW_INCREMENTAL="${SCCACHE_ALLOW_INCREMENTAL:-1}"
fi

if [[ "$FAST_MODE" -eq 1 ]]; then
  BUILD_MODE="fast"
  export CARGO_PROFILE_RELEASE_LTO=false
  export CARGO_PROFILE_RELEASE_OPT_LEVEL=2
  export CARGO_PROFILE_RELEASE_DEBUG=0
  export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256
else
  BUILD_MODE="release-lto"
  source "$SCRIPT_DIR/release-paths.sh"
  reims_release_paths "$ROOT"
  if [[ "$NO_DEBUG" -eq 1 ]]; then
    # Opt-in: 1-time dep rebuild, then ~5x smaller libreims_vgpu.a / qemu.exe & faster objcopy/lld.
    export CARGO_PROFILE_RELEASE_DEBUG=0
  else
    BUILD_MODE=release-lto-default
  fi
fi

# Auto-detect sibling metal2vulkan checkout if present (optional; Cargo may also fetch via git).
M2V_ROOT="${REIMS_M2V_ROOT:-}"
if [[ -z "$M2V_ROOT" ]]; then
  for cand in "$ROOT/../metal2vulkan" "$ROOT/../metal2vulkan-custom"; do
    if [[ -f "$cand/Cargo.toml" ]]; then
      M2V_ROOT="$(cd "$cand" && pwd)"
      break
    fi
  done
fi

BT_ROOT="${REIMS_BT_ROOT:-$ROOT/tools/reims-win-bt-bridge}"
TARGET="$ROOT/target"
DIST="$TARGET/dist-vulkan"
BUILD="$TARGET/qemu-build-windows-x86_64"
STAGE="$TARGET/qemu-stage"
MODE_STAMP="$TARGET/.last-build-mode"
DIST_TARGET="$TARGET"
DIST_ARGS=()
if [[ -n "$PGO_PHASE" ]]; then
  source "$SCRIPT_DIR/windows-pgo.sh"
  pgo_config
fi

if [[ -n "$PORTABLE" ]]; then
  PORTABLE="$(cygpath -u "$PORTABLE" 2>/dev/null || echo "$PORTABLE")"
fi

# If switching between --fast and --release-lto, force Rust targets to rebuild under the new profile.
MODE_CHANGED=0
PREV_MODE="$(cat "$MODE_STAMP" 2>/dev/null || true)"
if [[ "$PREV_MODE" != "$BUILD_MODE" ]]; then
  MODE_CHANGED=1
  echo "=== Build profile changed ($PREV_MODE -> $BUILD_MODE); rebuilding Rust targets ==="
fi

if [[ "$BUILD_MODE" == release-lto ]]; then
  source "$SCRIPT_DIR/windows-pgo.sh"
  RELEASE_REV="$(release_revision "$ROOT" || echo unverified)"
  # Never sign an archive left behind by another checkout or build mode.
  if [[ "$FORCE" == 0 && "$MODE_CHANGED" == 0 ]] && ! release_matches "$ROOT" "$RELEASE_REV"; then
    FORCE=1
  fi
fi

echo "=== Build mode: $BUILD_MODE (jobs=$CARGO_BUILD_JOBS, -Zthreads=$RUSTC_THREADS, wrapper=${RUSTC_WRAPPER:-none}) ==="

T_START=$SECONDS

# Return 0 (true) if $ref does not exist, mode switched, or any file under remaining paths is newer.
needs_rebuild() {
  local ref="$1"
  shift
  if [[ "$FAST_MODE" -eq 0 && "$SCRIPT_DIR/release-paths.sh" -nt "$ref" ]]; then
    return 0
  fi
  if [[ "$FORCE" -eq 1 ]] || [[ "$MODE_CHANGED" -eq 1 ]] || [[ ! -f "$ref" ]]; then
    return 0
  fi
  local existing=("$ROOT/.cargo/config.toml" "$ROOT/rust-toolchain.toml")
  local p
  for p in "$@"; do
    if [[ -e "$p" ]]; then
      existing+=("$p")
    fi
  done
  if [[ "${#existing[@]}" -eq 0 ]]; then
    return 1
  fi
  local newer
  newer="$(find "${existing[@]}" -type f \
    ! -path '*/target/*' \
    ! -path '*/.git/*' \
    -newer "$ref" -print -quit 2>/dev/null || true)"
  [[ -n "$newer" ]]
}

# =============================================================================
# [0/5] Auto-apply patches/qemu.patch into vendor/qemu if present and unapplied
# =============================================================================
QEMU_PATCH="$ROOT/patches/qemu.patch"
if [[ -f "$QEMU_PATCH" ]] && [[ -d "$ROOT/vendor/qemu/.git" || -f "$ROOT/vendor/qemu/.git" ]]; then
  if git -C "$ROOT/vendor/qemu" apply --check --reverse "$QEMU_PATCH" >/dev/null 2>&1; then
    echo "=== [0/5] vendor/qemu patch already applied ==="
  elif git -C "$ROOT/vendor/qemu" apply --check "$QEMU_PATCH" >/dev/null 2>&1; then
    echo "=== [0/5] Applying patches/qemu.patch into vendor/qemu ==="
    if [[ "$DRY_RUN" -eq 0 ]]; then
      git -C "$ROOT/vendor/qemu" apply "$QEMU_PATCH"
    else
      echo "  [dry-run] would run: git -C $ROOT/vendor/qemu apply $QEMU_PATCH"
    fi
  else
    echo "=== [0/5] Note: patches/qemu.patch neither cleanly applies nor reverses (vendor/qemu has local edits) ==="
  fi
fi

if [[ "$DRY_RUN" == 0 ]]; then
  mkdir -p "$TARGET"
  if [[ -n "$PGO_PHASE" ]]; then
    pgo_begin
  else
    # Both fast and regular builds can overwrite the shared distribution.
    printf '%s\n' build-incomplete >"$MODE_STAMP"
  fi
fi

# =============================================================================
# [1/5] reims-win-bt-bridge.exe (only if bt-bridge sources changed)
# =============================================================================
BT_OUT="$BT_ROOT/target/release/reims-win-bt-bridge.exe"
T1=$SECONDS
if [[ -f "$BT_ROOT/Cargo.toml" ]]; then
  if needs_rebuild "$BT_OUT" "$BT_ROOT/src" "$BT_ROOT/Cargo.toml" "$BT_ROOT/Cargo.lock"; then
    echo "=== [1/5] Building reims-win-bt-bridge.exe ($BUILD_MODE) ==="
    if [[ "$DRY_RUN" -eq 0 ]]; then
      (cd "$BT_ROOT" && nice -n 10 cargo build --release)
      test -x "$BT_OUT"
    else
      echo "  [dry-run] would run: cargo build --release ($BUILD_MODE) in $BT_ROOT"
    fi
  else
    echo "=== [1/5] SKIP reims-win-bt-bridge.exe (up to date) ==="
  fi
else
  echo "=== [1/5] SKIP reims-win-bt-bridge.exe (not found at $BT_ROOT) ==="
fi
echo "    [1/5 elapsed: $((SECONDS - T1))s]"

# =============================================================================
# [2/5] libreims_vgpu.a + reims-vgpu-compile.exe via cargo xtask dist
# =============================================================================
DIST_LIB="$DIST/lib/libreims_vgpu.a"
DIST_HELPER="$DIST/bin/reims-vgpu-compile.exe"
T2=$SECONDS
# An unchanged dist preserves file mtimes. Track the last successful check
# separately so touching xtask without changing library bytes costs one check.
DIST_CHECK="$DIST_TARGET/.dist-inputs-checked"
DIST_WATCH=(
  "$ROOT/Cargo.toml" "$ROOT/Cargo.lock" "$ROOT/xtask/Cargo.toml" "$ROOT/xtask/src"
  "$ROOT/crates/reims-vgpu"
  "$ROOT/crates/reims-vgpu-c"
  "$ROOT/crates/reims-vgpu-vulkan"
  "$ROOT/crates/reims-vgpu-window"
  "$ROOT/crates/reims-vgpu-graphics"
  "$ROOT/crates/reims-vgpu-video"
  "$ROOT/crates/reims-vgpu-wireless"
  "$ROOT/crates/reims-vgpu-awdl"
  "$ROOT/crates/reims-vgpu-bt-arbiter"
)
if [[ -n "$M2V_ROOT" ]]; then
  DIST_WATCH+=(
    "$M2V_ROOT/Cargo.toml" "$M2V_ROOT/Cargo.lock"
    "$M2V_ROOT/crates/metal2vulkan"
    "$M2V_ROOT/crates/metal2vulkan-air"
    "$M2V_ROOT/crates/metal2vulkan-runtime"
  )
fi
if [[ ! -f "$DIST_LIB" || ! -x "$DIST_HELPER" || ! -f "$DIST/lib/pkgconfig/reims-vgpu.pc" ]] ||
   needs_rebuild "$DIST_CHECK" "${DIST_WATCH[@]}"; then
  echo "=== [2/5] Building reims-vgpu static library ($BUILD_MODE, CARGO_INCREMENTAL=$CARGO_INCREMENTAL cargo xtask dist) ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    # Optimise the symbol-list walks in the dependency-free host xtask only.
    # The helper and the static library still use their original release profile.
    DIST_CONFIG=()
    if [[ "$FAST_MODE" -eq 1 ]]; then
      DIST_CONFIG=(--config 'profile.dev.package.xtask.opt-level=2')
    fi
    (cd "$ROOT" && CARGO_TARGET_DIR="$DIST_TARGET" nice -n 10 cargo "${DIST_CONFIG[@]}" xtask dist "${DIST_ARGS[@]}")
    if [[ -n "$PGO_PHASE" ]]; then pgo_runtime; fi
    test -s "$DIST_LIB"
    test -f "$DIST/lib/pkgconfig/reims-vgpu.pc"
    test -x "$DIST_HELPER"
    touch -r "$MODE_STAMP" "$DIST_CHECK"
  else
    echo "  [dry-run] would run: CARGO_INCREMENTAL=1 cargo xtask dist ($BUILD_MODE)"
  fi
else
  echo "=== [2/5] SKIP cargo xtask dist (libreims_vgpu.a & helper up to date) ==="
fi
echo "    [2/5 elapsed: $((SECONDS - T2))s]"

# =============================================================================
# [3/5] QEMU x86_64-softmmu (target ONLY qemu-system-x86_64.exe)
# =============================================================================
T3=$SECONDS
PC="$DIST/lib/pkgconfig"
if [[ -n "$PGO_PHASE" && "$DRY_RUN" == 0 ]]; then
  pgo_qemu_headers
fi
PREFIX=/reims-ctl-qemu
QEMU_CONFIGURE=(
  --target-list=x86_64-softmmu
  --enable-whpx
  --enable-spice-protocol
  --enable-spice
  --disable-sdl
  --enable-gtk
  --enable-slirp
  --enable-libusb
  --enable-usb-redir
  --enable-gnutls
  --enable-zstd
  --disable-guest-agent
  --extra-cflags=-Wno-pragma-pack
  --bindir=bin
  --enable-reims-vgpu
  --disable-docs
  --disable-tests
  --disable-werror
  --disable-containers
  --container-command=no
)
mkdir -p "$BUILD"
CONFIGURED="PKG_CONFIG_PATH=$PC $ROOT/vendor/qemu/configure --prefix=$PREFIX ${QEMU_CONFIGURE[*]}"
NEED_CONFIG=0
if [[ ! -f "$BUILD/build.ninja" ]] ||
   [[ "$(cat "$BUILD/configured-with" 2>/dev/null || true)" != "$CONFIGURED" ]] ||
   ! cmp -s "$PC/reims-vgpu.pc" "$BUILD/reims-vgpu.pc.configured" ||
   ! NINJA_DRY="$(ninja -C "$BUILD" -n qemu-system-x86_64.exe 2>&1)"; then
  NEED_CONFIG=1
fi

if [[ "$NEED_CONFIG" -eq 1 ]]; then
  echo "=== [3/5] Re-configuring QEMU (reims-vgpu.pc or configure args changed) ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    (cd "$BUILD" && PKG_CONFIG_PATH="$PC${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" \
      "$ROOT/vendor/qemu/configure" --prefix="$PREFIX" "${QEMU_CONFIGURE[@]}")
    cp "$PC/reims-vgpu.pc" "$BUILD/reims-vgpu.pc.configured"
    printf '%s\n' "$CONFIGURED" >"$BUILD/configured-with"
  else
    echo "  [dry-run] would run vendor/qemu/configure"
  fi
fi

if [[ "$NEED_CONFIG" -eq 1 ]]; then
  NINJA_DRY="$(ninja -C "$BUILD" -n qemu-system-x86_64.exe 2>&1 || true)"
fi
if [[ "$NINJA_DRY" == *"no work to do"* ]] && [[ "$NEED_CONFIG" -eq 0 ]]; then
  echo "=== [3/5] SKIP ninja qemu-system-x86_64.exe (no work to do) ==="
else
  echo "=== [3/5] Building qemu-system-x86_64.exe ONLY (skipping qemu-system-x86_64w & tools) ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    nice -n 10 ninja -C "$BUILD" -j "$NINJA_JOBS" qemu-system-x86_64.exe
    test -x "$BUILD/qemu-system-x86_64.exe"
  else
    echo "  [dry-run] would run: ninja -C $BUILD -j $NINJA_JOBS qemu-system-x86_64.exe"
    echo "$NINJA_DRY" | head -n 10
  fi
fi
if [[ "$DRY_RUN" == 0 && ( -n "$PGO_PHASE" || "$PREV_MODE" == release-lto-pgo-* ||
                           "$PREV_MODE" == release-lto-training || "$PREV_MODE" == *-incomplete ) ]]; then
  [[ -n "$PGO_PHASE" ]] || source "$SCRIPT_DIR/windows-pgo.sh"
  if [[ $PC == "$DIST/lib/pkgconfig-qemu" ]]; then
    pgo_same_headers || pgo_fail 'the QEMU headers changed while linking'
  fi
  pgo_check_link "$BUILD" "$DIST_LIB"
fi
echo "    [3/5 elapsed: $((SECONDS - T3))s]"

# =============================================================================
# [4/5] reims-ctl.exe (only if reims-ctl / reims-restore / prebuilts changed)
# =============================================================================
CTL_OUT="$TARGET/ctl-target/release/reims-ctl.exe"
T4=$SECONDS
HELP_JSON="$TARGET/ctl-help.json"
PIN_ARGS=()
PIN_REQUIRED=0
if [[ "$FAST_MODE" -eq 1 ]]; then
  # The table stays embedded. Bind it to the current QEMU with a fixed-size
  # stamp beside the launcher, never by trusting help text from that directory.
  HELP_JSON="$TARGET/ctl-help-fast.json"
  CTL_PIN="$TARGET/ctl-target/release/reims-ctl.qemu-pin"
  PIN_ARGS=(--fast-pin "$CTL_PIN")
  if [[ ! -f "$CTL_PIN" || ! -f "$HELP_JSON" ]]; then
    PIN_REQUIRED=1
  fi
fi
# Pin only the static, successful device-property queries. A different
# executable (including a local rebuild) always falls back to live probing.
if [[ "$PIN_REQUIRED" -eq 1 || "$BUILD/qemu-system-x86_64.exe" -nt "$CTL_OUT" ]] ||
   [[ "$SCRIPT_DIR/qemu-properties.py" -nt "$CTL_OUT" ]] ||
   needs_rebuild "$CTL_OUT" \
    "$ROOT/crates/reims-ctl" \
    "$ROOT/crates/reims-restore" \
    "$ROOT/guest/prebuilt" "$ROOT/guest/prebuilt-arm64e" \
    "$ROOT/guest/wlan/src/RwlnBuild.hpp" \
    "$ROOT/firmware/prebuilt" "$ROOT/firmware/ambrosia/Makefile" \
    "$ROOT/firmware/ambrosia/ReimsGraphicsModule.c" "$ROOT/firmware/ambrosia/AmbrosiaGraphics.h" \
    "$ROOT/crates/reims-vgpu-graphics/include/reims_graphics_wire.h"; then
  echo "=== [4/5] Building reims-ctl.exe ($BUILD_MODE, --locked) ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    python3 -B "$SCRIPT_DIR/qemu-properties.py" "$BUILD/qemu-system-x86_64.exe" "$HELP_JSON" "${PIN_ARGS[@]}"
    (cd "$ROOT" && REIMS_CTL_BUILT_QEMU_HELP="$(cygpath -m "$HELP_JSON")" CARGO_TARGET_DIR="$TARGET/ctl-target" \
      nice -n 10 cargo build --release --locked --manifest-path crates/reims-ctl/Cargo.toml)
    test -x "$CTL_OUT"
  else
    echo "  [dry-run] would run: cargo build --release --locked --manifest-path crates/reims-ctl/Cargo.toml ($BUILD_MODE)"
  fi
else
  echo "=== [4/5] SKIP reims-ctl.exe (up to date) ==="
fi
echo "    [4/5 elapsed: $((SECONDS - T4))s]"

if [[ "$DRY_RUN" -eq 0 ]]; then
  if [[ -n "$PGO_PHASE" ]]; then
    pgo_finish
  elif [[ "$BUILD_MODE" == release-lto ]]; then
    [[ "$(release_revision "$ROOT" || echo unverified)" == "$RELEASE_REV" ]] ||
      { echo "Release sources changed during the build" >&2; exit 2; }
    release_inputs "$ROOT" "$RELEASE_REV" >"$TARGET/.release-lto-inputs"
  fi
  printf '%s\n' "$BUILD_MODE" >"$MODE_STAMP"
fi

# =============================================================================
# [5/5] Staging / Hot-Swap Deployment / DLL Verification
# =============================================================================
T5=$SECONDS
if [[ "$FULL_STAGE" -eq 1 ]]; then
  echo "=== [5/5] Full staging (--full-stage): ninja install + CLANG64 DLL sync ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    rm -rf "$STAGE"
    DESTDIR="$(cygpath -w "$STAGE")" ninja -C "$BUILD" -j "$NINJA_JOBS" install >/dev/null
    STAGED_BIN="$(find "$STAGE" -path "*/bin/qemu-system-x86_64.exe" -print -quit)"
    STAGED_ROOT="${STAGED_BIN%/bin/*}"
    cp "$DIST_HELPER" "$STAGED_ROOT/bin/"
    {
      for exe in qemu-system-x86_64.exe qemu-img.exe reims-vgpu-compile.exe; do
        if [[ -f "$STAGED_ROOT/bin/$exe" ]]; then
          ldd "$STAGED_ROOT/bin/$exe" | awk '$3 ~ "^/clang64/" { print $3 }'
        fi
      done
      for dll in libva libva_win32 vaon12_drv_video libusb-1.0; do
        if [[ -f "/clang64/bin/$dll.dll" ]]; then
          echo "/clang64/bin/$dll.dll"
          ldd "/clang64/bin/$dll.dll" | awk '$3 ~ "^/clang64/" { print $3 }'
        fi
      done
    } | sort -u | while read -r dll; do
      cp "$dll" "$STAGED_ROOT/bin/"
    done
    PATH="" "$STAGED_ROOT/bin/qemu-system-x86_64.exe" -device help > "$STAGE/devices.txt"
    grep -F '"reims-graphics-pci"' "$STAGE/devices.txt"
    grep -F '"reims-wlan"' "$STAGE/devices.txt"
    grep -F '"usb-reims-bt"' "$STAGE/devices.txt"
    grep -F '"usb-redir"' "$STAGE/devices.txt"
    echo "  staged standalone QEMU bundle under $STAGED_ROOT"
  else
    echo "  [dry-run] would run full ninja install + DLL sync into $STAGE"
  fi
elif [[ "$DEPLOY" -eq 1 ]]; then
  if [[ -z "$PORTABLE" ]]; then
    echo "ERROR: --deploy requires --portable <DIR> or REIMS_PORTABLE_DIR=<DIR>" >&2
    exit 2
  fi
  echo "=== [5/5] Incremental hot-swap deploy into $PORTABLE ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    # Other portable installations can run at the same time. Ask only about
    # this exact image, passing its path as data even if it contains spaces.
    reims_image_is_idle() {
      local native
      native="$(cygpath -aw "$1")" || return 1
      REIMS_DEPLOY_IMAGE="$native" powershell.exe -NoProfile -NonInteractive -Command '
        $ErrorActionPreference = "Stop"
        $image = $env:REIMS_DEPLOY_IMAGE.Replace("\", "\\")
        $q = [char]34
        if (Get-CimInstance -ClassName Win32_Process -Filter "ExecutablePath = $q$image$q") { exit 1 }
      '
    }
    if ! reims_image_is_idle "$PORTABLE/qemu/bin/qemu-system-x86_64.exe"; then
      echo "ERROR: Cannot verify that QEMU in $PORTABLE is idle. Stop the VM before --deploy." >&2
      exit 1
    fi
    if [[ -x "$BT_OUT" ]] && ! cmp -s "$BT_OUT" "$PORTABLE/bin/reims-win-bt-bridge.exe" &&
       ! reims_image_is_idle "$PORTABLE/bin/reims-win-bt-bridge.exe"; then
      echo "ERROR: Cannot verify that the Bluetooth bridge in $PORTABLE is idle." >&2
      exit 1
    fi
    mkdir -p "$PORTABLE/bin" "$PORTABLE/qemu/bin"
    copy_if_diff() {
      local src="$1" dst="$2"
      if ! cmp -s "$src" "$dst" 2>/dev/null; then
        cp -f "$src" "$dst"
        echo "  deployed: $(basename "$dst") ($(stat -c%s "$dst") B)"
      else
        echo "  unchanged: $(basename "$dst")"
      fi
    }
    copy_if_diff "$BUILD/qemu-system-x86_64.exe" "$PORTABLE/qemu/bin/qemu-system-x86_64.exe"
    copy_if_diff "$DIST_HELPER"                  "$PORTABLE/qemu/bin/reims-vgpu-compile.exe"
    copy_if_diff "$CTL_OUT"                      "$PORTABLE/bin/reims-ctl.exe"
    if [[ "$FAST_MODE" -eq 1 ]]; then
      copy_if_diff "$CTL_PIN" "$PORTABLE/bin/reims-ctl.qemu-pin"
      cmp -s "$CTL_PIN" "$PORTABLE/bin/reims-ctl.qemu-pin"
    fi
    if [[ -x "$BT_OUT" ]]; then
      copy_if_diff "$BT_OUT" "$PORTABLE/bin/reims-win-bt-bridge.exe"
    fi

    echo "=== Verifying deployed QEMU standalone (empty PATH) ==="
    PATH="" "$PORTABLE/qemu/bin/qemu-system-x86_64.exe" -device help > "$TARGET/devices_check.txt"
    grep -F '"reims-graphics-pci"' "$TARGET/devices_check.txt"
    grep -F '"reims-wlan"'         "$TARGET/devices_check.txt"
    grep -F '"usb-reims-bt"'       "$TARGET/devices_check.txt"
    grep -F '"usb-redir"'          "$TARGET/devices_check.txt"
  else
    echo "  [dry-run] would hot-swap changed EXEs into $PORTABLE and verify standalone -device help"
  fi
elif [[ -n "$PORTABLE" ]] && [[ -d "$PORTABLE/qemu/bin" ]]; then
  echo "=== [5/5] Verify built qemu-system-x86_64.exe against $PORTABLE/qemu/bin DLLs ==="
  if [[ "$DRY_RUN" -eq 0 ]]; then
    MISSING_DLLS=0
    while read -r dll; do
      base="$(basename "$dll")"
      if [[ ! -f "$PORTABLE/qemu/bin/$base" ]]; then
        echo "  MISSING DLL in $PORTABLE/qemu/bin: $base (run with --full-stage or copy it!)" >&2
        MISSING_DLLS=1
      fi
    done < <(ldd "$BUILD/qemu-system-x86_64.exe" | awk '$3 ~ "^/clang64/" { print $3 }' | sort -u)
    test "$MISSING_DLLS" -eq 0
    echo "  all CLANG64 DLL dependencies present in $PORTABLE/qemu/bin (re-run with --deploy after stopping VM)"
  else
    echo "  [dry-run] would verify DLL coverage in $PORTABLE/qemu/bin"
  fi
else
  echo "=== [5/5] Build artifacts ready (pass --full-stage or --portable DIR --deploy to stage) ==="
fi
echo "    [5/5 elapsed: $((SECONDS - T5))s]"
echo "=== INCREMENTAL BUILD COMPLETE ($BUILD_MODE) in $((SECONDS - T_START))s ==="
