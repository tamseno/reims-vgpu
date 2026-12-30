#!/bin/bash
set -euo pipefail
D=$(pwd -P)
case "$D" in /Users/Shared/reims-load-*) ;;*) exit 23;; esac
test -f .load-guard
export CARGO_BUILD_JOBS=6 REIMS_BUILD_JOBS=6 REIMS_NINJA_JOBS=6 REIMS_RUSTC_THREADS=4
export RUSTFLAGS=-Zthreads=4 CARGO_PROFILE_RELEASE_RUSTFLAGS=-Zthreads=4 CARGO_PROFILE_DEV_RUSTFLAGS=-Zthreads=4
export RAYON_NUM_THREADS=1 MAKEFLAGS=-j1
export SCCACHE_DIR="$D/sccache-data" SCCACHE_SERVER_UDS="$D/sc.sock" SCCACHE_IDLE_TIMEOUT=90
arch="$(uname -m)"
case "$arch" in x86_64|arm64) ;;*) exit 24;; esac
export RUSTC_WRAPPER="${LOAD_SCCACHE:-$D/sccache-v0.23.0-x86_64-apple-darwin/sccache}"
test -x "$RUSTC_WRAPPER"
case "$1" in Cell|Grid|Pressure|Cards|Feed|Orbit) ;;*) exit 25;; esac
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export LC_ALL=C
"$RUSTC_WRAPPER" --start-server >/dev/null
trap '"$RUSTC_WRAPPER" --stop-server >/dev/null || :' EXIT
compiler="$(xcrun --find clang++)"
options=()
if [[ $1 = Orbit ]];then options=(-Wno-deprecated-declarations -mmacosx-version-min=26.0 -fblocks);fi
"$RUSTC_WRAPPER" "$compiler" ${options[@]+"${options[@]}"} -arch "$arch" -std=c++17 -O2 -Wall -Wextra -Werror -fobjc-arc -c "$1.mm" -o "$1.o"
"$compiler" -arch "$arch" -fobjc-arc "$1.o" -framework AppKit -framework QuickLookThumbnailing -framework Metal -framework CoreImage -framework QuartzCore -framework CoreGraphics -framework ImageIO -o "$1"
echo "Built $1"
