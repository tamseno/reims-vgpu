"""Per-slot first/repeat tests, using temporary bundle identities on the logged-in Mac."""

import ctypes as c
import hashlib
import json
import math
import os
import platform
import struct
import subprocess as sp
import sys
import time

from fixtures import base, group, sources, sweep
from pressure import Pressure

clock = time.perf_counter
lib = c.CDLL("/usr/lib/libproc.dylib")


def renderer():
    result = sp.run(
        ["pgrep", "-u", str(os.getuid()), "-x", "iconservicesagent"],
        stdout=sp.PIPE,
        stderr=sp.DEVNULL,
    )
    if result.returncode != 0 or len(result.stdout.splitlines()) != 1:
        raise RuntimeError("expected one user IconServices renderer")
    return int(result.stdout)


def stat(pid):
    usage = (c.c_uint64 * 20)()
    task = c.create_string_buffer(96)
    if (
        lib.proc_pid_rusage(pid, 2, c.byref(usage))
        or lib.proc_pidinfo(pid, 4, 0, c.byref(task), 96) != 96
    ):
        raise RuntimeError("renderer changed during test")
    info = struct.unpack("6Q12i", task.raw)
    return [
        usage[2],
        usage[3],
        usage[6],
        usage[18],
        usage[19],
        info[7],
        info[10],
        info[11],
        info[12],
        info[13],
        info[14],
    ]


def diff(start, pid):
    return [a - b for a, b in zip(stat(pid), start)]


def grid(paths, lanes, size, api):
    p = sp.run(
        ["./Grid", str(lanes), str(size), api],
        input=json.dumps(list(map(str, paths))).encode(),
        capture_output=True,
        timeout=32,
    )
    if p.returncode:
        raise RuntimeError("Grid exit %d" % p.returncode)
    data = json.loads(p.stdout)
    if len(data["items"]) != len(paths):
        raise ValueError("short result")
    return data


def fingerprint(paths, lanes, size, api):
    a = grid(paths, lanes, size, api)
    return [item[5] if item[4] > size * size // 10 else None for item in a["items"]]


def version():
    key = [
        platform.mac_ver()[0],
        os.uname().release,
        [(p.name, p.stat().st_ino, p.stat().st_mtime_ns) for p in sources],
        hashlib.sha256((base / "Grid").read_bytes()).hexdigest(),
        hashlib.sha256((base / "fixtures.py").read_bytes()).hexdigest(),
    ]
    return hashlib.sha256(json.dumps(key).encode()).hexdigest()


def config(api, sz):
    if api not in ("finder", "workspace") or not 32 <= sz <= 256:
        raise ValueError("mode")
    return base / ("grid-%s-%d.json" % (api, sz))


def calibrate(api, sz):
    path = config(api, sz)
    n = min(64, len(sources))
    before = clock()
    ref = fingerprint(sources[:n], 1, sz, api)
    indices = [i for i in range(n) if ref[i] and ref.count(ref[i]) == 1]
    # Cross-check different identities against original system artwork, in slot order.
    for lanes in [1, 4, 4]:
        with group(indices) as (_, paths):
            results = fingerprint(paths, lanes, sz, api)
        indices = [
            i for i, actual in zip(indices, results) if actual and ref[i] == actual
        ]
        if len(indices) < 2:
            raise RuntimeError("no unambiguous templates")
    expected = [ref[i] for i in indices]
    if len(set(expected)) != len(indices):
        raise RuntimeError("duplicate artwork")
    save = dict(indices=indices, expected=expected, version=version())
    path.write_text(json.dumps(save))
    return dict(
        api=api, eligible=len(indices), source=n, seconds=round(clock() - before, 2)
    )


def readset(api, sz, n):
    path = config(api, sz)
    if not path.exists():
        raise RuntimeError("needs calibration")
    state = json.loads(path.read_text())
    if state["version"] != version():
        raise RuntimeError("stale calibration")
    ix, expected = state["indices"][:n], state["expected"][:n]
    if n != len(ix) or n != len(expected) or len(set(expected)) != n:
        raise RuntimeError("not enough verified icons")
    return ix, expected


def written():
    # Aggregate directory stat only. This diagnostic includes unrelated users
    # of IconServices, so it never substitutes for pixel verification.
    try:
        return os.stat("/Library/Caches/com.apple.iconservices.store").st_nlink
    except OSError:
        return None


def measure(paths, lanes, sz, api, expected, pid):
    count = written()
    start = stat(pid)
    t = clock()
    g = grid(paths, lanes, sz, api)
    elapsed = round((clock() - t) * 1000, 3)
    usage = diff(start, pid)
    hashes = [x[5] for x in g["items"]]
    invalid = [
        i
        for i, (x, h) in enumerate(zip(g["items"], expected))
        if x[5] != h
        or x[4] <= sz * sz // 10
        or not (0 <= x[0] <= x[1] <= x[2] <= x[3] <= g["group"])
    ]
    items = [a[:4] for a in g["items"]]
    done = sorted(x[3] for x in items)
    n = len(done)
    return dict(
        group=g["group"],
        scale=g["scale"],
        wall=elapsed,
        cpu=usage,
        entries_before=count,
        entries_after=written(),
        first=done[0],
        p10=done[math.ceil(0.1 * n) - 1],
        p50=done[math.ceil(0.5 * n) - 1],
        p95=done[math.ceil(0.95 * n) - 1],
        last=done[-1],
        maxgap=round(max(b - a for a, b in zip(done, done[1:])), 3),
        items=items,
        verified=not invalid,
        different=invalid,
        unique=len(set(hashes)),
    )


def send(x):
    print(json.dumps(x, separators=(",", ":")), flush=True)


def listen():
    pid = renderer()
    send("ready")
    for row in sys.stdin:
        req = json.loads(row)
        if req == "quit":
            return
        if req == "sweep":
            send(sweep())
            continue
        n, lanes, sz, api = (req[x] for x in ["n", "lanes", "size", "api"])
        if not (2 <= n <= 64 and 1 <= lanes <= 12):
            raise ValueError("range")
        ix, expected = readset(api, sz, n)
        t0 = clock()
        with group(ix) as (root, paths), Pressure(req["load"]) as load:
            send(dict(preparation=round(1000 * (clock() - t0), 3), nonce=root.name[6:]))
            for phase in ("first", "repeat", "delayed"):
                line = sys.stdin.readline()
                if not line:
                    return
                choice = json.loads(line)
                if phase == "delayed" and choice == "finish":
                    break
                if choice != phase:
                    raise ValueError("phase")
                send(measure(paths, lanes, sz, api, expected, pid))
        send(dict(clean=True, load=load.result))


if __name__ == "__main__":
    if len(sys.argv) == 3:
        send(calibrate(sys.argv[1], int(sys.argv[2])))
    else:
        listen()
