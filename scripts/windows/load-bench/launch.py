"""One entry point. The host wrapper verifies the target and holds an exclusive lab lock."""

import argparse
import json
import os
import time
from pathlib import Path
from statistics import median

import stage
from analyze import protocol, valid_label


def run(args):
    if args.test == "clean":
        stage.clean()
        return
    if args.test == "setup":
        stage.setup()
        return
    if args.test not in ("store", "quick"):
        stage.ready()
    t = time.perf_counter()
    output = Path(os.environ["W8RESULTS"])
    output.mkdir(exist_ok=False)
    print("Results:", output)
    label = os.environ["W8LABEL"]
    if not valid_label(label):
        raise ValueError("invalid run label")
    result = dict(label=label, protocol=protocol())
    if args.test in ("store", "quick", "verify", "all"):
        import store

        result["store"] = store.run("store", 15)
    if args.test in ("verify", "all", "feed"):
        import feed

        result["catalog"] = feed.run("feed", args.load, args.pace)
    if args.test in ("assets", "all", "icons"):
        import pulse

        rows = pulse.run("icons", args.rounds, n=18, api=args.api, load=args.load)
        result["icons"] = pulse.report(rows, quiet=True)
    if args.test in ("assets", "all", "media"):
        import media

        rows = media.run("media", args.rounds, args.load)
        for policy in ("normal", "utility"):
            result["media_" + policy] = {
                k: round(median(r[k] for r in rows if r["policy"] == policy), 2)
                for k in ("first", "p50", "last", "maxgap", "io_ms", "decode_ms")
            }
    if args.test in ("visual", "all"):
        import vision

        modes = ["none", "prepare", "prepare", "none"]
        rows = vision.run("finder", modes, args.load)
        result["visual_sequence"] = modes
        for mode in ("none", "prepare"):
            result["visual_" + mode] = {
                k: round(median(r[k] for r in rows if r["mode"] == mode), 2)
                for k in (
                    "finder_window",
                    "first",
                    "p50",
                    "last",
                    "last_lower",
                    "last_upper",
                    "total",
                    "batch_span",
                    "prepare_ms",
                    "batches",
                )
            }
            result["visual_" + mode]["fine_samples"] = sum(
                r["time_resolved"] for r in rows if r["mode"] == mode
            )
    if args.test in ("motion", "all"):
        import motion

        result["motion_sequence"] = [args.load, "idle", "idle", args.load]
        motion.run("motion", result["motion_sequence"])
    elapsed = round(time.perf_counter() - t, 2)
    result.update(test=args.test, seconds=elapsed)
    if args.test not in ("store", "quick"):
        result["load"] = args.load
    if "catalog" in result:
        result["pace"] = args.pace
    if "icons" in result:
        result["api"] = args.api
    if args.test in ("assets", "icons", "media", "all"):
        result["rounds"] = args.rounds
    (output / "summary.json").write_text(
        json.dumps(result, indent=2) + "\n", encoding="utf-8"
    )
    print("Overall", elapsed, "s", label, output.name, flush=True)
    if any(not result[k]["route_ok"] for k in ("store", "catalog") if k in result):
        raise SystemExit(43)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument(
        "test",
        choices=(
            "setup",
            "quick",
            "feed",
            "store",
            "verify",
            "assets",
            "icons",
            "media",
            "visual",
            "motion",
            "all",
            "clean",
        ),
    )
    p.add_argument("--pace", choices=("fast", "daily"), default="fast")
    p.add_argument("--rounds", type=int, choices=range(1, 16), default=3)
    p.add_argument(
        "--load",
        choices=("idle", "utility", "equal", "read", "login"),
        default="utility",
    )
    p.add_argument("--api", choices=("finder", "workspace"), default="finder")
    run(p.parse_args())
