"""Runs only inside the isolated, logged-in test account."""

import base64
import hashlib
import json
import os
import subprocess as sp
import sys
import time
import zlib

from engine import diff, readset, renderer, send, stat, written
from fixtures import group, sources, sweep
from pressure import Pressure
from storeguest import height, width, windows

clock = time.perf_counter


def sample(ix, expected):
    # Never send filenames. The uncompressed bytes exist only in process memory.
    paths = [sources[i] for i in ix]
    p = sp.run(
        ["./Grid", "1", "96", "finder"],
        input=json.dumps(list(map(str, paths))).encode(),
        env=dict(os.environ, GRID_SAMPLE="1"),
        capture_output=True,
        timeout=20,
        check=True,
    )
    stride = 96 * 96 * 4
    if len(p.stdout) != stride * len(ix) or any(
        hashlib.sha256(p.stdout[j * stride : (j + 1) * stride]).hexdigest() != ref
        for j, ref in enumerate(expected)
    ):
        raise RuntimeError("reference changed, calibrate again")
    send(base64.b64encode(zlib.compress(p.stdout, 1)).decode())


def send_stage(t0, pid, before, c0, **extra):
    send(
        dict(
            start=t0,
            end=clock(),
            cpu=diff(before, pid),
            entries_before=c0,
            entries_after=written(),
            **extra,
        )
    )


def test(root, paths, expected, mode):
    pid = renderer()
    if windows():
        raise RuntimeError("close visible guest applications first")
    send("ready")
    if sys.stdin.readline().strip() != '"prepare"':
        return
    started = stat(pid)
    c0 = written()
    t0 = clock()
    prepared = 0
    if mode == "prepare":
        p = sp.run(
            ["/usr/bin/osascript", "-l", "JavaScript", "prepare.js", str(root)],
            timeout=10,
            check=True,
            capture_output=True,
            text=True,
        )
        prepared = int(p.stdout.strip().split(",")[0])
        if prepared != len(paths):
            raise RuntimeError("short prepare")
    elif mode == "read":
        for app in paths:
            for f in (app / "Contents/Resources").iterdir():
                with f.open("rb") as stream:
                    while stream.read(1024 * 256):
                        pass
    elif mode == "workspace":
        # This is only a control for warming a different descriptor.
        from engine import grid

        grid(paths, 4, 96, "workspace")
    elif mode != "none":
        raise ValueError("mode")
    send_stage(t0, pid, started, c0, prepared=prepared)
    if sys.stdin.readline().strip() != '"open"':
        return
    if windows():
        raise RuntimeError("guest desktop changed")
    started = stat(pid)
    c0 = written()
    t0 = clock()
    proc = sp.Popen(
        ["/usr/bin/open", str(root)],
        stdin=sp.DEVNULL,
        stdout=sp.DEVNULL,
        stderr=sp.DEVNULL,
    )
    send(t0)
    limit = clock() + 5
    while clock() < limit:
        win = windows()
        if win:
            break
        time.sleep(0.012)
    if len(win) != 1 or not win[0][0]:
        raise RuntimeError("expected one new Finder window")
    send([clock(), win[0]])
    if proc.wait(timeout=3):
        raise RuntimeError("cannot open Finder")
    for raw in sys.stdin:
        op = json.loads(raw)
        if op == "view":
            front = sp.run(
                [
                    "/usr/bin/osascript",
                    "-l",
                    "JavaScript",
                    "-e",
                    'ObjC.import("AppKit");$.NSWorkspace.sharedWorkspace.frontmostApplication.bundleIdentifier.js==="com.apple.finder"',
                ],
                timeout=3,
                check=True,
                capture_output=True,
                text=True,
            )
            send(windows() if front.stdout.strip() == "true" else [])
        elif op == "stop":
            send_stage(t0, pid, started, c0, windows=windows())
        elif op == "close":
            # Check the newly created window disappeared before removing the test group.
            deadline = clock() + 2.5
            while clock() < deadline and windows():
                time.sleep(0.018)
            if windows():
                raise RuntimeError("expected test window to close")
            return
        else:
            raise ValueError("operation")


def listen():
    if (
        not sys.stdin.isatty()
        and sp.check_output(["stat", "-f", "%u", "/dev/console"]).strip()
        != str(os.getuid()).encode()
    ):
        raise RuntimeError("no signed-in desktop")
    if windows():
        raise RuntimeError("bench requires an idle guest desktop")
    send([width, height])
    ix, expected = readset("finder", 96, 18)
    for line in sys.stdin:
        command = json.loads(line)
        if command == "quit":
            break
        if command == "time":
            send(clock())
        elif command == "view":
            send(windows())
        elif command == "sample":
            sample(ix, expected)
        elif command == "sweep":
            send(sweep())
        elif isinstance(command, dict) and command["mode"] in (
            "none",
            "read",
            "workspace",
            "prepare",
        ):
            with group(ix) as (root, paths), Pressure(command["load"]) as load:
                test(root, paths, expected, command["mode"])
            send(dict(clean=True, load=load.result))
        else:
            raise ValueError("command")


if __name__ == "__main__":
    listen()
