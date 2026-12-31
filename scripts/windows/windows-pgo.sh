#!/usr/bin/env bash
# Windows profile-guided ThinLTO and the shared QEMU link check.
# The collector, the weighted build and the normal distribution have separate Cargo targets.
pgo_fail() { echo "PGO: $1" >&2; exit 2; }
pgo_hash() { sha256sum "$1" | cut -d' ' -f1; }

# Regular ThinLTO uses the shared dist tree. Only attest a clean checkout.
# A source archive without Git can still build a local runtime.
release_revision() (
  cd "$1" || exit 1
  [[ -e .git ]] || exit 1
  git -c core.symlinks=false -c submodule.recurse=false diff --quiet --ignore-submodules=dirty HEAD -- || exit 1
  git -c core.symlinks=false -c submodule.recurse=false rev-parse HEAD
)

release_inputs() (
  cd "$1/target/dist-vulkan" || exit 1
  printf '%s\n' "$2"
  sha256sum lib/libreims_vgpu.a lib/pkgconfig/reims-vgpu.pc bin/reims-vgpu-compile.exe
)

release_matches() {
  local receipt="$1/target/.release-lto-inputs" expected
  [[ -s "$receipt" && ! -L "$receipt" ]] || return 1
  expected="$(release_inputs "$1" "$2")" || return 1
  [[ "$(<"$receipt")" == "$expected" ]]
}

pgo_config() {
  [[ $FAST_MODE == 0 && $NO_DEBUG == 1 && $FULL_STAGE == 0 ]] ||
    pgo_fail 'use --release-lto --no-debug without --full-stage'
  [[ -z "${LLVM_PROFILE_FILE:-}" && -z "${REIMS_DIST_PGO_OPT:-}" ]] ||
    pgo_fail 'clear competing profiling options for this build'
  [[ "${CARGO_PROFILE_RELEASE_LTO:-thin}" == thin && "${CARGO_PROFILE_RELEASE_OPT_LEVEL:-3}" == 3 ]] ||
    pgo_fail 'the profile needs the normal release optimisation settings'
  [[ -n "${RUSTC_WRAPPER:-}" && -z "${RUSTC_WORKSPACE_WRAPPER:-}" ]] ||
    pgo_fail 'the normal compiler cache must be available'
  export CARGO_INCREMENTAL=0
  FORCE=1
  PGO_LAB="$TARGET/windows-pgo"
  PGO_GEN="$PGO_LAB/generate"
  DIST_TARGET="$PGO_LAB/$PGO_PHASE"
  DIST="$DIST_TARGET/dist-vulkan"
  PGO_TOOL="${REIMS_LLVM_PROFDATA:-llvm-profdata}"
  case "$PGO_PHASE" in
    generate)
      BUILD_MODE=release-lto-training
      DIST_ARGS=(--pgo-generate) ;;
    use)
      [[ $PGO_KEY =~ ^[0-9a-f]{64}$ ]] || pgo_fail 'expected a SHA-256 digest'
      PGO_DATA="$PGO_LAB/profiles/$PGO_KEY.profdata"
      [[ -s "$PGO_DATA" && ! -L "$PGO_DATA" && $(pgo_hash "$PGO_DATA") == "$PGO_KEY" ]] ||
        pgo_fail 'missing or mismatched training input'
      BUILD_MODE="release-lto-pgo-$PGO_KEY"
      DIST_ARGS=(--pgo-use "$PGO_KEY") ;;
    *) pgo_fail 'unsupported build' ;;
  esac
}

