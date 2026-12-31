"""Review matched short animation runs offline. No runtime dependencies."""
import argparse
import json
import math
import re
from pathlib import Path
from statistics import median

from analyze import valid_label
from animation import sequence


def metrics(scene, cpus):
    h = scene["host"]
    counts = h["counts"]
    n = counts["rt-presents"]
    duration = (scene["end_ns"] - scene["start_ns"]) / 1e9
    if (
        n < 40
        or n != scene["presents"]
        or counts["rt-passes"] < 3 * scene["level"] * n
        or counts["rt-managed-copy-bytes"] <= 0
        or scene["glass"] < 1
        or not 1.74 <= duration <= 1.96
        or abs(duration * 1000 - h["interval"]) > 55
        or not 0 < n / duration <= scene["refresh"] * 1.04
    ):
        raise ValueError("Incomplete scene")
    if not all(
        any(k.startswith(name) and v > 0 for k, v in h["cycles"].items())
        for name in ("graphics-lane", "m2v-submit", ("m2v-complete", "m2v-standby"))
    ):
        raise ValueError("Missing graphics thread measurements")
    gfx = sum(v for k, v in h["cycles"].items() if k.startswith(("graphics-", "m2v-")))
    other = h["host_pct"] - 100 * h["process_cpu_ms"] / (cpus * h["interval"])
    row = {
        "fps": n / duration,
        "passes": counts["rt-passes"] / n,
        "gfx": gfx / n / 1e6,
        "total": h["process_cycles"] / n / 1e6,
        "background": other,
        "qmp": scene["query_us"] / 1000,
    }
    if (
        not all(math.isfinite(x) for x in row.values())
        or not 0 < gfx <= h["process_cycles"]
        or not 0 <= h["host_pct"] <= 100
        or h["process_cpu_ms"] < 0
        or not 0 < row["qmp"] < duration * 1000
    ):
        raise ValueError("Incomplete CPU or probe measurements")
    return row


def inspect_run(run):
    timing = sequence(True, (), 0, 0)
    if (
        run["test"] != "screen"
        or not re.fullmatch("[a-f0-9]{64}", run["binary"])
        or not re.fullmatch("[a-f0-9]{16}", run["protocol"])
        or run["timing"] != dict(timing._asdict(), levels=list(timing.levels))
        or tuple(s["level"] for s in run["scenes"]) != timing.levels
    ):
        raise ValueError("Use complete screen runs from the same protocol")
    cpus = run.get("logical_cpus")
    if type(cpus) is not int or cpus < 1:
        raise ValueError("Run screen again to record the host CPU count")
    modes = {
        (s["width"], s["height"], s["refresh"], tuple(s["client"]))
        for s in run["scenes"]
    }
    if len(modes) != 1:
        raise ValueError("Display changed")
    mode = modes.pop()
    if mode[:2] != (3840, 2160) or not 60 <= mode[2] <= 241:
        raise ValueError("Unexpected display")
    key = (run["protocol"], cpus, mode, tuple(s["glass"] for s in run["scenes"]))
    return key, {s["level"]: metrics(s, cpus) for s in run["scenes"]}


def compare(left, right):
    if not left or not right:
        raise ValueError("Both labels must have measurements")
    samples = []
    keys = set()
    for runs in (left, right):
        if len({run["binary"] for run in runs}) != 1:
            raise ValueError("A label covers multiple executables")
        group = []
        for run in runs:
            key, rows = inspect_run(run)
            keys.add(key)
            group.append(rows)
        samples.append(group)
    if len(keys) != 1:
        raise ValueError("Different display, host CPU count, workload or protocol")
    report = []
    for level in samples[0][0]:
        groups = [[r[level] for r in group] for group in samples]
        rows = groups[0] + groups[1]
        out = [s["background"] for s in rows]
        flags = []
        # These are triage heuristics. Retain every measurement under both labels.
        if max(out) > 6 or min(out) < -2 or max(out) - min(out) > 2.5:
            flags.append("load")
        if max(s["qmp"] for s in rows) > 6:
            flags.append("probe")
        if max(s["passes"] for s in rows) > 1.03 * min(s["passes"] for s in rows):
            flags.append("work")
        for group in groups:
            if any(
                max(r[k] for r in group) > 1.08 * min(r[k] for r in group)
                for k in ("fps", "gfx")
            ):
                flags.append("spread")
                break
        centers = [
            {k: median(x[k] for x in group) for k in rows[0]} for group in groups
        ]
        delta = {
            k: round(100 * (centers[1][k] / centers[0][k] - 1), 2)
            for k in ("fps", "passes", "gfx", "total")
        }
        report.append(
            dict(
                level=level,
                before=centers[0],
                after=centers[1],
                change_pct=delta,
                repeat=flags,
            )
        )
    return report


def review(root, before, after):
    if before == after or not all(map(valid_label, (before, after))):
        raise ValueError("Pass two distinct labels")
    groups = {before: [], after: []}
    for path in sorted(root.glob("*/screen.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        if data["label"] in groups:
            groups[data["label"]].append(data)
    rows = compare(groups[before], groups[after])
    for name, runs in groups.items():
        print(name, runs[0]["binary"][:12], "runs", len(runs))
    print("cards | FPS A -> B | FPS % | gfx cycles/frame % | process % | passes % | checks")
    for row in rows:
        d = row["change_pct"]
        print(
            row["level"],
            f"{row['before']['fps']:.2f} -> {row['after']['fps']:.2f}",
            *(f"{d[k]:+.2f}" for k in ("fps", "gfx", "total", "passes")),
            ",".join(row["repeat"]) or "ok",
            sep=" | ",
        )
    if any(row["repeat"] for row in rows):
        print("Recheck flagged densities before drawing conclusions.")
    print("Screen only. Use mirrored runs and real applications for confirmation.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("before")
    parser.add_argument("after")
    args = parser.parse_args()
    review(args.root, args.before, args.after)
