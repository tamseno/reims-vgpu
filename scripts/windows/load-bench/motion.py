import json
import math
import sys

from grab import guard
from link import Channel, delta, outfile, summarize
from metrics import QMP


def pct(x, p):
    return round(sorted(x)[math.ceil(len(x) * p) - 1], 2)


def run(tag, modes):
    guard()
    q = QMP()
    try:
        with (
            Channel("exec python3 -u scene.py") as g,
            outfile(tag, ".ndjson").open("x") as out,
        ):
            print(
                "mode tier ticks/s p95 p99 max(ms) rt-presents/s host% QEMU-ms per present readIOPS read-us host-wall ratio",
                flush=True,
            )
            for mode in modes:
                g.send(dict(load=mode))
                group = []
                for i in range(2):
                    a = g.read()
                    if a["type"] != "start" or a["index"] != i:
                        raise ValueError("start")
                    c = q.stats()
                    x = q.load()
                    b = g.read()
                    y = q.load()
                    d = q.stats()
                    if (
                        not b["visible"]
                        or b["index"] != i
                        or (b["width"], b["height"]) != (3840, 2160)
                    ):
                        raise ValueError("scene")
                    guard()
                    t = (b["end"] - b["start"]) / 1e9
                    ticks = b["ticks"] + [b["end"]]
                    if (
                        not b["ticks"]
                        or ticks[0] != b["start"]
                        or any(s <= r for r, s in zip(ticks, ticks[1:]))
                    ):
                        raise RuntimeError("incomplete tick interval")
                    dt = [(s - r) / 1e6 for r, s in zip(ticks, ticks[1:])]
                    row = summarize(x, y, q, delta(c, d))
                    n = row["counts"]["rt-presents"]
                    if n < 150:
                        raise RuntimeError("too few frames")
                    row.update(
                        mode=mode,
                        level=b["level"],
                        samples=dt,
                        duration=t,
                        refresh=b["refresh"],
                        guest_ticks=len(b["ticks"]) / t,
                        guest_cpu=b["app_cpu_ms"],
                        p95=pct(dt, 0.95),
                        p99=pct(dt, 0.99),
                        max=pct(dt, 1),
                        rt_present_hz=n * 1000 / row["interval"],
                        core_ms=sum(row["threads"].values()) / n,
                    )
                    io = row["io"]
                    rd = io.get("rd_operations", 0)
                    print(
                        mode,
                        b["level"],
                        *[
                            round(row[k], 2)
                            for k in (
                                "guest_ticks",
                                "p95",
                                "p99",
                                "max",
                                "rt_present_hz",
                                "host_pct",
                                "core_ms",
                            )
                        ],
                        int(rd / t),
                        round(io.get("rd_total_time_ns", 0) / max(1, rd) / 1000, 2),
                        round(row["interval"] / t / 1000, 3),
                        flush=True,
                    )
                    group.append(row)
                result = g.read()
                for row in group:
                    row.update(pressure=result["pressure"])
                    out.write(json.dumps(row, separators=(",", ":")) + "\n")
                out.flush()
    finally:
        q.close()


if __name__ == "__main__":
    run(sys.argv[1], sys.argv[2:])
