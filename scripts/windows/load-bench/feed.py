"""Same-boot presentation benchmark. All time values reported in milliseconds."""

import json
import math
import statistics as st
import time

import cv2
import numpy as np
import win32gui

from grab import Grab, guard
from link import Channel, delta, outfile, summarize
from metrics import QMP

clock = time.perf_counter


def sync(g):
    def ping():
        a = clock()
        b = g.ask("sync")
        return clock() - a, a - b

    dt, offset = min(ping() for _ in range(14))
    return offset + dt / 2, dt * 500


def pos(q):
    q.cmd(
        "input-send-event",
        events=[
            dict(type="abs", data=dict(axis=k, value=int(v * 32767)))
            for k, v in [("x", 0.67), ("y", 0.61)]
        ],
    )


def aim(h, size):
    # SDL uses its last client pointer location to route wheel events. A QMP
    # absolute move reaches the guest but cannot initialize that host state.
    if guard() != h or win32gui.GetClientRect(h)[2:] != tuple(size):
        raise RuntimeError("window changed")
    x, y = int(size[0] * 0.67), int(size[1] * 0.61)
    win32gui.PostMessage(h, 0x0200, 0, (x & 65535) | ((y & 65535) << 16))


def wheel(h, size):
    point = win32gui.ClientToScreen(h, (int(size[0] * 0.67), int(size[1] * 0.61)))
    win32gui.PostMessage(
        h, 0x020A, 120 << 16, (point[0] & 65535) | ((point[1] & 65535) << 16)
    )


def percentile(values, p):
    if not values:
        return None
    return round(sorted(values)[max(0, math.ceil(len(values) * p) - 1)], 2)


def assets(result, base):
    viewport = result["visibleHeight"]
    offsets = result["offsets"]
    rects = {r[0]: r[1:] for r in result["rects"]}
    rows = {r[0]: r[1:] for r in result["assets"]}
    if not offsets or len(rows) < 80:
        raise RuntimeError("not enough rows")
    height = result["height"] - viewport
    extent = max(o[1] for o in offsets)
    distance = min(height, extent)
    if height < 4000 or distance < height * 0.90:
        raise RuntimeError("not a full catalog sweep")
    # Find the first and last time a portion of a tile is visible. AppKit
    # prefetch can request rows that never reach the screen.
    first = {}
    end = {}
    empty = 0.0
    allarea = 0.0
    misses = 0
    waits = []
    for (left, y), (right, _) in zip(offsets, offsets[1:]):
        if right <= left:
            continue
        for n, (x, top, w, h) in rects.items():
            if x >= result["width"]:
                continue
            vis = min(y + viewport, top + h) - max(top, y)
            if vis <= 0:
                continue
            if n not in first:
                first[n] = left
            end[n] = right
            info = rows[n]
            applied = info[4] or result["end"]
            empty += vis * w * max(0, min(right, applied) - left)
            allarea += vis * w * (right - left)
    for i, t in first.items():
        at = rows[i][4] or result["end"]
        if at >= end[i]:
            misses += 1
        waits.append(max(0, min(at, end[i]) - t))
    if not waits or not allarea:
        raise RuntimeError("empty viewport")
    observed = [r for r in rows.values() if r[2] > 0]
    work = sum(r[7] for r in observed)
    if work <= 0 or result["reads"] < work:
        raise RuntimeError("file data bypass not observed")
    return dict(
        distance=round(distance, 1),
        extent=round(height, 1),
        progress=round(distance / height, 4),
        visible_tiles=len(waits),
        missed_tiles=misses,
        late_100=sum(v >= 100 for v in waits),
        blank_area_pct=round(empty * 100 / allarea, 2),
        visible_wait_p95=percentile(waits, 0.95),
        process_reads=result["reads"],
        requests=len(rows),
        images_decoded=result["decoded"],
        first_tile_ms=round(
            min([v[4] for v in rows.values() if v[4] > 0], default=result["end"])
            + base,
            2,
        ),
        read_p50=percentile([v[2] - v[1] for v in observed], 0.5),
        read_p95=percentile([v[2] - v[1] for v in observed], 0.95),
        decode_p95=percentile([v[3] - v[2] for v in observed if v[3]], 0.95),
        main_p95=percentile([v[4] - v[3] for v in observed if v[4] and v[3]], 0.95),
    )


def movement(frame, previous):
    # Match three independent strips to avoid counting an image swap or
    # an animated button as a scroll. Positive values mean content moved up.
    if previous is None:
        return 0, 0
    ys = []
    height, width = frame.shape
    margin = min(60, int(height * 0.28))
    for k in range(3):
        a = k * width // 3
        b = (k + 1) * width // 3
        src = previous[margin:-margin, a:b]
        if src.std() < 7:
            continue
        m = cv2.matchTemplate(frame[:, a:b], src, cv2.TM_CCOEFF_NORMED)
        _, score, _, (_, y) = cv2.minMaxLoc(m)
        if score > 0.77:
            ys.append(margin - y)
    if len(ys) < 2:
        return 0, 0
    med = st.median(ys)
    if sum(abs(v - med) <= 1 for v in ys) < 2:
        return 0, 0
    return med, len(ys)