# Compare the actual pinned sources and toolchains. Keep the fingerprint private.
pgo_fingerprint() {
  (
    cd "$ROOT" || exit 1
    git diff --quiet --ignore-submodules=dirty HEAD -- ||
      pgo_fail 'build training and use from committed sources'
    git -C vendor/qemu apply --reverse --check "$ROOT/patches/qemu.patch" >/dev/null 2>&1 ||
      pgo_fail 'the expected QEMU patch is missing'
    git rev-parse HEAD || exit 1
    git -C vendor/qemu rev-parse HEAD || exit 1
    git -C vendor/qemu diff --binary --no-ext-diff HEAD || exit 1
    git -C vendor/qemu ls-files -o --exclude-standard -z |
      (cd vendor/qemu && xargs -0 -r sha256sum) || exit 1
    git ls-files -o --exclude-standard -z -- .cargo crates xtask scripts/windows |
      xargs -0 -r sha256sum || exit 1
    sha256sum Cargo.lock patches/qemu.patch || exit 1
    rustc -vV && cargo --version && clang --version && "$PGO_TOOL" --version || exit 1
    printf '%s\n' "$CARGO_ENCODED_RUSTFLAGS" "${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-default}"
  ) | sha256sum | cut -d' ' -f1
}

pgo_begin() {
  local major
  major="$(cd "$ROOT" && rustc -vV | sed -n 's/^LLVM version: \([0-9]*\).*/\1/p')"
  [[ -n "$major" && $("$PGO_TOOL" --version) == *"LLVM version $major."* ]] ||
    pgo_fail 'match llvm-profdata to the compiler LLVM major'
  PGO_SOURCE="$(pgo_fingerprint)" || pgo_fail 'cannot verify build inputs'
  if [[ $PGO_PHASE == generate ]]; then
    mkdir -p "$PGO_GEN/smoke" "$PGO_LAB/profiles"
    # Startup queries are never training data.
    export LLVM_PROFILE_FILE="$(cygpath -am "$PGO_GEN/smoke")/%p.profraw"
  else
    [[ $(cat "$PGO_GEN/source") == "$PGO_SOURCE" ]] || pgo_fail 'source or compiler changed'
    (cd "$PGO_GEN" && sha256sum -c reference.sha256)
    python3 -B "$SCRIPT_DIR/pgo-profile.py" "$PGO_TOOL" "$PGO_GEN/reference.profdata" "$PGO_DATA" ||
      pgo_fail 'incompatible profile or no graphics coverage'
  fi
  # A failed link or failed probe must not leave the previous build eligible for packaging.
  printf '%s\n' pgo-incomplete >"$MODE_STAMP"
}

pgo_runtime() {
  local lib="$DIST/lib" pc="$DIST/lib/pkgconfig/reims-vgpu.pc" ld runtime sym
  llvm-nm -g --defined-only -P "$DIST_LIB" |
    awk '$1 ~ /^__llvm_profile_(runtime|filename|raw_version)[.]rvg$/ && length($2)==1 {print $1}' >"$lib/profile-symbols"
  if [[ $PGO_PHASE == use ]]; then
    [[ ! -s "$lib/profile-symbols" ]] || pgo_fail 'the use library is instrumented'
    return
  fi
  # rustc may leave the profile runtime for the final C link on gnullvm.
  if grep -Fxq '__llvm_profile_runtime.rvg' "$lib/profile-symbols"; then
    ld="-Wl,--require-defined=__llvm_profile_runtime.rvg"
  else
    runtime="$(clang --print-resource-dir)/lib/windows/libclang_rt.profile-x86_64.a"
    test -s "$runtime"
    for sym in __llvm_profile_filename __llvm_profile_raw_version; do
      grep -Fxq "$sym.rvg" "$lib/profile-symbols" || pgo_fail 'missing profile data'
      echo "$sym $sym.rvg"
    done >"$lib/profile-rename"
    llvm-objcopy --redefine-syms="$lib/profile-rename" "$runtime" "$lib/libreims_pgort.a"
    ld="-Wl,--require-defined=__llvm_profile_runtime -lreims_pgort"
  fi
  [[ $(grep -c '^Libs: ' "$pc") == 1 ]] || pgo_fail 'unexpected pkg-config layout'
  sed -i "/^Libs: /s/\$/ $ld/" "$pc"
  grep -Fq -- "$ld" "$pc" || pgo_fail 'profile runtime link'
}

