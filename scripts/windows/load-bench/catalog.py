"""Guest for the offline ImageIO benchmark. Keep only timings and fingerprints."""

import json
import statistics
import subprocess as sp
import sys
import time

from fixtures import guard
from pressure import Pressure


def render(policy):
    start = time.perf_counter()
    response = json.loads(sp.check_output(["./Cards", policy], timeout=15))
    tiles = response["tiles"]
    elapsed = round((time.perf_counter() - start) * 1000, 2)
    if (
        len(tiles) != 18
        or len(set(t[-1] for t in tiles)) != 18
        or not all(0 <= t[0] <= t[1] <= t[2] and t[3] > 0 for t in tiles)
    ):
        raise RuntimeError("unexpected catalog")
    hashes = [t[-1] for t in tiles]
    done = sorted(t[2] for t in tiles)
    data = dict(
        process_disk_bytes=response["disk_bytes"],
        tiles=[t[:4] for t in tiles],
        wall=elapsed,
        first=done[0],
        p50=done[8],
        last=done[-1],
        bytes=sum(t[3] for t in tiles),
        io_ms=round(statistics.median(t[1] - t[0] for t in tiles), 2),
        decode_ms=round(statistics.median(t[2] - t[1] for t in tiles), 2),
        maxgap=round(max(b - a for a, b in zip(done, done[1:])), 2),
    )
    data["disk_observed"] = data["process_disk_bytes"] >= data["bytes"]
    return data, hashes


def send(obj):
    print(json.dumps(obj), flush=True)


guard()
_, expected = render("normal")
send("ready")
for line in sys.stdin:
    r = json.loads(line)
    if r == "quit":
        break
    if r["policy"] not in ("normal", "utility"):
        raise ValueError("policy")
    with Pressure(r["load"]) as p:
        send("go")
        if sys.stdin.readline().strip() != '"run"':
            break
        data, hashes = render(r["policy"])
        data.update(verified=hashes == expected)
        send(data)
    send(p.result)
