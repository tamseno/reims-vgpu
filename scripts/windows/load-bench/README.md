# Tahoe loading and scrolling tests

The default test starts a new App Store process, sends the same downward wheel stream on every run and checks visible motion in the VM window. The guest keeps its OS caches. This is a quick repeatable check of the first scroll after an app launch. For a cold-login check, run it once immediately after signing into a freshly booted guest and keep that label separate.

## Local entry point

On the original bench host, use the launcher one directory above this folder. From the Wave8 directory run

```powershell
.\Test-Load.ps1
.\Test-Load.ps1 -Test feed
.\Test-Load.ps1 -Test verify -Label before -Runs 3
.\Test-Load.ps1 -Test verify -Label after -Runs 3
.\Test-Load.ps1 -Test compare -Baseline before -Label after
```

Run the two labeled commands on the builds being compared. Prefer an A/B/B/A sequence for decisions that depend on host activity or background indexing. Use fresh labels per comparison and per boot condition. The comparison also accepts two output directory names. Inspect completion counts and the host activity difference first.

## Portable entry point

This is a Windows lab tool for a disposable bench account. The VM must be a running Windows WHPX instance of the portable runtime in the isolated bench-data tree. The wrapper checks its PID file, executable, command line, private QMP path, loopback SSH forward, normal process priority and all 32 logical CPUs. Run it from PowerShell 7.3 or later. Use a Python environment with the packages in `requirements.txt`. The tested host used 64-bit Python 3.14. The guest needs an x86-64 macOS 26 console login, a 3840 × 2160 mode at 2×, Finder, Command Line Tools Python and key-only SSH access on port 2223. The host key must already be trusted.

The launcher initializes SDL's client coordinates with one mouse-move message to the verified VM window. It also verifies guest wheel delivery. A missing input stream is reported separately and excluded from application latency summaries.

Leave the VM window visible and unminimized with the original aspect ratio. Leave the guest desktop clear, quit the App Store first and keep other windows closed during the sweep. The App Store test requires the large Discover window with the right-hand content area under the pointer, the usual scroll direction on this VM, and a populated store. A changed storefront, login dialog, offline page, input from another user or a resized window can invalidate a comparison.

```powershell
$bench = @{
    VmDirectory = $IsolatedVmDirectory
    RuntimeRoot = $PortableRuntime
    LabDirectory = $OutputDirectory
    Account = $GuestAccount
    KeyFile = $SshPrivateKeyPath
}
.\Measure-Load.ps1 @bench -Label before
.\Measure-Load.ps1 @bench -Label after
.\Measure-Load.ps1 @bench -Test compare -Baseline before -Label after
```

