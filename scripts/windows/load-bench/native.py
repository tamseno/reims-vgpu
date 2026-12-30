"""Run the same guest workload locally on a Tahoe desktop. No QMP or VM is needed."""

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess as sp
import sys
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def execute(n, load):
    from engine import measure, readset, renderer
    from fixtures import group
    from pressure import Pressure

    ix, expected = readset("finder", 96, 18)
    pid = renderer()
    icons = []
    repeat = []
    for i in range(n):
        with group(ix) as (folder, paths), Pressure(load) as pressure:
            pair = []
            for name in ("first", "repeat"):
                r = measure(paths, 4, 96, "finder", expected, pid)
                if not r["verified"]:
                    raise RuntimeError("reference mismatch")
                pair.append(
                    dict(
                        phase=name,
                        agent_ms=sum(r["cpu"][:2]) / 1e6,
                        **{
                            k: r[k]
                            for k in (
                                "first",
                                "p50",
                                "p95",
                                "last",
                                "maxgap",
                                "verified",
                            )
                        },
                    )
                )
            icons.append(pair[0]["last"])
            repeat.append(pair[1]["last"])
        print(
            json.dumps(
                dict(type="icons", round=i + 1, readers=pressure.result, samples=pair)
            )
        )
    rows = []
    with sp.Popen(
        ["python3", "-u", "catalog.py"], text=True, stdin=sp.PIPE, stdout=sp.PIPE
    ) as sub:

        def call(x):
            print(json.dumps(x), file=sub.stdin, flush=True)
            return json.loads(sub.stdout.readline())

        if json.loads(sub.stdout.readline()) != "ready":
            raise RuntimeError("reference")
        try:
            for i in range(n):
                policies = ["utility", "normal"] if i % 2 else ["normal", "utility"]
                for policy in policies:
                    if call(dict(policy=policy, load=load)) != "go":
                        raise RuntimeError("protocol")
                    r = call("run")
                    reader = json.loads(sub.stdout.readline())
                    if not r["verified"] or not r["disk_observed"]:
                        raise RuntimeError("image or read mismatch")
                    row = dict(
                        policy=policy,
                        round=i + 1,
                        readers=reader,
                        **{
                            k: r[k]
                            for k in (
                                "first",
                                "p50",
                                "last",
                                "maxgap",
                                "verified",
                                "io_ms",
                                "decode_ms",
                                "bytes",
                            )
                        },
                    )
                    print(json.dumps(dict(type="media", **row)))
                    rows.append(row)
        finally:
            if sub.poll() is None:
                print('"quit"', file=sub.stdin, flush=True)
                sub.stdin.close()
                sub.wait(timeout=15)
    if sub.returncode:
        raise RuntimeError("catalog exit")
    print(
        json.dumps(
            dict(
                type="summary",
                architecture=platform.machine(),
                system=platform.mac_ver()[0],
                load=load,
                n=n,
                first=statistics.median(icons),
                repeat=statistics.median(repeat),
                foreground=statistics.median(
                    r["last"] for r in rows if r["policy"] == "normal"
                ),
                utility=statistics.median(
                    r["last"] for r in rows if r["policy"] == "utility"
                ),
            )
        )
    )


def main(args):
    if (
        platform.system() != "Darwin"
        or os.getuid() == 0
        or os.stat("/dev/console").st_uid != os.getuid()
    ):
        raise RuntimeError("requires a logged-in, non-root macOS user")
    if not platform.mac_ver()[0].startswith("26."):
        raise RuntimeError("requires macOS Tahoe 26")
    cache = os.environ.get("LOAD_SCCACHE") or shutil.which("sccache")
    if not cache or not Path(cache).is_file():
        raise RuntimeError("install sccache first")
    folder = Path(
        sp.check_output(
            ["mktemp", "-d", "/Users/Shared/reims-load-XXXXXXXXXX"], text=True
        ).strip()
    )
    if (
        folder.resolve() != folder
        or folder.parent != Path("/Users/Shared")
        or not folder.name.startswith("reims-load-")
    ):
        raise ValueError("workspace")
    marker = uuid.uuid4().hex
    (folder / ".load-guard").write_text(marker)
    prior = Path.cwd()
    os.chdir(folder)
    sys.path.insert(0, str(folder))
    try:
        for name in [
            "engine.py",
            "pressure.py",
            "fixtures.py",
            "catalog.py",
            "build.sh",
            "Cards.mm",
            "Grid.mm",
            "Pressure.mm",
            "Cell.mm",
        ]:
            shutil.copyfile(ROOT / name, folder / name)
        for target in ["Cell", "Grid", "Cards", "Pressure"]:
            sp.run(
                ["/bin/bash", "build.sh", target],
                env=dict(os.environ, LOAD_SCCACHE=cache),
                timeout=90,
                check=True,
                stdout=sys.stderr,
            )
        sp.run(["./Pressure", "stage"], check=True, timeout=12)
        sp.run(["./Cards", "stage"], check=True, timeout=12)
        from engine import calibrate

        print(json.dumps(calibrate("finder", 96)), file=sys.stderr)
        execute(args.rounds, args.load)
        from fixtures import sweep

        if sweep()["remaining"]:
            raise RuntimeError("test registration cleanup")
    finally:
        os.chdir(prior)
        if folder.resolve() != folder or (folder / ".load-guard").read_text() != marker:
            raise RuntimeError("changed lab")
        shutil.rmtree(folder)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--rounds", type=int, choices=range(1, 16), default=3)
    parser.add_argument(
        "--load",
        choices=("idle", "utility", "equal", "read", "login"),
        default="utility",
    )
    main(parser.parse_args())
