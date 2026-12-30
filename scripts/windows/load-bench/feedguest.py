"""A single guest process and a new, cache-bypassed input stream per sweep."""

import ctypes as c
import json
import subprocess as sp

from fixtures import guard
from pressure import Pressure
from storeguest import ask, configuration, func, height, now, send, width, windows


def run():
    guard()
    if windows():
        raise RuntimeError("Use an idle desktop")
    wheel = func("CGEventSourceCounterForEventType", c.c_uint32, c.c_int, c.c_uint32)
    send(dict(logical=[width, height], config=configuration()))
    cmd = ask()
    while cmd == "sync":
        send(now())
        cmd = ask()
    with Pressure(cmd["load"]) as pressure:
        send("ready")
        if ask() != "begin":
            return
        t0 = now()
        proc = sp.Popen(["./Feed", "run"], stdin=sp.PIPE, stdout=sp.PIPE)
        try:
            info = json.loads(proc.stdout.readline())
            if info["type"] != "ready":
                raise RuntimeError("catalog not ready")
            send(dict(t0=t0, ready=now(), meta=info))
            if ask() != "mark":
                raise ValueError("protocol")
            start = wheel(0, 22)
            send(now())
            if ask() != "settle":
                raise ValueError("protocol")
            ended = now()
            events = (wheel(0, 22) - start) & 0xFFFFFFFF
        except BaseException:
            proc.communicate(b"end\n", timeout=20)
            raise
    send("clear")
    try:
        if ask() != "end":
            raise ValueError("protocol")
    finally:
        data = proc.communicate(b"end\n", timeout=15)[0]
    if proc.returncode:
        raise RuntimeError("catalog process failed")
    feed = json.loads(data)
    feed.update(t0=t0, wheel_events=events, release=ended, pressure=pressure.result)
    send(feed)
    while True:
        cmd = ask()
        if cmd == "quit":
            return
        if cmd != "sync":
            raise RuntimeError("sync")
        send(now())


if __name__ == "__main__":
    run()
