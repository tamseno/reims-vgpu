#!/usr/bin/env bash
# Sourced by the two release builders. Rust panic locations can survive
# stripping. Map native and slash paths before compiling any Rust inputs.
reims_release_paths() {
  local root="$1" home="${USERPROFILE:-$HOME}" sep=$'\x1f'
  local -a flags=()
  local text="${CARGO_ENCODED_RUSTFLAGS:-}"
  if [[ -z "$text" && -n "${RUSTFLAGS:-}" ]]; then
    read -ra flags <<< "$RUSTFLAGS"
  fi
  if [[ -z "$text" && ${#flags[@]} -eq 0 ]]; then
    flags+=("-Zthreads=${REIMS_RUSTC_THREADS:-4}")
  fi
  local path flag
  for path in "$home" "$root"; do
    local target=builder
    if [[ "$path" == "$root" ]]; then
      target=src
    fi
    local native mixed
    native="$(cygpath -w "$path")" || return 1
    mixed="$(cygpath -m "$path")" || return 1
    flags+=("--remap-path-prefix=$native=$target"
            "--remap-path-prefix=$mixed=$target")
  done
  for flag in "${flags[@]}"; do
    text="${text:+$text$sep}$flag"
  done
  export MSYS2_ENV_CONV_EXCL="${MSYS2_ENV_CONV_EXCL:+$MSYS2_ENV_CONV_EXCL;}CARGO_ENCODED_RUSTFLAGS"
  export CARGO_ENCODED_RUSTFLAGS="$text"
}
