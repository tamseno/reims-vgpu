"""Verify an actual first App Store scroll on the isolated Windows-hosted guest."""

import json
import shlex
import time
from pathlib import Path

from feed import (
    QMP,
    Channel,
    Grab,
    aim,
    clock,
    delta,
    frames,
    guard,
    outfile,
    pos,
    summarize,
    sync,
    wheel,
    win32gui,
)


def score_content(d):
    sequence = d["content"]
    shell = d["shell_ms"]
    shell_end = next(
        (t for t, flat, color, edge in sequence if color < 1 and edge < 3), shell + 190
    )
    valid = [a for a in sequence if a[0] >= shell_end]
    onset = next((a[0] for a in valid if a[3] >= 7), None)
    rich = next((a[0] for a in valid if a[2] > 3 and a[3] > 10), None)
    stop = d["inputs"][-1]
    after = [a for a in valid if a[0] >= stop]
    changes = [t for t, r in zip(d["times"], d["frames"]) if t >= stop and r[0] > 0.75]
    filled = next(
        (
            a[0]
            for i, a in enumerate(after)
            if a[1] < 4
            and a[2] > 3
            and a[3] >= 10
            and all(t[1] < 4 and t[2] > 3 and t[3] >= 10 for t in after[i:])
        ),
        None,
    )
    return dict(
        first_layout_ms=onset,
        first_textured_ms=rich,
        max_flat_color_pct=max((s[1] for s in valid), default=0),
        tail_observed_ms=round(d["times"][-1] - stop, 1) if d["times"] else 0,
        tail_last_change_ms=round(changes[-1] - stop, 1) if changes else None,
        tail_textured_ms=round(filled - stop, 1) if filled else None,
        tail_unresolved=not filled or not after or after[-1][1] >= 4,
    )


def run(tag, rate=15, notches=None):
    path = outfile(tag)
    count = notches or (78 if rate <= 15 else 90)
    t0 = clock()
    h = guard()
    width, height = win32gui.GetClientRect(h)[2:]
    q = QMP()
    try:
        loader = 'import json,sys;exec(compile(json.loads(sys.stdin.readline()),"storeguest.py","exec"))'
        with Channel(
            "exec /usr/bin/python3 -I -B -u -c " + shlex.quote(loader), lab=False
        ) as guest:
            guest.send(
                Path(__file__).with_name("storeguest.py").read_text(encoding="utf-8")
            )
            info = guest.read()
            if info["logical"] != [1920, 1080]:
                raise RuntimeError("guest mode")
            offset, err = sync(guest)
            step = max(3, round(width / 540))
            go = None
            try:
                with Grab(4, step) as cap:
                    ctr = q.stats()
                    a = q.load()
                    go = guest.ask("start")
                    start = go["t0"] + offset
                    shell = (go["shell"] - go["t0"]) * 1000
                    if not guest.ask("front")[0]:
                        raise RuntimeError("App Store lost focus")
                    aim(h, cap.size)
                    pos(q)
                    deadline = max(start + 1.0, clock() + 0.2)
                    time.sleep(max(0, deadline - clock() - 0.05))
                    view = guest.ask("mark")["window"][2:]
                    x, y, w, hgt = view
                    if (
                        w < 950
                        or hgt < 650
                        or not x + 235 < 1286 < x + w - 25
                        or not y + 70 < 658 < y + hgt - 25
                        or x < 0
                        or y < 0
                        or x + w > 1920
                        or y + hgt > 1080
                    ):
                        raise RuntimeError(
                            "App Store requires a large centered window on the test display"
                        )
                    ts = []
                    samples = []
                    for i in range(count):
                        time.sleep(max(0, deadline + i / rate - clock()))
                        if i % max(2, rate // 5) == 0:
                            if guard() != h:
                                raise RuntimeError("changed target")
                            cur = guest.ask("sample")
                            if cur["window"][2:] != view:
                                raise RuntimeError("App Store moved")
                            samples.append(cur)
                            pos(q)
                        wheel(h, cap.size)
                        ts.append(round((clock() - start) * 1000, 2))
                    time.sleep(1.15)
                    tail = guest.ask("sample")
                    b = q.load()
                    changes = delta(ctr, q.stats())
                final_offset, err2 = sync(guest)
            finally:
                if go and guest.proc.poll() is None and guest.ask("closing"):
                    if not guest.ask("closed"):
                        raise RuntimeError("App Store has not exited")
    finally:
        q.close()
    if abs(final_offset - offset) > 0.004 or max(err, err2) > 4:
        raise RuntimeError("clock alignment")
    d = dict(
        mode="store",
        rate=rate,
        configuration=info["config"],
        inputs=ts,
        view=view,
        shell_ms=shell,
        samples=samples + [tail],
        clock_error=max(err, err2),
        clock_drift=(final_offset - offset) * 1000,
        host=summarize(a, b, q, changes),
        window_size=cap.size,
    )
    metrics = frames(d, cap.samples, start, cap.size, step, "store")
    metrics.update(score_content(d))
    metrics.update(
        seconds=round(clock() - t0, 2),
        events=tail["events"],
        shell=round(shell, 2),
        process_reads=tail["stats"][3],
        cpu_ms=round(sum(tail["stats"][:2]) / 1e6),
        requested=count,
        network_kib=[round(v / 1024, 2) for v in tail["nic"]],
        host_pct=d["host"]["host_pct"],
        configuration=info["config"],
        view=view,
        window_size=cap.size,
    )
    metrics["input_ok"] = metrics["events"] > 0
    metrics["route_ok"] = (
        metrics["visible_distance"] > 2400
        and metrics["input_gap_max"] < max(2 * 1000 / rate, 100)
        and metrics["events"] >= len(ts)
        and metrics["first_textured_ms"] is not None
        and metrics["motion_frames"] >= 65
        and metrics["distance_2400_ms"] is not None
    )
    d["summary"] = metrics
    path.write_text(json.dumps(d, separators=(",", ":")))
    print(
        "App Store | window / texture / sustained motion from input (ms)",
        metrics["shell"],
        metrics["first_textured_ms"],
        metrics["sustained_motion_ms"],
        flush=True,
    )
    print(
        "2400 pt (ms)",
        metrics["distance_2400_ms"],
        "| max pause (ms)",
        metrics["travel_gap_max"],
        "| pauses >=100 ms",
        metrics["travel_over100"],
        "| full input visual gap (ms)",
        metrics["gap_max"],
        "| distance",
        metrics["visible_distance"],
        "| route",
        metrics["route_ok"],
        flush=True,
    )
    if not metrics["input_ok"]:
        print(
            "No wheel input reached macOS. Exclude from application latency statistics.",
            flush=True,
        )
    elif not metrics["route_ok"]:
        print(
            "Partial route retained. Do not compare rates for incomplete travel.",
            flush=True,
        )
    return metrics
