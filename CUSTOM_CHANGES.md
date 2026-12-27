# Custom Changes (`tamseno/reims-vgpu` — `v0.2-beta`)

This repository is a community performance, Windows usability, and universal compatibility fork of [`steelbrain/reims-vgpu`](https://github.com/steelbrain/reims-vgpu) (rebased onto upstream `master` commit `4a48e08e1`), licensed under the same dual license as upstream: **`GPL-2.0-or-later OR LGPL-3.0-or-later`**. All upstream design credit and copyright belong to the `reims-vgpu` authors (`steelbrain` and contributors).

This fork pins its matching rebased translator/runtime fork [`tamseno/metal2vulkan`](https://github.com/tamseno/metal2vulkan) (`v0.2-beta`) in `Cargo.toml`.

---

## Summary of Changes

### 1. Swapchain Pacing, Display Sync & Windows Scheduling
- **`VK_KHR_present_mode_fifo_latest_ready` + typed `VK_KHR_present_wait`**: Enables `FIFO_LATEST_READY` with fixed 2-in-flight `MailboxPace` (`made - 1`) and `PresentPacingStats` telemetry for tear-free, low-latency, sub-millisecond `vkQueuePresentKHR` pacing under Windows DWM / Direct Flip / G-SYNC.
- **DWM VBlank alignment**: Aligns virtual display refresh phase to Windows `DwmGetCompositionTimingInfo` with strict `30–400 Hz` validation (cleanly handling RDP/headless/mixed-Hz multi-monitor setups) and immediate phase re-lock after idle wake or refresh-rate changes.
- **Process & thread EcoQoS opt-out (without priority inflation)**: Opts the QEMU process out of Windows 11 timer-resolution throttling and execution-speed EcoQoS throttling (`ProcessPowerThrottling`), and opts wake/graphics/render threads out of EcoQoS while keeping normal scheduling priorities (avoiding MMCSS 20% `SystemResponsiveness` throttling and WHPX vCPU starvation). Pure `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timers with automatic pre-1803 Windows 10 fallback and zero busy-spin (`VBLANK_SPIN_TAIL_NS = 0`).
- **Interactive VRR keep-alive**: Strictly opt-in (`REIMS_VGPU_VRR_KEEPALIVE=1`, default **OFF**) with focus gating, live refresh-rate tracking, and zero collision with active guest frames.

### 2. Native Win32 Hardware Cursor, DWM Smooth Scroll & Input Coalescing
- **Native static Win32 `HCURSOR`**: Uses `CreateIconIndirect` hardware cursor planes (bypassing SDL3 animated cursor overhead) with DPI-aware `32x32` / `64x64` clamping, proportional hotspot scaling, clean `CursorStep::Leave` reset, and automatic SDL fallback on failure or disable.
- **DWM-paced smooth discrete wheel scrolling**: Smoothly interpolates discrete mouse wheel notches at native monitor refresh (with mixed-Hz / headless 60 Hz fallback and zero skipped-frame tail stutter).
- **Hover-only pointer coalescing (`patches/qemu.patch` + `sdl/shell.rs`)**: Coalesces consecutive unread hover moves (`buttons == 0`) while preserving every intermediate point during button drags (`buttons != 0`), plus high-resolution `_WIN32` waitable-timer polling in `vendor/qemu/util/qemu-timer.c` with Windows 10 pre-1803 fallback.

### 3. Graphics Runtime, Pool & Host-Memory Scaling
- **Conservative cross-host scaling**: Scales `CompilePool` threads (`<= 12`, dynamically capped on 8 GB / 16 GB RAM hosts), `Libraries` released budget (`32 / 64 / 128 MiB`), `pool.rs` guest headroom (`64–128 MiB`), `pool/takes.rs` inline `POOL_TAKE` fast path + `zero_hands` scaling, `worker.rs` pool threads, `surface_cache.rs` spare budgets, and cross-platform multi-size `images_ahead` pre-warming.
- **Windows host-memory write-watch probe (`platform/rt.rs`)**: Probes once at startup whether `VK_EXT_external_memory_host` writes trigger Windows write-watch tracking, falling back conservatively to `imports_write_pages = true` on headless/unsupported systems.
- **Safe upstream defaults retained**: Full upstream `BLOCK_RELEASE` context GPU drain, upstream `SurfaceViews` cache bounds (`KEPT_IMPORTS = 96`, `CACHED_IDLE_FOR = 10s`, `CACHED_BYTES = 1 GiB`), and upstream `submit.rs` queue depth (`IN_FLIGHT = 3`).

### 4. Windows Networking, OpenCore Continuity & Universal USB Bluetooth Bridge
- **Windows Native Wi-Fi (`station/native_wifi`)**: Primary temporary-profile connections with safe `WlanSetProfile(..., bOverwrite = 0)` fallback for WPA2/WPA3 transition mode, serialized `WlanDeleteProfile` cleanup through the `Acts` thread across all abort paths, and accurate `JoinFailure::Key` reporting on pure WPA2 networks.
- **Non-blocking Windows Bluetooth TCP connect (`bluetooth/device.rs`)**: Releases the device mutex across loopback `TcpStream::connect_timeout` (`50 ms`) so offline bridge restarts never stall the QEMU BQL/main loop.
- **OpenCore built-in network property (`crates/reims-ctl/src/opencore.rs`)**: Idempotently ensures `PciRoot(0x0)/Pci(0x3,0x0)` carries `built-in = <01>` and `device_type = ethernet` for Apple services / iCloud compatibility.
- **Universal Windows USB Bluetooth HCI Bridge (`tools/reims-win-bt-bridge/`)**: Standalone Windows helper supporting `--auto` discovery across standard USB Bluetooth adapters (Intel, Realtek, Broadcom, MediaTek, Qualcomm/Atheros, CSR, Apple, or any `0xE0/0x01/0x01` HCI device), manual `--vid`/`--pid` override, vendor-scoped MediaTek SCO quirks, and dynamic `USB\VID_2B23&PID_CAFE*` UsbDk wedge detection.
- **Portable Windows helper scripts (`scripts/windows/`)**: Path-independent `start-vm.cmd`, `stop-vm.cmd`, `recover-bluetooth.cmd`, and `build-incremental.sh` (auto-detects repo root, Cargo/Rustup, sibling `metal2vulkan`, and applies `patches/qemu.patch` cleanly).

### 5. Fast Push/PR CI & Nightly Full Sweep
- **`.github/workflows/ci.yml`** (3–5 min warm target): `cancel-in-progress: true`, `CARGO_PROFILE_TEST_OPT_LEVEL=1`, `CARGO_PROFILE_TEST_DEBUG=0`, parallel `linux-clippy` (`sdl-no-link`), `linux-tests` (2 `nextest` shards), `linux-ctl-tests`, `windows-clippy-tests`, and `windows-bt-bridge`.
- **`.github/workflows/ci-full.yml`**: Scheduled nightly, on `v*` tags, and via `workflow_dispatch` for full `--all-features` clippy, cross-platform `rustdoc -D warnings`, clean `vendor/qemu` patch verification, and full unsharded test suites.

---

## Runtime Environment Switches

All toggles are cached once via `OnceLock` with zero hot-path overhead:

| Environment Variable | Default | Effect |
|---|---|---|
| `REIMS_VGPU_NATIVE_CURSOR` | `1` (ON) | Set `0`/`false`/`off`/`no` to disable Win32 native static `HCURSOR` and use SDL cursors. |
| `REIMS_VGPU_SMOOTH_SCROLL` | `1` (ON) | Set `0`/`false`/`off`/`no` to disable DWM smooth wheel scrolling and forward raw wheel ticks. |
| `REIMS_VGPU_FIFO_LATEST_READY` | `1` (ON) | Set `0`/`false`/`off`/`no` to skip `VK_KHR_present_mode_fifo_latest_ready` and fall back to classic `FIFO`/`MAILBOX`. |
| `REIMS_VGPU_VRR_KEEPALIVE` | `0` (OFF) | Opt-in: set `1`/`true`/`on` to enable interactive VRR keep-alive draws on Windows. |
| `METAL2VULKAN_DISABLE_EDS3` | `0` (OFF) | Set `1`/`true`/`on`/`yes` to disable `VK_EXT_extended_dynamic_state3` dynamic color blend. |
| `METAL2VULKAN_DISABLE_GPL_POOL` | `0` (OFF) | Set `1`/`true`/`on`/`yes` to disable device-wide 2-part GPL pipeline pooling. |
| `METAL2VULKAN_DISABLE_SPIRV_SIMPLIFY` | `0` (OFF) | Set `1`/`true`/`on`/`yes` to skip SPIR-V optimization passes (isolated cache key). |

---

## Building on Windows (MSYS2 CLANG64)

1. Apply `patches/qemu.patch` to `vendor/qemu` (or let `scripts/windows/build-incremental.sh` apply it automatically):
   ```bash
   git -C vendor/qemu apply --check ../../patches/qemu.patch
   git -C vendor/qemu apply ../../patches/qemu.patch
   ```
2. Run the incremental build script inside MSYS2 CLANG64:
   ```bash
   bash scripts/windows/build-incremental.sh --deploy --portable /path/to/portable/bundle
   ```
3. Launch or recover Bluetooth using the portable scripts under `scripts/windows/`:
   - `scripts\windows\start-vm.cmd <vm-name>`
   - `scripts\windows\stop-vm.cmd <vm-name>`
   - `scripts\windows\recover-bluetooth.cmd` (Administrator, if UsbDk leaves a stale `VID_2B23&PID_CAFE*` PDO)

---

## Hardware & OS Compatibility Matrix (`v0.2-beta`)

| Target | Status | Notes |
|---|---|---|
| **Windows 11 x64 + NVIDIA RTX 5080 (4K 144/160 Hz G-SYNC)** | **Verified on live hardware** | Full build, live macOS Tahoe boot, sub-ms `vkQueuePresentKHR` (`0.6–0.8 ms`, `0 >=4ms`), 4K visual QA clean. |
| **Linux x86_64** | **CI clippy & unit-test verified** | Verified on `ubuntu-latest` CI across workspace crates and `reims-ctl`. |
| **Windows 10 / Multi-DPI / Mixed-Hz / AMD / Intel GPUs** | **Unit-tested fallbacks (`v0.2-beta`)** | Pre-1803 timer fallback, 32/64 px DPI cursor clamping, mixed-Hz DWM validation, and universal `--auto` USB BT discovery implemented & unit-tested; community hardware reports welcome. |
| **macOS hosts** | **Source-compatible** | All Windows-specific paths cleanly gated behind `#[cfg(windows)]`. |
