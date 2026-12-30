"""Identify long gaps in the moving content while input is still being sent."""

import json
import sys
from pathlib import Path


def intervals(d):
    inputs = d["inputs"]
    points = [inputs[0]]
    step = round(d["window_size"][0] / 540)
    scale = d["window_size"][1] / 1080 / max(3, step)
    distance = 0
    for t, r in zip(d["times"], d["frames"]):
        if inputs[0] <= t <= inputs[-1] and r[1] > 0:
            distance += r[1] / scale
            points.append(t)
            if distance >= 2400:
                break
    if distance < 2400:
        points.append(inputs[-1])
    return [(a, b) for a, b in zip(points, points[1:]) if b - a >= 100]


def breakdown(d):
    events = d["samples"]

    def clock(r):
        # The first sample is queried just before the first wheel notch.
        return (r["at"] - events[0]["at"]) * 1000 + d["inputs"][0]

    if not d.get("summary", {}).get(
        "input_ok", d.get("summary", {}).get("events", 1) > 0
    ):
        return []
    answer = []
    for start, end in intervals(d):
        inside = [row for row in events if start <= clock(row) <= end]
        span = clock(inside[-1]) - clock(inside[0]) if inside else 0.0
        frames = [r for t, r in zip(d["times"], d["frames"]) if start < t < end]
        meta = dict(
            start_ms=round(start, 2),
            end_ms=round(end, 2),
            pause_ms=round(end - start, 1),
            covered_ms=round(span, 2),
            capture_events=len(frames),
            visual_updates=sum(r[0] > 0.75 for r in frames),
        )
        if span > 50:
            a, b = inside[0], inside[-1]
            user, system, _, reads, *_ = list(
                x - y for x, y in zip(b["stats"], a["stats"])
            )
            net = (
                round((b["nic"][0] - a["nic"][0]) / 1024, 1)
                if a["nic"] and b["nic"]
                else None
            )
            meta.update(
                app_cpu_ms=round((user + system) * 1e-6, 1),
                app_read_bytes=reads,
                nic_rx_kib=net,
                guest_events=b["events"] - a["events"],
            )
        answer.append(meta)
    return sorted(answer, key=lambda r: r["pause_ms"], reverse=True)


def main(root):
    path = root / "store.json"
    d = json.loads(path.read_text(encoding="utf8"))
    details = breakdown(d)
    with (root / "pauses.json").open("x", encoding="utf8") as stream:
        json.dump(details, stream, indent=2)
    from timeline import save, trace

    if d["summary"].get("events"):
        save([trace(root)], root / "Timeline.html")
    if details and "app_cpu_ms" in details[0]:
        x = details[0]
        print(
            f"Longest pause {x['start_ms']:.0f}-{x['end_ms']:.0f} ms  |  overlapping samples {x['covered_ms']:.0f} ms  |  events {x['guest_events']}  |  app CPU {x['app_cpu_ms']} ms  |  app disk read {x['app_read_bytes']} B  |  guest RX {x['nic_rx_kib']} KiB"
        )


if __name__ == "__main__":
    main(Path(sys.argv[1]))
