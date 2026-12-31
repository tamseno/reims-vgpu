"""Repeat a short CPU saturation and recovery sweep on the guarded guest."""

import hashlib
import json
import math
import os
import subprocess
import time
from pathlib import Path
from statistics import median

from analyze import valid_label
from animation import Timing, fingerprint
from contentionguest import loads


ROOT = Path(__file__).resolve().parent
TIMING = Timing((74,) * 6, 1800, 400)


def work_sample(work, expected):
    n = work["workers"]
    elapsed = work["elapsed_ns"] / 1e9
    blocks = work["blocks"]
    if (
        n != expected
        or not 1.74 <= elapsed <= 1.96
        or not 0 <= work["cpu_ns"] <= 1.05 * max(1, n) * work["elapsed_ns"]
        or (n and blocks < n)
        or (not n and blocks != 0)
    ):
        raise ValueError("Incomplete background workload")
    return dict(
        workers=n,
        blocks_per_second=blocks / elapsed,
        worker_cpu_seconds=work["cpu_ns"] / 1e9,
        worker_elapsed=elapsed,
    )


def reduced(rows, profile):
    if len(rows) != len(profile) or [r["workers"] for r in rows] != profile:
        raise ValueError("Mismatched workload levels")
    summary = []
    for n in sorted(set(profile)):
        group = [row for row in rows if row["workers"] == n]
        rate = [r["presented_hz"] for r in group]
        if any(not math.isfinite(x) or x <= 0 for x in rate):
            raise ValueError("Missing presentation rate")
        summary.append(
            dict(
                workers=n,
                hz=median(rate),
                lowest_hz=min(rate),
                highest_hz=max(rate),
                blocks_per_second=median(r["blocks_per_second"] for r in group),
                short_samples=sum(r["presents"] < 40 for r in group),
            )
        )
    return summary


def main():
    import stage
    from curve import measure, read_line
    from grab import guard
    from link import ssh
    from metrics import QMP

    label = os.environ["W8LABEL"]
    if not valid_label(label):
        raise ValueError("label")
    stage.ready()
    guard()
    out = Path(os.environ["W8RESULTS"])
    out.mkdir(exist_ok=False)
    q = QMP()
    try:
        with Path(q.proc.exe()).open("rb") as f:
            binary = hashlib.file_digest(f, "sha256").hexdigest()
    finally:
        q.close()
    protocol = hashlib.sha256()
    for name in (
        "contention.py",
        "contentionguest.py",
        "curve.py",
        "animation.py",
        "link.py",
        "metrics.py",
        "grab.py",
        "Orbit.mm",
    ):
        protocol.update((ROOT / name).read_bytes())
    rows = []
    print("Results", out, flush=True)
    start = time.perf_counter()
    with subprocess.Popen(
        ssh("exec /usr/bin/python3 -u -B -"),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as task:
        task.stdin.write((ROOT / "contentionguest.py").read_bytes())
        task.stdin.close()
        setup = read_line(task)
        profile = loads(setup["cpus"])
        if (
            setup["type"] != "ready"
            or setup["loads"] != profile
            or not 60 <= setup["refresh"] <= 241
        ):
            raise RuntimeError("Unexpected guest configuration")
        print("workers | presents/s | blocks/s | passes/present | host busy %")
        for i, n in enumerate(profile):
            row = measure(
                task, i, TIMING.levels[i], setup["refresh"], TIMING, allow_short=True
            )
            row.update(work_sample(read_line(task), n))
            if rows and row["client"] != rows[0]["client"]:
                raise RuntimeError("VM window size changed")
            rows.append(row)
            print(
                n,
                round(row["presented_hz"], 2),
                round(row["blocks_per_second"]),
                round(row["passes_per_frame"], 1),
                row["host_busy_pct"],
                sep=" | ",
                flush=True,
            )
        if task.wait(timeout=8):
            raise RuntimeError("Guest probe failed")
    result = dict(
        label=label,
        test="contention",
        seconds=time.perf_counter() - start,
        protocol=fingerprint(protocol, TIMING),
        timing=TIMING._asdict(),
        binary=binary,
        guest_cpus=setup["cpus"],
        scenes=rows,
        summary=reduced(rows, profile),
    )
    with (out / "contention.json").open("x", encoding="utf-8") as f:
        json.dump(result, f, indent=2, allow_nan=False)
        f.write("\n")
    print("Elapsed seconds", round(result["seconds"], 2))
    if any(s["short_samples"] for s in result["summary"]):
        print("Fewer than 40 frames in at least one interval. Keep this as a stall.")


if __name__ == "__main__":
    main()
