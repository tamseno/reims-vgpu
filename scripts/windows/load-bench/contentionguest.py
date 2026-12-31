"""Run the staged animation at three CPU loads. Sent to the test guest over stdin."""

import json
import os
import select
import subprocess
import sys
import time


# Independent processes exercise guest scheduling without using a shared
# interpreter lock. A reader closing its pipe or the deadline stops each one.
WORKER = """
import os
import select
import time
import zlib

block = bytes(range(256)) * 1024
size = len(zlib.compress(block, 3))
until = time.monotonic() + 35
count = 0
active = False
print("ready", flush=True)
while time.monotonic() < until:
    if select.select([0], [], [], 0 if active else 0.25)[0]:
        request = os.read(0, 1)
        if not request:
            break
        if request == b"?":
            print(count, time.process_time_ns(), flush=True)
        elif request in (b"+", b"-"):
            active = request == b"+"
        else:
            raise ValueError("Unexpected workload command")
    elif active:
        if len(zlib.compress(block, 3)) != size:
            raise RuntimeError("Invalid workload result")
        count += 1
"""


def loads(cpus):
    if type(cpus) is not int or cpus < 2:
        raise ValueError("Use a guest with at least two CPUs")
    high = min(cpus, 16)
    return [0, high - 1, high, high, high - 1, 0]


def line(process):
    if not select.select([process.stdout], [], [], 5)[0]:
        raise TimeoutError("Guest worker did not respond")
    data = process.stdout.readline()
    if not data:
        raise RuntimeError("Guest worker exited")
    return data


def report(data):
    print(json.dumps(data, separators=(",", ":")), flush=True)


def set_load(workers, active):
    for i, worker in enumerate(workers):
        worker.stdin.write(b"+" if i < active else b"-")


def counters(workers):
    for worker in workers:
        worker.stdin.write(b"?")
    return [tuple(map(int, line(p).split())) for p in workers]


def main():
    from storeguest import windows

    if (
        os.getuid() == 0
        or os.getuid() != os.stat("/dev/console").st_uid
        or not os.path.isfile(".load-guard")
        or os.path.islink("Orbit")
        or not os.access("Orbit", os.X_OK)
        or windows()
    ):
        raise RuntimeError("Need the staged test account and an empty desktop")
    cpus = os.cpu_count()
    profile = loads(cpus)
    workers = []
    try:
        for _ in range(max(profile)):
            workers.append(
                subprocess.Popen(
                    [sys.executable, "-I", "-B", "-u", "-c", WORKER],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                    bufsize=0,
                )
            )
        if any(line(w).strip() != b"ready" for w in workers):
            raise RuntimeError("Guest CPU load unavailable")
        args = ["/usr/bin/caffeinate", "-d", "./Orbit", "1800", "400", "0"]
        with subprocess.Popen(
            args + ["74"] * len(profile),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        ) as orbit:
            ready = json.loads(orbit.stdout.readline())
            report(dict(ready, cpus=cpus, loads=profile))
            for index, n in enumerate(profile):
                if os.stat("/dev/console").st_uid != os.getuid():
                    raise RuntimeError("Desktop changed")
                set_load(workers, n)
                mark = json.loads(orbit.stdout.readline())
                if mark["type"] != "start" or mark["index"] != index:
                    raise RuntimeError("Guest segment out of order")
                report(mark)
                start = time.monotonic_ns()
                before = counters(workers)
                frame = json.loads(orbit.stdout.readline())
                report(frame)
                set_load(workers, 0)
                after = counters(workers)
                elapsed = time.monotonic_ns() - start
                work = [y[0] - x[0] for x, y in zip(before, after)]
                if any(k <= 0 for k in work[:n]) or any(work[n:]):
                    raise RuntimeError("Guest worker did not follow the load profile")
                report(
                    dict(
                        workers=n,
                        cpu_ns=sum(y[1] - x[1] for x, y in zip(before, after)),
                        elapsed_ns=elapsed,
                        blocks=sum(work),
                    )
                )
            if orbit.wait(timeout=6):
                raise RuntimeError("Guest animation failed")
    finally:
        for worker in workers:
            worker.stdin.close()
        for worker in workers:
            worker.wait(timeout=5)


if __name__ == "__main__":
    main()
