"""Build a self-contained local timeline from counters. No pixels or process identifiers."""

import json
import re
from pathlib import Path


def trace(path, name=None):
    d = json.loads((path / "store.json").read_text(encoding="utf8"))
    pauses = json.loads((path / "pauses.json").read_text(encoding="utf8"))
    summary = json.loads((path / "summary.json").read_text(encoding="utf8"))
    s = d["summary"]
    if s != summary["store"]:
        raise ValueError("summary and recording disagree")
    label = summary["label"]
    if not re.fullmatch("[A-Za-z0-9_-]{1,48}", label):
        raise ValueError("label")
    start = d["inputs"][0]
    duration = round(d["inputs"][-1] - start, 3)
    step = max(3, round(d["window_size"][0] / 540))
    scale = d["window_size"][1] / 1080 / step
    points = []
    distance = 0.0
    for stamp, record in zip(d["times"], d["frames"]):
        if start <= stamp <= d["inputs"][-1] and record[1] > 0:
            distance += record[1] / scale
            points.append([round(stamp - start, 2), round(distance, 2)])
    if abs(distance - s["visible_distance"]) > 0.06:
        raise RuntimeError("inconsistent distance")
    samples = d["samples"]
    bins = []

    def t(sample):
        return round((sample["at"] - samples[0]["at"]) * 1000, 2)

    for a, b in zip(samples, samples[1:]):
        first = t(a)
        last = t(b)
        # The final observation includes settling after input. The chart only
        # shows intervals measured in full, without apportioning this sample.
        if last > duration:
            break
        if last <= first:
            raise ValueError("counter interval")
        travel = sum(
            rec[1] / scale
            for k, rec in zip(d["times"], d["frames"])
            if first <= k - start < last and rec[1] > 0
        )
        cpu = round((sum(b["stats"][:2]) - sum(a["stats"][:2])) / 1e6, 2)
        nic = b["nic"][0] - a["nic"][0] if a["nic"] and b["nic"] else None
        bins.append(
            [
                first,
                last,
                round(travel, 2),
                b["events"] - a["events"],
                cpu,
                b["stats"][3] - a["stats"][3],
                nic,
            ]
        )
    if not bins:
        raise RuntimeError("no full samples")
    pause = None
    overlap = None
    if pauses:
        p = pauses[0]
        pause = [round(p[k] - start, 2) for k in ["start_ms", "end_ms"]]
        if "app_cpu_ms" in p:
            overlap = [
                p[k]
                for k in ("covered_ms", "guest_events", "app_read_bytes", "app_cpu_ms")
            ]
    return dict(
        name=name or label + " · " + path.name,
        tiers=s["configuration"]["periods_ms"],
        refresh=s["configuration"]["refresh"],
        wheel=s["requested"],
        host=s["host_pct"],
        valid=s["route_ok"],
        travel=s["distance_2400_ms"],
        shell=s["shell"],
        texture=s["first_textured_ms"],
        sustain=s["sustained_motion_ms"],
        wall=s["seconds"],
        bytes=s["process_reads"],
        distance=s["visible_distance"],
        duration=duration,
        points=points,
        bins=bins,
        pause=pause,
        overlap=overlap,
    )


def save(rows, destination):
    if not rows:
        raise ValueError("no input")
    template = Path(__file__).with_suffix(".html").read_text(encoding="utf8")
    if template.count("__RECORDS__") != 1:
        raise RuntimeError("missing timeline template")
    values = json.dumps(
        rows, ensure_ascii=True, separators=(",", ":"), allow_nan=False
    ).replace("<", "\\u003c")
    data = template.replace("__RECORDS__", values)
    destination.write_bytes(data.encode())