def content_samples(events, start, cut, shell):
    # Flat saturated interiors are a proxy for unloaded poster cards. Keep it
    # separate from motion. Artwork can also contain solid color.
    samples = []
    for t, _, img in events:
        at = round((t - start) * 1000, 2)
        if at < shell or (at > 1800 and samples and at - samples[-1][0] < 60):
            continue
        f = cut(img)
        if not f.size:
            continue
        g = cv2.cvtColor(f, cv2.COLOR_BGR2GRAY)
        fld = cv2.dilate(g, np.ones((5, 5), np.uint8)) - cv2.erode(
            g, np.ones((5, 5), np.uint8)
        )
        chroma = np.max(f, axis=2) - np.min(f, axis=2)
        flat = (chroma > 30) & (fld < 8)
        texture = (chroma > 30) & (fld > 22)
        samples.append(
            [
                at,
                round(float(flat.mean()) * 100, 2),
                round(float(texture.mean()) * 100, 2),
                round(float((fld > 22).mean()) * 100, 2),
            ]
        )
    return samples


def travel(times, records, press, stop, scale):
    """Fixed distance. A displacement is independent of a poster swap."""
    distance = 0.0
    horizon = None
    first = None
    previous = press
    gaps = []
    travel_times = []
    for t, record in zip(times, records):
        if not press <= t <= stop:
            continue
        if record[1] <= 0:
            continue
        distance += record[1] / scale
        travel_times.append(t)
        if (
            len(travel_times) >= 3
            and travel_times[-1] - travel_times[-3] < 150
            and distance >= 30
            and first is None
        ):
            first = travel_times[-3]
        gaps.append(t - previous)
        previous = t
        if horizon is None and distance >= 2400:
            horizon = t
            interior = list(gaps)
    gaps.append(stop - previous)
    # Count whole-span pauses even if the document may have hit its bottom.
    # For matched travel stop at the first 2400 detected points.
    return dict(
        sustained_motion_ms=round(first - press, 1) if first is not None else None,
        distance_2400_ms=round(horizon - press, 1) if horizon is not None else None,
        travel_gap_max=round(max(interior), 1) if horizon is not None else None,
        travel_over100=sum(v >= 100 for v in interior) if horizon is not None else None,
        travel_pause_ms=round(sum(v for v in interior if v >= 100), 1)
        if horizon is not None
        else None,
        full_motion_gap=round(max(gaps), 1),
        full_motion_over100=sum(v >= 100 for v in gaps),
    )


def frames(data, events, start, size, step, test):
    sx = size[0] / 1920 / step
    sy = size[1] / 1080 / step
    if abs(sx / sy - 1) > 0.01:
        raise RuntimeError("aspect ratio changed")
    if test == "store":
        x, y, w, h = data["view"]
        box = (
            int((x + 225) * sx),
            int((y + 72) * sy),
            int((x + w - 25) * sx),
            int((y + h - 25) * sy),
        )
    else:
        box = (int(465 * sx), int(145 * sy), int(1888 * sx), int(965 * sy))

    def cut(frame):
        return frame[box[1] : box[3], box[0] : box[2]]

    times = []
    records = []
    previous = None
    for stamp, receipt, f in events:
        at = 1000 * (stamp - start)
        if at < 0:
            continue
        img = cut(f)
        grey = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
        up, confidence = movement(grey, previous)
        change = (
            float(cv2.absdiff(grey, previous).mean()) if previous is not None else 0
        )
        times.append(round(at, 3))
        records.append(
            [
                round(change, 2),
                up,
                confidence,
                round(float(grey.std()), 2),
                round((receipt - stamp) * 1000, 2),
            ]
        )
        previous = grey
    data.update(times=times, frames=records)
    data["content"] = content_samples(events, start, cut, data["shell_ms"])
    press = data["inputs"][0]
    stop = data["inputs"][-1]
    if test == "feed":
        feed = data["guest"]
        base = data["origin_ms"]
        end = next(
            (
                base + t
                for t, y in feed["offsets"]
                if y >= (feed["height"] - feed["visibleHeight"]) * 0.96
            ),
            stop,
        )
        stop = min(stop, end)
    updates = [t for t, s in zip(times, records) if press <= t <= stop and s[0] > 0.75]
    move = [
        (t, s[1]) for t, s in zip(times, records) if press <= t <= stop and s[1] > 0
    ]
    dist = sum(v for _, v in move) / sy
    if test == "feed" and (len(move) < 10 or len(times) < 20 or stop - press < 1000):
        raise RuntimeError("no sustained downward motion")
    gaps = [b - a for a, b in zip([press] + updates, updates + [stop])]
    quality = travel(times, records, press, stop, sy)
    return dict(
        **quality,
        change_hz=round(1000 * len(updates) / (stop - press), 2),
        motion_hz=round(1000 * len(move) / (stop - press), 2),
        visible_distance=round(dist, 1),
        first_motion=round(move[0][0] - press, 2) if move else None,
        updated_frames=len(updates),
        motion_frames=len(move),
        gap_p95=percentile(gaps, 0.95),
        gap_p99=percentile(gaps, 0.99),
        gap_max=round(max(gaps), 2),
        over30=sum(g >= 30 for g in gaps),
        over100=sum(g >= 100 for g in gaps),
        input_gap_max=round(
            max(b - a for a, b in zip(data["inputs"], data["inputs"][1:])), 2
        ),
        start_ms=round(press, 2),
        stop_ms=round(stop, 2),
    )


