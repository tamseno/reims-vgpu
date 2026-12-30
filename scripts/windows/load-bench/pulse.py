"""Repeatable, verified icon benchmark. No reboot and no deletion of user caches."""

import argparse
import json
import statistics as stats
import time
from collections import Counter

from link import Channel, delta, outfile, summarize
from metrics import QMP
from pressure import Pressure


def cpu(row):
    return round(sum(row["cpu"][:2]) / 1e6, 2)


def transfers(row):
    return row["counts"].get("rt-shape-downloads", 0)


def classify(a, b):
    """Hints, not a cache hit counter. Avoid labelling idle or mixed evidence as a hit."""
    if not a["verified"] or not b["verified"]:
        return "invalid"
    if cpu(a) < 30 or transfers(a) < a["n"]:
        return "unknown"
    work = cpu(b) / cpu(a)
    gpu = transfers(b) / transfers(a)
    if work <= 0.18 and gpu <= 0.08:
        return "reused"
    if work >= 0.55 and gpu >= 0.72:
        return "redrawn"
    if 0.08 < gpu < 0.95 and 0.10 < work < 1.15:
        return "mixed"
    return "unknown"


def med(rows, fn):
    return round(stats.median(fn(row) for row in rows), 2)


def report(rows, quiet=False):
    info = {}
    for phase in ("first", "repeat", "delayed"):
        valid = [r for r in rows if r["phase"] == phase and r["state"] != "invalid"]
        if not valid:
            continue
        metrics = {
            k: med(valid, lambda x: x[k])
            for k in ["first", "p50", "p95", "last", "maxgap", "wall", "host_pct"]
        }
        metrics.update(
            cpu=med(valid, cpu),
            gpu=med(valid, transfers),
            n=len(valid),
            last_mad=med(valid, lambda x: abs(x["last"] - metrics["last"])),
        )
        info[phase] = metrics
    info["states"] = dict(Counter(x["state"] for x in rows if x["phase"] == "repeat"))
    info["delayed_states"] = dict(
        Counter(x["state"] for x in rows if x["phase"] == "delayed")
    )
    if not quiet:
        print("summary", json.dumps(info, separators=(",", ":")), flush=True)
    return info


def run(
    label, rounds, n=24, lanes=4, api="finder", size=96, settle_ms=300, load="idle"
):
    dest = outfile(label, ".ndjson")
    seen = set()
    rows = []
    started = time.perf_counter()
    q = QMP()
    try:
        with Channel("exec python3 -u engine.py") as guest, dest.open("x") as output:
            if guest.read() != "ready":
                raise RuntimeError("protocol")
            print(
                "run phase first p50 p95 last gap agentCPU GPUreads diskReads host% verified state",
                flush=True,
            )
            for i in range(rounds):
                ready = guest.ask(dict(n=n, lanes=lanes, size=size, api=api, load=load))
                identity = ready.pop("nonce")
                if identity in seen:
                    raise RuntimeError("fresh identity reused")
                seen.add(identity)
                pair = []
                for phase in ("first", "repeat", "delayed"):
                    if phase == "delayed":
                        state = classify(pair[0], pair[1])
                        if not settle_ms or state in ("reused", "invalid"):
                            guest.send("finish")
                            break
                        time.sleep(settle_ms / 1000)
                    before = q.stats()
                    start = q.load()
                    row = guest.ask(phase)
                    end = q.load()
                    changes = delta(before, q.stats())
                    if not before or any(
                        v < 0
                        for k, v in changes.items()
                        if k in ("rt-shape-downloads", "pipeline-create-reply-ns")
                    ):
                        raise RuntimeError("counter discontinuity")
                    row.update(
                        ready,
                        run=i + 1,
                        phase=phase,
                        lanes=lanes,
                        n=n,
                        size=size,
                        api=api,
                        **summarize(start, end, q, changes),
                    )
                    pair.append(row)
                cleanup = guest.read()
                if not cleanup["clean"]:
                    raise RuntimeError("fixture cleanup")
                for row in pair:
                    state = classify(
                        pair[0], pair[1] if row["phase"] == "first" else row
                    )
                    row.update(state=state, load=load, pressure=cleanup["load"])
                    row["settle_ms"] = settle_ms if row["phase"] == "delayed" else 0
                    print(
                        row["run"],
                        row["phase"],
                        *[
                            round(row[k], 1)
                            for k in ("first", "p50", "p95", "last", "maxgap")
                        ],
                        cpu(row),
                        transfers(row),
                        row["io"].get("rd_operations", 0),
                        row["host_pct"],
                        row["verified"],
                        state if row["phase"] != "first" else "",
                        flush=True,
                    )
                    output.write(json.dumps(row, separators=(",", ":")) + "\n")
                    rows.append(row)
                output.flush()
    finally:
        q.close()
    print("elapsed", round(time.perf_counter() - started, 3), "s")
    report(rows)
    if any(r["state"] == "invalid" for r in rows):
        raise RuntimeError("failed per-slot pixel verification")
    return rows


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("tag")
    p.add_argument("--rounds", type=int, choices=range(1, 31), default=3)
    p.add_argument("--n", type=int, default=24)
    p.add_argument("--lanes", type=int, default=4)
    p.add_argument("--api", choices=["finder", "workspace"], default="finder")
    p.add_argument("--settle-ms", type=int, default=300)
    p.add_argument("--load", choices=list(Pressure.MODES), default="idle")
    args = p.parse_args()
    if args.settle_ms < 0 or args.settle_ms > 5000:
        p.error("invalid settle delay")
    run(
        args.tag,
        args.rounds,
        args.n,
        args.lanes,
        args.api,
        settle_ms=args.settle_ms,
        load=args.load,
    )