Only the extra offline tests require a one-time installation. Pass the path to the original `sccache-v0.23.0-x86_64-apple-darwin.tar.gz` from [Mozilla's release](https://github.com/mozilla/sccache/releases/tag/v0.23.0). Setup verifies the pinned SHA-256, builds guest tools serially, generates JPEGs, and calibrates icon fingerprints. Only this guarded temporary guest directory is eligible for cleanup. No guest account data, screenshots, downloaded artwork or private keys belong in the package. The probes record counters and timings, with images compared in memory. Running a real application can update that application's own caches.

```powershell
.\Measure-Load.ps1 @bench -Test setup -SccacheArchive $ArchivePath
.\Measure-Load.ps1 @bench -Test verify -Label test -Runs 3
.\Measure-Load.ps1 @bench -Test assets -Rounds 3
.\Measure-Load.ps1 @bench -Test clean
```

Setup is reusable across boots. Use clean and setup again after a guest probe, guest OS, icon theme or display scale change. The local launcher prepares a missing installation automatically for the offline tests. The default live test streams its small Python probe in memory, requires no guest build, and works after cleanup.

## Animation stress

After setup, run the following command from this directory with the same bench parameters used above.

```powershell
.\Measure-Load.ps1 @bench -Test screen -Label first
# Switch builds, then use a fresh label.
.\Measure-Load.ps1 @bench -Test screen -Label second
.\Measure-Load.ps1 @bench -Test screen-compare -Baseline first -Label second
.\Measure-Load.ps1 @bench -Test curve -Label before
```

The offline screen comparison keeps every sample for each label. Use one executable per
label with the same tracing settings and machine. It reports median changes per density
and separates graphics thread cycles per present from process cycles per present.
Negative cycle changes mean less CPU work. The check flags a background load estimate
above 6% or a range above 2.5 percentage points, a counter query above 6 ms, a change
in passes per present above 3%, or a spread above 8% within a label for FPS or graphics
cycles. These are prompts to inspect or repeat the measurement. A change in render pass
count can be intentional. The background estimate subtracts process CPU from host CPU
and can be slightly negative due to sampling. A screen cannot establish tail latency.
For a release comparison, record mirrored curves under separate labels.

The six segments use 74, 93, 128, 128, 93 and 74 moving cards. Each has a 750 ms warm-up followed by 2.1 s of measurement. The reverse pass reveals drift within the run. Keep the four-second pair for each density separate. Compare like densities in `curve.json` with the same binary, protocol, refresh rate and client size. Use a fresh label on the next build. Repeat if the two halves disagree.

To reproduce a burst of guest CPU work without rebooting, use the following command on a
quiet host with an otherwise idle guest.

```powershell
.\Measure-Load.ps1 @bench -Test contention -Label burst
```

This opt-in probe briefly loads up to 16 guest CPUs with independent compression jobs.
It measures the same 74-card scene between changes in guest load, including recovery.
The middle pair uses one worker per guest CPU up to the cap. The adjacent pair uses
one fewer. The outside pair has no active workers. The intervals run consecutively,
each with 400 ms of settling and 1.8 s of measurement. The guest never writes the data.
Compare the throughput of the background jobs as well as presentations per second.
Keep low-count intervals in the results as stalls. The short probe cannot measure
rare tail latency or substitute for first login, storage pressure, or application tests.

The guest can report 160 callbacks per second while the host presents just 53 distinct updates per second. Use presentation counts for throughput. Inspect the callbacks, passes per frame and host activity to spot a change in workload. Presentation counts alone cannot reveal unchanged pixels, so use the live scroll and image probes too.

Capture measures physical client pixels even on a scaled Windows desktop. The captured client can be smaller than the 3840 × 2160 guest framebuffer. The probe checks the capture bounds and rejects inconsistent dimensions. Discard visual comparisons recorded with the old DPI handling.

## Reading results

| Test | Work per run | What to examine |
| --- | --- | --- |
| `quick` or `store` | One App Store launch, 78 wheel notches at 15 per second from about one second after launch, then 1.15 s to settle | Time to window and first texture, first sustained movement, travel time, complete count and worst pause |
| `detail` | Same live sweep with an extra read-only process probe | CPU on a single persistent thread, process runnable time, switches, faults and reads. Uses its own comparison signature |
| `feed` | Local AppKit compositional layout with horizontal groups, five diffable snapshots, 394 generated images and 63 wheel notches at 25 per second | Read, ImageIO decoding, dispatch to the main queue, visible wait, overdue tiles and estimated unfilled area-time |
| `verify` | Live test followed by local feed | Decide whether a change improves the original symptom and the repeatable local workload |
| `assets` | Fresh and immediately repeated bundle identities, then normal and utility reads of fixed images | Per-slot pixel equality, actual read bytes and redraw work. `-Rounds` controls repetitions inside each run |
| `visual` | Four real Finder sweeps in A/B/B/A order with and without experimental preparation of only the test bundles | End-to-end time including preparation, reference identity and the uncertainty in the last visible arrival |
| `contention` | 74 moving cards at three guest CPU loads in one process | Presentation rate, worker throughput and recovery in `contention.json` |
| `screen` | A 4K check with the same live glass and 74, 82, 93 and 128 moving cards | 1.8 seconds per density after 350 ms of settling. Compare `screen.json` only with matching screen runs. Recheck promising changes with `curve` and application workloads. A screen run cannot establish tail latency or a cold launch gain. |
| `curve` | A mirrored 4K sequence with 74, 93 and 128 moving cards and live glass | QMP presentations per second, render passes, loaded guest ticks and host CPU over approximately 18 seconds. The guest screen must already be awake |
| `motion` | Four paired 4K animation sweeps at two scene densities | Presentation counters, guest ticks, read throughput and CPU time. Guest ticks alone cannot measure presented frames |
| `all` | All the above workloads | Broader regressions before a release |

For a fixed background request rate use `-Load equal`. The default `utility` mode applies continuous I/O pressure using 12 utility readers and a separate foreground stream. The `idle` mode removes this artificial load. These options affect the offline workload only. `-Pace daily` lengthens the local sweep. The same test can be repeated with `-Runs`. The local AppKit workload uses uncached guest reads and avoids network variance. It does not reproduce the full CPU cost of the App Store or cold boot.

Each timestamped directory contains a summary and raw timing records. For a live sweep open `Timeline.html` locally to inspect the first 2,400 points, input rates, process CPU time and file reads. The last partial counter interval is left blank because it includes settling time. The per-pause file reports only the counters between samples inside a pause. The first app counter sample is aligned approximately to the first wheel event. CPU is summed over threads and can exceed wall time. Receive bytes include all guest Ethernet traffic, including the SSH channel. File-read counters exclude cached reads and reads made by helper processes.

- The host block records QEMU's whole-process CPU time and cycle count. For the mirrored animation, compare `process_ms_per_frame` and `process_cycles_per_frame` at the same density, guest resolution, host client size and refresh rate. Windows charges CPU time in coarse ticks, so use repeated runs. Cycle counts do not measure energy. The per-thread breakdown includes only threads observed at both boundaries. A thread can accrue cycles without advancing its CPU time.
- `distance_2400_ms` starts at the first input and ends at 2,400 points of detected positive motion. Two of three strips must agree on the displacement. Image changes alone do not count. This is an estimate and can miss large jumps or low-texture rows.
- `travel_gap_max` includes the initial wait and pauses through that distance. `gap_max` uses visible change across the whole input span, which can include the end of the page. `motion_hz` counts detected movements per second. None of these is a physical display FPS measurement.
- `first_textured_ms` and tail texture checks are image heuristics. They cannot certify that every image has loaded. The local feed calculates `blank_area_pct` using tile positions, scroll offsets and assignment time. That fraction estimates unfilled visible area integrated over time.
- Partial routes remain in the reliability totals and whole-span metrics. The matched travel and local image metrics skip partial routes. A warning requires investigation. Do not discard slow results. A failed probe or a failed pixel check stops the run.
- The comparison reports medians, median absolute deviations (MAD) and change percentages. A short series can identify a regression but cannot establish statistical significance. `few` means fewer than three independent run records on one side. `spread` marks differences within twice the larger MAD. The individual sub-rounds of assets are summarized once per run.

The optional diagnostic samples the newly launched process every 100 ms and maps thread references to short local indices. It only labels the initial thread if observed as the sole thread at startup. The longest-lived threads are compared at matching sample boundaries. Their maximum CPU is a lower bound when threads come and go. Runnable time can include CPU execution. See [XNUʼs timer start](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/sched_prim.c#L818-L832) and [its stop](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/sched_prim.c#L3579-L3588).

Use `python -B tests.py` on the host to check scoring without a VM. The optional `native.py` measures icons and local reads on an already signed-in macOS 26 desktop with a native sccache executable. It does not claim a hardware Mac result.