# Ninja paths are relative to the build directory, not the caller's working directory.
pgo_check_link() (
  local linked absolute
  cd "$1" || exit 1
  linked="$(ninja -t inputs qemu-system-x86_64.exe | tr -d '\r' |
            grep -E '(^|[/\\])libreims_vgpu[.]a"?$')" || pgo_fail 'missing QEMU link input'
  [[ -n "$linked" && "$linked" != *$'\n'* ]] || pgo_fail 'ambiguous QEMU link inputs'
  if [[ $linked == \"*\" ]]; then linked="${linked:1:-1}"; fi
  absolute="$(cygpath -au "$linked")" || pgo_fail 'invalid QEMU link input'
  [[ "$absolute" -ef "$2" ]] || pgo_fail 'wrong QEMU link input'
)

pgo_finish() {
  local image=qemu-system-x86_64.exe after
  after="$(pgo_fingerprint)" || pgo_fail 'cannot verify completed build'
  [[ $PGO_SOURCE == "$after" ]] || pgo_fail 'build inputs changed'
  if [[ $PGO_PHASE == generate ]]; then
    (
      cd "$PGO_GEN"
      # This invocation must create its own file, even after a failed prior run.
      local sample
      sample="$(mktemp -d "$PGO_GEN/layout.XXXXXXXX")"
      LLVM_PROFILE_FILE="$(cygpath -am "$sample/check.profraw")" "$BUILD/$image" --version >/dev/null
      test -s "$sample/check.profraw"
      # Do not pair an interrupted replacement with the old source stamp.
      printf '%s\n' incomplete > source
      "$PGO_TOOL" merge --num-threads=1 --failure-mode=any -o reference.profdata "$sample/check.profraw"
      rm -- "$sample/check.profraw"
      rmdir "$sample"
      sha256sum reference.profdata > reference.sha256
      printf '%s\n' "$PGO_SOURCE" > source
    )
  else
    [[ $(pgo_hash "$PGO_DATA") == "$PGO_KEY" ]] || pgo_fail 'input changed during build'
    (
      cd "$DIST_TARGET"
      sha256sum dist-vulkan/lib/libreims_vgpu.a dist-vulkan/lib/pkgconfig/reims-vgpu.pc \
        dist-vulkan/bin/reims-vgpu-compile.exe > release.sha256
      printf '%s\n' "$PGO_KEY" > key
      git -C "$ROOT" rev-parse HEAD > revision
    )
  fi
}

# Meson puts this include directory on all system objects. The ordinary
# build and the two PGO phases use different libraries but produce the
# same headers from a given source. Use one spelling for the include path
# only where both trees contain exactly the same regular files.
pgo_same_headers() {
  local a="$TARGET/dist-vulkan/include" b="$DIST/include" files
  [[ -d "$a" && -d "$b" && ! -L "$a" && ! -L "$b" ]] || return 1
  [[ -s "$a/reims_vgpu.h" && -s "$b/reims_vgpu.h" ]] || return 1
  files="$(find "$a" "$b" -mindepth 1 ! -type f -print -quit)" || return 1
  [[ -z "$files" ]] && diff -qr "$a" "$b" >/dev/null
}

pgo_qemu_headers() {
  local pc="$DIST/lib/pkgconfig/reims-vgpu.pc" view="$DIST/lib/pkgconfig-qemu"
  local include tmp
  pgo_same_headers || return 0
  # The view lives beside pkgconfig, so pcfiledir still resolves this
  # phase's library and, for training, its profile runtime.
  include="$(cygpath -am "$TARGET/dist-vulkan/include")"
  [[ $include =~ ^[a-zA-Z]:/[a-zA-Z0-9_./-]+$ ]] || return 0
  [[ $(grep -c '^includedir=' "$pc") == 1 ]] || return 0
  grep -Fxq 'includedir=${prefix}/include' "$pc" || return 0
  [[ ! -L "$view" ]] || pgo_fail 'linked QEMU package directory'
  mkdir -p "$view"
  tmp="$(mktemp "$view/reims-vgpu.pc.XXXXXXXX")"
  sed "s|^includedir=.*|includedir=$include|" "$pc" >"$tmp"
  if cmp -s "$tmp" "$view/reims-vgpu.pc"; then
    rm -- "$tmp"
  else
    mv -fT -- "$tmp" "$view/reims-vgpu.pc"
  fi
  PC="$view"
}
