# Windows runtime for Reims-Go · Tamseno

The desktop and the portable runtime have separate releases under
[tamseno/Reims-Go](https://github.com/tamseno/Reims-Go/releases).
The runtime ID is the first nine characters of the runtime source revision.
Use a new revision for a changed binary. Never replace an already published
archive under the same ID. These tools prepare files without publishing them.

## Build inputs

Use a clean checkout on Windows x64 with MSYS2 CLANG64 and the requirements
of the incremental build. Use the pinned QEMU checkout with the project's
patch applied. The packaging commands check the patch against the compiled
sources and read the reims-util and metal2vulkan revisions from this tree.
Use a fresh output directory for each release. Keep local VM folders, caches,
logs, firmware overrides, launchers and installers outside this directory.

In an MSYS2 CLANG64 shell with sccache on PATH, set process-local limits.
If the checkout or home contains spaces, supply the rustc arguments via
Cargo's encoded rustflags instead of splitting on whitespace.

```bash
export CARGO_BUILD_JOBS=6 REIMS_BUILD_JOBS=6 REIMS_NINJA_JOBS=6 REIMS_RUSTC_THREADS=4
export CARGO_PROFILE_DEV_RUSTFLAGS=-Zthreads=4 CARGO_PROFILE_RELEASE_RUSTFLAGS=-Zthreads=4
export RUSTC_WRAPPER="$(cygpath -m "$(command -v sccache)")" CARGO_INCREMENTAL=0
export RUSTFLAGS="-Zthreads=4 --remap-path-prefix=$(cygpath -w "$USERPROFILE")=builder --remap-path-prefix=$(cygpath -m "$USERPROFILE")=builder --remap-path-prefix=$(cygpath -w "$PWD")=src"
bash scripts/windows/build-incremental.sh --force --release-lto --no-debug
bash scripts/windows/build-package-qemu.sh
(cd "$UTIL_REPO" && CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_LTO=thin cargo +nightly-2026-11-03 build --release --locked -j6)
```

## Stage and verify

Use Python 3.14 for zstd support. In PowerShell, set the input paths below.
`$Portable` is the reference directory with the matching MSYS2 libraries
and QEMU resources. Neither the reference executables nor any VM files are
copied. Use a clean pinned utility checkout for `$UtilRepo`.

```powershell
py -3.14 scripts/windows/stage-runtime.py source --out $Out --util-repo $UtilRepo
py -3.14 scripts/windows/stage-runtime.py runtime --out $Out --util-repo $UtilRepo --portable $Portable
py -3.14 scripts/windows/stage-msys2-sources.py --out $Out
py -3.14 scripts/windows/pack-runtime.py $Out
```

Inspect the source omissions, per-program hashes, licenses and runtime file
list under `audit/`. The packer requires the exact staged file set and reads
the compressed runtime back before emitting SHA256SUMS.txt. Upload the three
archives and the sums as a GitHub prerelease tagged `runtime-<id>`.
The desktop build pins the archive digest in its executable. Test first
launch with and without the archive, then fetch the published release into
an empty test profile to verify the online path.
