"""Count real presentation events during a short, mirrored animation sequence."""

import argparse
import hashlib
import json
import math
import os
import subprocess
import time
from pathlib import Path
from statistics import median

from animation import sequence, timing_ok, fingerprint

import psutil
import win32gui

import stage
from analyze import valid_label
from grab import guard
from link import delta, ssh, summarize
from metrics import QMP

LEVELS = (74, 93, 128, 128, 93, 74)
DURATION_MS = 2100
SETTLE_MS = 750


def read_line(task):
    raw = task.stdout.readline()
    if not raw:
        raise RuntimeError("Expected an active guest desktop and a ready motion probe")
    return json.loads(raw)


def sample(q):
    start = time.perf_counter_ns()
    counters = q.stats()
    end = time.perf_counter_ns()
    return (start + end) // 2, counters, end - start


def measure(task, index, level, refresh, timing, *, allow_short=False):
    # Cover lazy thread creation and move connection setup and the initial
    # counter-log scan into the settling interval before the first timed sample.
    time.sleep(timing.settle_ms / 2000)
    q = QMP()
    try:
        q.stats()
        mark = read_line(task)
        if (mark.get("type"), mark.get("index"), mark.get("level")) != (
            "start",
            index,
            level,
        ):
            raise RuntimeError("Unexpected scene")
        rect = win32gui.GetClientRect(guard())
        start, first, call1 = sample(q)
        a = q.load()
        frame = read_line(task)
        end, last, call2 = sample(q)
        b = q.load()
        if rect != win32gui.GetClientRect(guard()):
            raise RuntimeError("Client resized")
        if (frame.get("type"), frame.get("index"), frame.get("level")) != (
            "sample",
            index,
            level,
        ):
            raise RuntimeError("Wrong scene")
        if not frame["visible"] or (frame["width"], frame["height"]) != (3840, 2160):
            raise RuntimeError("A visible 4K scene is required")
        counts = delta(first, last)
        names = ("rt-presents", "rt-passes", "rt-managed-copy-bytes")
        if any(k not in first or k not in last or counts.get(k, 0) <= 0 for k in names):
            raise RuntimeError("Incomplete presentation or rendering counts")
        host = summarize(a, b, q, counts)
    finally:
        q.close()
    elapsed = (end - start) * 1e-9
    guest = (frame["end"] - frame["start"]) * 1e-9
    ticks = frame["ticks"] + [frame["end"]]
    dt = sorted((b - a) * 1e-6 for a, b in zip(ticks, ticks[1:]))
    if (
        not dt
        or ticks[0] != frame["start"]
        or dt[0] <= 0
        or not timing_ok(timing, elapsed, guest)
    ):
        raise RuntimeError(
            f"Incomplete timing (host {elapsed:.4f}s, guest {guest:.4f}s, "
            f"probes {call1 / 1e6:.2f} and {call2 / 1e6:.2f}ms)"
        )
    n = counts["rt-presents"]
    # Contention deliberately drives some guests below 40 presentations. A
    # low count there is a stall to preserve. The content checks above still
    # require positive counts, and the ordinary screen keeps its original gate.
    if (
        (n < 40 and not allow_short)
        or n / elapsed > refresh * 1.04
        or counts["rt-passes"] / n < 3 * level
    ):
        raise RuntimeError(
            "Unexpected frame count or content. Check guest display power and visibility"
        )
    group = host["threads"]
    measured = (
        sum(group.values()) / n
        if any(k.startswith("graphics-lane") for k in group)
        else None
    )
    return dict(
        level=level,
        width=frame["width"],
        height=frame["height"],
        refresh=refresh,
        client=rect[2:],
        glass=frame["glass"],
        start_ns=start,
        end_ns=end,
        query_us=max(call1, call2) * 0.001,
        presents=n,
        presented_hz=n / elapsed,
        passes_per_frame=counts["rt-passes"] / n,
        managed_kib_per_frame=counts["rt-managed-copy-bytes"] / 1024 / n,
        thread_ms_per_frame=measured,
        process_ms_per_frame=host["process_cpu_ms"] / n,
        process_cycles_per_frame=host["process_cycles"] / n,
        callback_hz=len(dt) / guest,
        callback_p99_ms=dt[math.ceil(len(dt) * 0.99) - 1],
        host_busy_pct=host["host_pct"],
        guest_work_us=frame["work_us"],
        host=host,
    )


def main(screen=False):
    timing = sequence(screen, LEVELS, DURATION_MS, SETTLE_MS)
    stage.ready()
    label = os.environ["W8LABEL"]
    if not valid_label(label):
        raise ValueError("label")
    output = Path(os.environ["W8RESULTS"])
    output.mkdir(exist_ok=False)
    print("Results:", output, flush=True)
    q = QMP()
    try:
        with Path(q.proc.exe()).open("rb") as f:
            binary = hashlib.file_digest(f, "sha256").hexdigest()
    finally:
        q.close()
    args = " ".join(map(str, (timing.duration_ms, timing.settle_ms, 0, *timing.levels)))
    command = (
        'python3 -B -c "import visionguest as v,sys;sys.exit(bool(v.windows()))"; '
        "test -x Orbit;test ! -L Orbit;exec /usr/bin/caffeinate -d ./Orbit " + args
    )
    rows = []
    begin = time.perf_counter()
    guard()
    with subprocess.Popen(
        ssh(command),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as task:
        setup = read_line(task)
        refresh = setup["refresh"]
        if setup["type"] != "ready" or not 60 <= refresh <= 241:
            raise RuntimeError("Unexpected display mode")
        print(
            "cards | presents/s | passes/frame | guest callbacks/s | host busy %",
            flush=True,
        )
        for i, level in enumerate(timing.levels):
            row = measure(task, i, level, refresh, timing)
            if rows and row["client"] != rows[0]["client"]:
                raise RuntimeError("Inconsistent VM window dimensions")
            rows.append(row)
            print(
                level,
                *[
                    round(row[k], 2)
                    for k in (
                        "presented_hz",
                        "passes_per_frame",
                        "callback_hz",
                        "host_busy_pct",
                    )
                ],
                sep=" | ",
                flush=True,
            )
        if task.wait(timeout=8):
            raise RuntimeError("Motion probe exited unsuccessfully")
    elapsed = time.perf_counter() - begin
    protocol = hashlib.sha256()
    for name in ("curve.py", "animation.py", "metrics.py", "link.py", "grab.py", "Orbit.mm"):
        protocol.update((Path(__file__).parent / name).read_bytes())
    rates = {
        level: round(median(x["presented_hz"] for x in rows if x["level"] == level), 2)
        for level in sorted(set(timing.levels))
    }
    result = dict(
        label=label,
        seconds=elapsed,
        protocol=fingerprint(protocol, timing),
        test="screen" if screen else "curve",
        timing=timing._asdict(),
        binary=binary,
        scenes=rows,
        rates=rates,
    )
    if screen:
        result["logical_cpus"] = psutil.cpu_count()
    filename = "screen.json" if screen else "curve.json"
    (output / filename).write_text(
        json.dumps(result, indent=2) + "\n", encoding="utf-8"
    )
    print("Screen" if screen else "Mirrored medians", rates, "time", round(elapsed, 1), "s")
    if screen:
        for row in rows:
            print(
                row["level"],
                "cards, million cycles/present",
                round(row["process_cycles_per_frame"] / 1e6, 2),
                "QMP probe up to",
                round(row["query_us"]),
                "us",
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screen", action="store_true", help="Four short diagnostic loads")
    main(screen=parser.parse_args().screen)
