"""Measure the actual Finder icons from presentation timestamps in the selected VM window."""

import argparse
import base64
import json
import math
import time
import zlib

import cv2
import numpy as np
import win32gui

from grab import Grab, guard
from link import Channel, delta, outfile, summarize
from metrics import QMP

clock = time.perf_counter
N = 18


def sync(guest):
    def ping():
        a = clock()
        b = guest.ask("time")
        t = clock()
        return t - a, (t + a) / 2 - b

    return min(ping() for _ in range(12))


def separate_frame(step, size):
    with Grab(10, step) as fresh:
        if fresh.size != size:
            raise RuntimeError("window size changed")
    return fresh.samples[-1]


def close_ours(guest, win, q):
    current = guest.ask("view")
    if len(current) != 1 or not current[0][0] or current[0][1] != win[1]:
        raise RuntimeError("test window changed, no keystroke sent")
    guard()
    q.cmd(
        "send-key",
        keys=[dict(type="qcode", data=key) for key in ("meta_l", "w")],
        **{"hold-time": 35},
    )
    result = guest.ask("close")
    if not result["clean"]:
        raise RuntimeError("test group cleanup")
    return result["load"]


def regions(frame, window, desktop, size, step, dx=0, dy=0):
    x, y, width, height = window[2:]
    if not 910 <= width <= 930 or not 428 <= height <= 450:
        raise RuntimeError("unexpected Finder layout")
    sx = size[0] / desktop[0] / step
    sy = size[1] / desktop[1] / step
    if abs(sx / sy - 1) > 0.01:
        raise RuntimeError("guest aspect ratio changed")
    half = int(round(21 * min(sx, sy)))
    if half < 6:
        raise RuntimeError("window too small")
    slots = []
    for j in range(N):
        xp = round((x + 221 + 114 * (j % 6) + dx) * sx)
        yp = round((y + 100 + 114 * (j // 6) + dy) * sy)
        slots.append(frame[yp - half : yp + half, xp - half : xp + half])
    return np.asarray(slots)


def raw_ref(guest):
    data = zlib.decompress(base64.b64decode(guest.ask("sample")))
    return np.frombuffer(data, dtype=np.uint8).reshape((N, 96, 96, 4))


def trial(guest, q, desktop, mode, span=1.6, load="idle", reference=None):
    delay, skew = sync(guest)
    if guest.ask(dict(mode=mode, load=load)) != "ready":
        raise RuntimeError("fixture setup failed")
    h = guard()
    width, height = win32gui.GetClientRect(h)[2:]
    step = max(1, round(width / 940))
    with Grab(10, step) as cap:
        time.sleep(0.04)
        c0 = q.stats()
        l0 = q.load()
        prep = guest.ask("prepare")
        l1 = q.load()
        c1 = q.stats()
        l2 = q.load()
        base = guest.ask("open")
        first, win = guest.read()
        start = base + skew
        candidate = None
        if reference is not None and tuple(reference["size"]) != cap.size:
            raise RuntimeError("host window changed")
        while clock() < start + span:
            if reference is not None and cap.samples and clock() > start + 0.23:
                frame = cap.samples[-1]
                r = regions(
                    frame[2], reference["window"], desktop, cap.size, step, 5, -2
                )
                if frame[0] > start and max(errors(r, reference["image"])) < LIMIT:
                    if candidate is None:
                        candidate = clock()
                    if clock() - candidate > 0.145:
                        break
                else:
                    candidate = None
            time.sleep(0.012)
        finish = guest.ask("stop")
        l3 = q.load()
        c2 = q.stats()
    current = finish["windows"]
    if len(current) != 1 or current[0][:2] != win[:2]:
        raise RuntimeError("test view lost")
    window = current[0]
    last = separate_frame(step, cap.size)
    pressure = close_ours(guest, window, q)
    delay2, skew2 = sync(guest)
    meta = dict(
        mode=mode,
        load=load,
        pressure=pressure,
        geometry=window[2:],
        size=cap.size,
        finder_window=round((first - base) * 1e3, 2),
        clock_error=round(500 * max(delay, delay2), 3),
        drift=round(1000 * (skew2 - skew), 3),
        prepare_ms=round((prep["end"] - prep["start"]) * 1000, 2),
        lead_ms=round((base - prep["start"]) * 1000, 2),
        render=finish,
        prep=prep,
        prepare_cost=summarize(l0, l1, q, delta(c0, c1)),
        visible_cost=summarize(l2, l3, q, delta(c1, c2)),
    )
    return meta, window, step, start, cap.samples, last


LIMIT = 8.0


def errors(tiles, target):
    return np.abs(tiles.astype(np.float32) - target).mean(axis=(1, 2, 3))


def match_original(tiles, raw):
    # Independent rendering of the same signed system artwork. Never use the
    # last measured frame as its own correctness oracle.
    width = tiles.shape[1]
    expected = np.asarray(
        [
            cv2.resize(
                x[16:-16, 16:-16, :3][:, :, ::-1],
                (width, width),
                interpolation=cv2.INTER_AREA,
            )
            for x in raw
        ]
    )
    # Allow a couple of screen pixels for backing-scale rounding.
    dist = np.full((N, N), np.inf, dtype=np.float32)
    for dx in range(-2, 3):
        for dy in range(-2, 3):
            r = tiles[:, 2:-2, 2:-2].astype(np.float32)
            t = expected[:, 2 + dy : width - 2 + dy, 2 + dx : width - 2 + dx]
            loss = np.abs(r[:, None] - t[None]).mean(axis=(2, 3, 4))
            np.minimum(loss, dist, out=dist)
    correct = dist.diagonal()
    other = dist.copy()
    np.fill_diagonal(other, np.inf)
    margin = other.min(axis=1) - correct
    return dict(
        max_err=round(float(max(correct)), 2),
        margin=round(float(min(margin)), 2),
        bad=[
            j
            for j in range(N)
            if (
                margin[j] < 1.5
                or correct[j] > 56
                or tiles[j].std() < 6
                or not np.isfinite(correct[j])
            )
        ],
    )


def capture_reference(guest, q, desktop):
    original = raw_ref(guest)
    data, win, step, start, frames, final = trial(guest, q, desktop, "prepare", 2.15)
    slots = regions(final[2], win, desktop, data["size"], step, 5, -2)
    repeat = regions(frames[-1][2], win, desktop, data["size"], step, 5, -2)
    result = match_original(slots, original)
    result["stability"] = round(float(max(errors(repeat, slots))), 2)
    if result["bad"] or result["stability"] > 3:
        raise RuntimeError(
            "uncertain reference or unexpected Finder layout: " + str(result)
        )
    # Negative control: swapping two distinct cells must never be scored as correct.
    swapped = slots.copy()
    swapped[[0, 1]] = swapped[[1, 0]]
    distances = np.abs(slots.astype("float32")[:, None] - slots[None]).mean(
        axis=(2, 3, 4)
    )
    np.fill_diagonal(distances, np.inf)
    result["separation"] = round(float(distances.min()), 2)
    # No two valid cells may both be within the acceptance radius.
    if distances.min() <= 2 * LIMIT:
        raise RuntimeError("ambiguous templates")
    negative = measure_arrivals(
        [-10, 250], [[100.0] * N, errors(swapped, slots)], errors(swapped, slots), 500
    )
    if (
        match_original(swapped, original)["bad"][:2] != [0, 1]
        or negative[0]["by"] is not None
        or negative[1]["by"] is not None
    ):
        raise RuntimeError("could not detect swapped tiles")
    print("reference", N, "verified, swapped slots rejected", result, flush=True)
    return dict(image=slots, window=win, size=data["size"], match=result)


def measure_arrivals(times, loss, check, post_time):
    if (
        not times
        or len(times) != len(loss)
        or any(t >= u for t, u in zip(times, times[1:]))
    ):
        raise RuntimeError("invalid capture timestamps")
    records = []
    for j in range(N):
        last_bad = next(
            (
                i
                for i in range(len(times) - 1, -1, -1)
                if loss[i][j] >= LIMIT or times[i] < 0
            ),
            -1,
        )
        i = last_bad + 1
        valid = i < len(times) and check[j] < LIMIT and post_time - times[i] >= 100
        if valid:
            lo = max(0, times[last_bad]) if last_bad >= 0 else 0
            at = times[i]
            records.append(
                dict(
                    slot=j,
                    after=lo,
                    by=at,
                    gap=round(at - lo, 2),
                    confirmation=round(post_time - at, 2),
                )
            )
        else:
            records.append(
                dict(
                    slot=j,
                    after=max(0, times[last_bad]) if last_bad >= 0 else 0,
                    by=None,
                )
            )
    return records


def scored(data, win, step, start, frames, final, desktop, reference):
    if win[2:] != reference["window"][2:]:
        raise RuntimeError("Finder layout changed")
    times = []
    loss = []
    for t, _, frame in frames:
        if t < start - 0.12:
            continue
        slot = regions(frame, win, desktop, data["size"], step, 5, -2)
        times.append(round(1000 * (t - start), 3))
        loss.append(errors(slot, reference["image"]))
    fresh = regions(final[2], win, desktop, data["size"], step, 5, -2)
    check = errors(fresh, reference["image"])
    post = round((final[0] - start) * 1000, 3)
    slots = measure_arrivals(times, loss, check, post)
    verified = (
        all(r["by"] is not None for r in slots)
        and abs(data["drift"]) < 4
        and data["clock_error"] < 4
    )
    data.update(
        frame_ms=times,
        cell_error=np.round(loss, 2).tolist(),
        cells=slots,
        end_error=check.round(2).tolist(),
        end_at=post,
        verified=verified,
    )
    if verified:
        done = sorted(s["by"] for s in slots)
        lower = max(r["after"] for r in slots)
        data.update(
            last_lower=lower,
            last_upper=done[-1],
            time_precision_ms=round(done[-1] - lower, 2),
            time_resolved=done[-1] - lower <= 50,
            first=done[0],
            p50=done[math.ceil(len(done) / 2) - 1],
            p95=done[math.ceil(0.95 * len(done)) - 1],
            last=done[-1],
            batch_span=round(done[-1] - done[0], 2),
            total=round(data["lead_ms"] + done[-1], 2),
            max_delivery_gap=round(max(b - a for a, b in zip(done, done[1:])), 2),
            batches=1 + sum((b - a) > 75 for a, b in zip(done, done[1:])),
        )
    return data


def summary(entry):
    print(
        entry["mode"],
        entry["load"],
        "first,50%,last/span,prepare,total,CPU pre/open,GPU pre/open,reads,batches:",
        *[
            round(entry[k]) if k in entry else "-"
            for k in ("first", "p50", "last", "batch_span", "prepare_ms", "total")
        ],
        *[round(sum(entry[k]["cpu"][:2]) / 1e6) for k in ("prep", "render")],
        *[
            entry[k]["counts"].get("rt-shape-downloads", 0)
            for k in ("prepare_cost", "visible_cost")
        ],
        entry["visible_cost"]["io"].get("rd_operations", 0),
        entry.get("batches", "?"),
        ("PASS" if entry.get("time_resolved") else "PIXELS OK / COARSE TIME")
        if entry["verified"]
        else "INVALID",
        flush=True,
    )


def run(tag, sequence, load="idle"):
    started = clock()
    path = outfile(tag, ".ndjson")
    q = QMP()
    try:
        with Channel("exec python3 -u visionguest.py") as guest, path.open("x") as out:
            desktop = guest.read()
            ref = capture_reference(guest, q, desktop)
            records = []
            for mode in sequence:
                args = trial(guest, q, desktop, mode, 4.0, load, ref)
                row = scored(*args, desktop, ref)
                row.update(reference=ref["match"])
                out.write(json.dumps(row, separators=(",", ":")) + "\n")
                out.flush()
                summary(row)
                records.append(row)
                del args
        print("elapsed", round(clock() - started, 2), "s", flush=True)
        if any(not r["verified"] for r in records):
            raise RuntimeError("incomplete visual result")
        return records
    finally:
        q.close()


if __name__ == "__main__":
    from pressure import Pressure

    p = argparse.ArgumentParser()
    p.add_argument("tag")
    p.add_argument("--load", choices=list(Pressure.MODES), default="idle")
    p.add_argument(
        "--modes",
        nargs="+",
        choices=["none", "prepare", "read", "workspace"],
        default=["none", "prepare", "prepare", "none"],
    )
    args = p.parse_args()
    run(args.tag, args.modes, args.load)
