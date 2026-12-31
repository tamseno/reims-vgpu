#!/usr/bin/env bash
# Run under MSYS2 CLANG64. No compilation and no live targets.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "$here/windows-pgo.sh"
lab="$(mktemp -d "$PWD/headers.XXXXXXXX")"
[[ "$(realpath "$lab")" == "$(pwd -P)"/headers.???????? && ! -L "$lab" ]] || exit 1
trap 'rm -rf -- "$lab"' EXIT
TARGET="$lab/target"
normal="$TARGET/dist-vulkan"
mkdir -p "$normal"/{include,lib/pkgconfig}
printf 'base\n' > "$normal/include/reims_vgpu.h"
printf 'sizes\n' > "$normal/include/reims_wlan_wire_sizes.h"
cat >"$normal/lib/pkgconfig/reims-vgpu.pc" <<'EOF'
prefix=${pcfiledir}/../..
libdir=${prefix}/lib
includedir=${prefix}/include
Name: reims-vgpu
Version: 0.1.0
Description: Header selection test
Libs: -L${libdir} -lreims_vgpu
Cflags: -I${includedir}
EOF
for phase in generate use; do
  DIST="$TARGET/windows-pgo/$phase/dist-vulkan"
  mkdir -p "$DIST"
  cp -R "$normal/." "$DIST"
  PC="$DIST/lib/pkgconfig"
  if [[ "$phase" == generate ]]; then
    sed -i '/^Libs: /s/$/ -lreims_pgort/' "$PC/reims-vgpu.pc"
  fi
  sum="$(sha256sum "$PC/reims-vgpu.pc")"
  pgo_qemu_headers
  [[ "$PC" == "$DIST/lib/pkgconfig-qemu" ]]
  test "$(PKG_CONFIG_PATH="$PC" pkg-config --cflags reims-vgpu)" = \
       "$(PKG_CONFIG_PATH="$normal/lib/pkgconfig" pkg-config --cflags reims-vgpu)"
  libs="$(PKG_CONFIG_PATH="$PC" pkg-config --libs reims-vgpu)"
  [[ "$libs" == *"/$phase/dist-vulkan/"* && "$libs" == *-lreims_vgpu* ]]
  if [[ "$phase" == generate ]]; then
    [[ "$libs" == *-lreims_pgort* ]]
  else
    [[ "$libs" != *-lreims_pgort* ]]
  fi
  [[ "$(sha256sum "$DIST/lib/pkgconfig/reims-vgpu.pc")" == "$sum" ]]
  # A different file, a missing header and an extra file each disable sharing.
  PC="$DIST/lib/pkgconfig"
  printf 'changed\n' > "$DIST/include/reims_vgpu.h"
  ! pgo_same_headers || exit 1
  pgo_qemu_headers
  [[ "$PC" == "$DIST/lib/pkgconfig" ]]
  cp "$normal/include/reims_vgpu.h" "$DIST/include/reims_vgpu.h"
  rm -- "$DIST/include/reims_wlan_wire_sizes.h"
  pgo_qemu_headers
  [[ "$PC" == "$DIST/lib/pkgconfig" ]]
  cp "$normal/include/reims_wlan_wire_sizes.h" "$DIST/include/"
  printf 'extra\n' > "$DIST/include/extra.h"
  pgo_qemu_headers
  [[ "$PC" == "$DIST/lib/pkgconfig" ]]
done
echo 'PGO header tests passed'
