"""Use the unmodified live sweep with a separate, bounded guest counter probe."""

import hashlib
import json
import os
import shlex
from pathlib import Path
from statistics import median
from types import SimpleNamespace


def measure(data, a, b):
    samples = data["rows"]
    overlap = [s for s in samples if a <= s["time"] <= b]
    if len(overlap) < 2:
        return {}
    start, end = overlap[0], overlap[-1]

    def diff(k):
        return end[k] - start[k]

    elapsed = (end["time"] - start["time"]) * 1000

    def by_id(s):
        return {i: (u + kernel) for i, u, kernel, _ in s["threads"]}

    first, last = by_id(start), by_id(end)
    same = first.keys() & last.keys()
    times = {
        i: round((last[i] - first[i]) / 1e6, 2) for i in same if last[i] >= first[i]
    }
    leader = max(times, key=times.get) if times else None
    peak = times.get(leader)
    return dict(
        covered_ms=round(elapsed, 1),
        samples=len(overlap),
        cpu_ms=round(diff("cpu") / 1e6, 2),
        runnable_ms=round(diff("ready") / 1e6, 2),
        reads=diff("reads"),
        faults=diff("faults"),
        pageins=diff("pageins"),
        switches=diff("switches"),
        long_lived=len(same),
        max_single_thread_ms=peak,
        initial_thread_ms=times.get(data["initial_thread"]),
        initial_is_peak=leader == data["initial_thread"]
        if leader is not None and data["initial_thread"] is not None
        else None,
        max_single_thread_pct=round(100 * peak / elapsed, 1)
        if peak is not None
        else None,
        probe_us_median=round(median(r["us"] for r in overlap), 1),
    )


def inspect_trace(recording, detail):
    from pauses import breakdown

    begin = recording["samples"][0]["at"]
    first = recording["inputs"][0]
    finish = begin + (recording["inputs"][-1] - first) / 1000
    if (
        not detail["rows"]
        or detail["rows"][0]["time"] >= begin
        or detail["rows"][-1]["time"] < finish
    ):
        raise RuntimeError("insufficient thread counter coverage")
    report = dict(scrolling=measure(detail, begin, finish), pauses=[])
    for p in breakdown(recording):
        stats = measure(
            detail,
            begin + (p["start_ms"] - first) / 1000,
            begin + (p["end_ms"] - first) / 1000,
        )
        report["pauses"].append(dict(start=p["start_ms"], stop=p["end_ms"], **stats))
    return report


def main():
    from launch import run
    from link import Channel

    source = Path(__file__).with_name("threadguest.py").read_text(encoding="utf8")
    output = Path(os.environ["W8RESULTS"])
    cmd = 'import json,sys;exec(compile(json.loads(sys.stdin.readline()),"threadguest.py","exec"))'
    partial = False
    with Channel(
        "exec /usr/bin/python3 -I -B -u -c " + shlex.quote(cmd), lab=False
    ) as probe:
        probe.send(source)
        if probe.read() != "ready":
            raise RuntimeError("thread counter not ready")
        try:
            run(SimpleNamespace(test="quick"))
        except SystemExit as e:
            if e.code != 43:
                raise
            partial = True
        path = output / "summary.json"
        data = json.loads(path.read_text(encoding="utf8"))
        data["test"] = "detail"
        data["protocol"] = hashlib.sha256(
            (data["protocol"] + source).encode()
        ).hexdigest()[:16]
        path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf8")
        extra = probe.read()
    store = json.loads((output / "store.json").read_text(encoding="utf8"))
    result = inspect_trace(store, extra)
    extra["stats"] = result
    (output / "threads.json").write_text(
        json.dumps(extra, separators=(",", ":")) + "\n", encoding="utf8"
    )
    interval = next(iter(result["pauses"]), result["scrolling"])
    print("Thread detail", json.dumps(interval, separators=(",", ":")), flush=True)
    if partial:
        raise SystemExit(43)


if __name__ == "__main__":
    main()
