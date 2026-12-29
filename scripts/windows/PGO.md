# Windows profile-guided builds

The default package uses ThinLTO. To measure profile-guided optimisation, train the Rust static library and its target dependencies on a representative workload. The compiler helper, launcher and QEMU C sources keep their normal flags.

Use a clean, committed tree with the pinned QEMU checkout and matching LLVM tools. Keep the same Cargo.lock, compiler, flags and machine configuration between stages. Use the regular release as the control. The commands below run serially in MSYS2 CLANG64.

```bash
export REIMS_BUILD_JOBS=1 REIMS_NINJA_JOBS=1 CARGO_BUILD_JOBS=1
export REIMS_RUSTC_THREADS=4 RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0
build=(bash scripts/windows/build-incremental.sh --release-lto --no-debug --force)
"${build[@]}"
"${build[@]}" --pgo-generate
```

The instrumented executable belongs in a test environment only. For a standalone test installation, add the usual `--deploy --portable DIR` to the build commands with the machine off. Start a fresh run with `LLVM_PROFILE_FILE` set in the launcher's process environment to an absolute path inside an empty private directory, ending in `%p.profraw`. Keep tracing off. Record the PID of the actual VM. Shut it down normally before collecting the profile.

Use only the completed VM process's file. The application probes can produce empty or irrelevant profiles. The reference under `target/windows-pgo/generate` is a separate layout check. It is never a training input.

```bash
# Set raw to the verified VM file in the private directory.
lab=target/windows-pgo
merged="$lab/profiles/merged.profdata"
llvm-profdata merge --failure-mode=any --num-threads=1 -o "$merged" "$raw"
key="$(sha256sum "$merged" | cut -d' ' -f1)"
cp "$merged" "$lab/profiles/$key.profdata"
"${build[@]}" --pgo-use "$key"
```

The use phase validates the digest, source identity, toolchain, function names, control-flow hashes, counter layouts and graphics coverage. The final library contains no training runtime. Keep raw and indexed profiles private. Compare identical content and load, including tail latency and CPU time, before deciding which binary to keep.

For an approved profile-guided package, also pass `--pgo-use "$key"` to `scripts/windows/build-package-qemu.sh` and to the source and runtime steps of `scripts/windows/stage-runtime.py`. The manifest records the profile digest. Only committed source and the audited release binaries go in the public archives. A checkout without the private profile produces a regular ThinLTO build. Each release directory is for one build only. The package builder invalidates the previous receipt at the start. Run it to completion before staging the runtime. Both release modes check the receipt against the revision, QEMU programs, controller and compiler helper.

The regular package also needs a successful `--release-lto --no-debug` build at the current clean revision. Rebuild after switching revisions. The package controller has its own Cargo target because its embedded answers describe the stripped QEMU. Local deployments keep their own controller.

To switch back, run the release command without either PGO flag. Use `python3 -B scripts/windows/test-pgo.py` and the Windows xtask tests to check the validation rules.
