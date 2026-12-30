"""Host benchmark of local reads and decoding. Does not use a network content service."""

import argparse
import json
import time
from statistics import median

from link import Channel, outfile, summarize
from metrics import QMP


def run(tag, rounds, load):
    path = outfile(tag, ".ndjson")
    q = QMP()
    rows = []
    start = time.perf_counter()
    try:
        with Channel("exec python3 -u catalog.py") as guest, path.open("x") as out:
            if guest.read() != "ready":
                raise RuntimeError("reference")
            print(
                "round, I/O class, first, half, all, max gap, read, decode, verified, process read MB, total read MB, background p50 ms"
            )
            for i in range(rounds):
                policies = ("normal", "utility")
                if i % 2:
                    policies = policies[::-1]
                for policy in policies:
                    if guest.ask(dict(load=load, policy=policy)) != "go":
                        raise RuntimeError("protocol")
                    a = q.load()
                    row = guest.ask("run")
                    b = q.load()
                    row.update(
                        run=i + 1,
                        policy=policy,
                        load=load,
                        pressure=guest.read(),
                        **summarize(a, b, q, {}),
                    )
                    row["qmp_disk_bytes"] = row["io"].get("rd_bytes", 0)
                    rows.append(row)
                    print(
                        i + 1,
                        policy,
                        *[
                            row[k]
                            for k in (
                                "first",
                                "p50",
                                "last",
                                "maxgap",
                                "io_ms",
                                "decode_ms",
                                "verified",
                            )
                        ],
                        round(row["process_disk_bytes"] / 1e6, 2),
                        round(row["qmp_disk_bytes"] / 1e6, 2),
                        row["pressure"].get("probe_p50_us", 0) / 1000,
                        flush=True,
                    )
                    out.write(json.dumps(row, separators=(",", ":")) + "\n")
                    out.flush()
    finally:
        q.close()
    for p in ("normal", "utility"):
        selected = [r for r in rows if r["policy"] == p]
        print(
            p,
            "median",
            *[
                round(median(r[k] for r in selected), 2)
                for k in ("first", "p50", "last", "io_ms", "decode_ms")
            ],
        )
    print("elapsed", round(time.perf_counter() - start, 2), "s")
    if any(not r["verified"] or not r["disk_observed"] for r in rows):
        raise RuntimeError("image or disk validation failed")
    return rows


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("tag")
    p.add_argument("--rounds", type=int, choices=range(1, 16), default=3)
    p.add_argument(
        "--load", choices=["idle", "read", "utility", "login"], default="utility"
    )
    a = p.parse_args()
    run(a.tag, a.rounds, a.load)
