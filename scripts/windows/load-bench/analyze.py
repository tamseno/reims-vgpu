"""Reduce matched samples only. Keep incomplete routes in the reliability count."""

import argparse
import hashlib
import json
import re
from collections import defaultdict
from pathlib import Path
from statistics import median


def protocol():
    here = Path(__file__).resolve().parent
    names = (
        "feed.py",
        "store.py",
        "storeguest.py",
        "grab.py",
        "metrics.py",
        "Feed.mm",
        "feedguest.py",
        "Pressure.mm",
        "pressure.py",
        "engine.py",
        "Grid.mm",
        "Cards.mm",
        "link.py",
        "launch.py",
    )
    sig = hashlib.sha256()
    for name in names:
        sig.update(name.encode())
        sig.update((here / name).read_text(encoding="utf8").encode())
    return sig.hexdigest()[:16]


def valid_label(label):
    return bool(re.fullmatch("[A-Za-z0-9_-]{1,48}", label))


def stat(values):
    if not values:
        return None
    center = median(values)
    return dict(
        n=len(values),
        median=round(center, 2),
        mad=round(median(abs(x - center) for x in values), 2),
        min=round(min(values), 2),
        max=round(max(values), 2),
    )


def groupkey(run, test):
    r = run[test]
    conf = r.get("configuration", {})
    shape = [
        run["protocol"],
        test,
        conf.get("os_version"),
        conf.get("physical"),
        conf.get("refresh"),
        r.get("window_size"),
        r.get("view"),
        r.get("requested"),
    ]
    if test != "store":
        shape.extend([run.get("load"), run.get("pace"), run.get("api")])
    return json.dumps(shape, separators=(",", ":"))


def fold(records, test):
    rows = [r[test] for r in records if test in r]
    observed = [r for r in rows if r.get("input_ok", r.get("events", 1) > 0)]
    good = [r for r in observed if r.get("route_ok", True)]
    config = {tuple(r.get("configuration", {}).get("periods_ms", ())) for r in rows}
    if len(config) > 1:
        raise ValueError("label crosses multiple guest I/O settings")
    response = dict(
        n=len(rows),
        valid=len(good),
        no_input=len(rows) - len(observed),
        periods_ms=list(next(iter(config), ())),
        metrics={},
    )

    def add(field, source, key=None):
        values = [row.get(key or field) for row in source]
        valid = [v for v in values if isinstance(v, (int, float))]
        if valid:
            response["metrics"][field] = stat(valid)

    if test in ("store", "catalog"):
        for key in (
            "shell",
            "first_layout_ms",
            "first_textured_ms",
            "sustained_motion_ms",
            "full_motion_gap",
            "gap_max",
            "over100",
            "host_pct",
            "cpu_ms",
            "visible_distance",
            "seconds",
        ):
            add(key, observed)
        response.update(
            tail_unresolved=sum(bool(r.get("tail_unresolved")) for r in rows),
            missing_motion=sum(r.get("sustained_motion_ms") is None for r in rows),
        )
        for key in (
            "distance_2400_ms",
            "travel_gap_max",
            "travel_over100",
            "travel_pause_ms",
            "motion_hz",
            "gap_p99",
            "visible_wait_p95",
            "blank_area_pct",
            "late_100",
            "read_p95",
            "decode_p95",
            "main_p95",
            "missed_tiles",
            "visible_tiles",
            "pressure_iops",
        ):
            add(key, good)
    elif test == "icons":
        for phase in ("first", "repeat", "delayed"):
            samples = [r[phase] for r in good if phase in r]
            for k in ("last", "cpu", "gpu"):
                add(phase + "_" + k, samples, k)
    else:
        for k in (
            "first",
            "last",
            "p50",
            "maxgap",
            "io_ms",
            "decode_ms",
            "total",
            "batches",
            "batch_span",
        ):
            add(k, good)
    return response


SCENES = (
    "store",
    "catalog",
    "icons",
    "media_normal",
    "media_utility",
    "visual_none",
    "visual_prepare",
)


def grouped(records):
    out = defaultdict(list)
    for r in records:
        if not r.get("protocol"):
            continue
        for test in SCENES:
            if test in r:
                out[groupkey(r, test)].append(r)
    return out


def compare(before, after):
    left = grouped(before)
    right = grouped(after)
    joint = sorted(set(left) & set(right))
    if not joint:
        raise ValueError(
            "No matching protocol, resolution, route and workload. Do not mix unlike samples."
        )
    result = []
    for k in joint:
        protocol_id, test = json.loads(k)[:2]
        a = fold(left[k], test)
        b = fold(right[k], test)
        changes = {}
        for field, x in a["metrics"].items():
            if field not in b["metrics"]:
                continue
            y = b["metrics"][field]
            delta = y["median"] - x["median"]
            # Descriptive noise flags only. Repeated runs on a single boot are correlated.
            flag = (
                "few"
                if min(x["n"], y["n"]) < 3
                else "spread"
                if abs(delta) <= 2 * max(x["mad"], y["mad"])
                else ""
            )
            changes[field] = dict(
                delta=round(delta, 2),
                pct=round(100 * delta / x["median"], 1) if x["median"] else None,
                flag=flag,
            )
        result.append(
            dict(
                scene=test,
                protocol=protocol_id,
                key=k,
                before=a,
                after=b,
                changes=changes,
            )
        )
    return result


def items(root, selector):
    if not valid_label(selector):
        raise ValueError("run ID or label")
    for folder in sorted(root.glob("????????-??????-???")):
        f = folder / "summary.json"
        if f.is_symlink() or folder.is_symlink() or not f.is_file():
            continue
        r = json.loads(f.read_text(encoding="utf8"))
        if r.get("label") == selector or folder.name == selector:
            yield r


def report(data):
    for row in data:
        a, b = row["before"], row["after"]
        print(
            row["scene"],
            row["protocol"],
            "complete",
            str(a["valid"]) + "/" + str(a["n"]),
            "->",
            str(b["valid"]) + "/" + str(b["n"]),
        )
        if a["no_input"] or b["no_input"]:
            print("input not delivered", a["no_input"], "->", b["no_input"])
        if a.get("tail_unresolved") or b.get("tail_unresolved"):
            print("unresolved tail", a["tail_unresolved"], "->", b["tail_unresolved"])
        print("metric                 median (MAD)    ->    median (MAD)       change")
        for key, v in row["changes"].items():

            def desc(t):
                u = t["metrics"][key]
                return f"{u['median']:8.2f} ({u['mad']:6.2f})"

            diff = "     n/a" if v["pct"] is None else f"{v['pct']:+7.1f}%"
            print(f"{key:22} {desc(a)} -> {desc(b)}   {diff} {v['flag']}")
    print(
        "few = under three samples, spread = shift within twice the larger MAD. No significance claim."
    )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("root", type=Path)
    p.add_argument("before")
    p.add_argument("after")
    p.add_argument("--json", action="store_true")
    a = p.parse_args()
    if a.before == a.after:
        p.error("Specify different labels or run IDs.")
    data = compare(list(items(a.root, a.before)), list(items(a.root, a.after)))
    if a.json:
        print(json.dumps(data, indent=2))
    else:
        report(data)


if __name__ == "__main__":
    main()