def run(tag, load="utility", pace="fast"):
    output = outfile(tag)
    total = clock()
    h = guard()
    rate, notches = (25, 63) if pace == "fast" else (12, 72)
    q = QMP()
    try:
        with Channel("exec python3 -B -u feedguest.py") as g:
            info = g.read()
            if info["logical"] != [1920, 1080]:
                raise RuntimeError("guest mode")
            offset, err = sync(g)
            if g.ask(dict(load=load)) != "ready":
                raise RuntimeError("setup")
            step = max(2, round(win32gui.GetClientRect(h)[2] / 545))
            with Grab(4, step) as cap:
                ctr = q.stats()
                a = q.load()
                go = g.ask("begin")
                start = go["t0"] + offset
                if go["ready"] - go["t0"] > 6:
                    raise RuntimeError("catalog did not open in six seconds")
                aim(h, cap.size)
                pos(q)
                g.ask("mark")
                times = []
                begin = max(start + 0.65, clock() + 0.12)
                for i in range(notches):
                    due = begin + i / rate
                    time.sleep(max(0, due - clock()))
                    if i % max(2, rate // 5) == 0:
                        if guard() != h:
                            raise RuntimeError("target")
                        pos(q)
                    wheel(h, cap.size)
                    times.append(round((clock() - start) * 1000, 3))
                time.sleep(0.40)
                if g.ask("settle") != "clear":
                    raise RuntimeError("pressure stop")
                time.sleep(0.55)
                b = q.load()
                changes = delta(ctr, q.stats())
            result = g.ask("end")
            offset2, err2 = sync(g)
            if max(err, err2) > 4 or abs(offset - offset2) > 0.004:
                raise RuntimeError("clock alignment")
    finally:
        q.close()
    base = result["origin"] - go["t0"] * 1e3
    data = dict(
        load=load,
        pace=pace,
        inputs=times,
        guest=result,
        origin_ms=base,
        clock_error=max(err, err2),
        clock_drift=(offset - offset2) * 1000,
        window_size=cap.size,
        shell_ms=round(result["shown"] + base, 2),
        host=summarize(a, b, q, changes),
    )
    if not result["wheel_events"]:
        output.write_text(json.dumps(dict(input_ok=False, requested=notches, events=0)))
        raise RuntimeError("no wheel input reached macOS")
    if [b[0] for b in result["batches"]] != [6, 10, 14, 18, 22]:
        raise RuntimeError("partial catalog, check wheel direction and window size")
    metrics = assets(result, base)
    metrics.update(
        input_ok=True, batch_ms=[round(b[2] - b[1], 2) for b in result["batches"]]
    )
    metrics.update(frames(data, cap.samples, start, cap.size, step, "feed"))
    metrics.update(
        seconds=round(clock() - total, 2),
        events=result["wheel_events"],
        shell=data["shell_ms"],
        window_size=cap.size,
        configuration=info["config"],
        host_pct=data["host"]["host_pct"],
        pressure_iops=result["pressure"].get("iops", 0),
        pressure_p95_us=result["pressure"].get("probe_p95_us", 0),
        first_textured_ms=next(
            (
                s[0]
                for s in data["content"]
                if s[0] >= metrics["first_tile_ms"] and s[2] > 3 and s[3] >= 10
            ),
            None,
        ),
    )
    metrics["route_ok"] = (
        metrics["input_gap_max"] <= max(65, 1.4 * 1000 / rate)
        and result["wheel_events"] >= notches
        and metrics["visible_tiles"] >= 124
        and metrics["visible_distance"] >= 2400
        and metrics["progress"] >= 0.96
    )
    data["summary"] = metrics
    output.write_text(json.dumps(data, separators=(",", ":")))
    print(
        "Catalog",
        load,
        pace,
        "| tiles",
        metrics["visible_tiles"],
        "| waiting >=100 ms",
        metrics["late_100"],
        "| empty area-time (%)",
        metrics["blank_area_pct"],
        "| visible wait p95 (ms)",
        metrics["visible_wait_p95"],
        flush=True,
    )
    print(
        "Read / decode / main queue p95 (ms)",
        metrics["read_p95"],
        metrics["decode_p95"],
        metrics["main_p95"],
        "| max visual gap (ms)",
        metrics["gap_max"],
        "| route",
        metrics["route_ok"],
        flush=True,
    )
    return metrics
