"""Standalone, memory-only macOS probe. Reports coordinates and counters only."""

import ctypes as c
import json
import os
import struct
import subprocess as sp
import sys
import time

cg = c.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
ptr = c.c_void_p


def func(name, restype, *args):
    f = getattr(cg, name)
    f.argtypes = args
    f.restype = restype
    return f


release = func("CFRelease", None, ptr)
copywins = func("CGWindowListCopyWindowInfo", ptr, c.c_uint32, c.c_uint32)
at = func("CFArrayGetValueAtIndex", ptr, ptr, c.c_long)
count = func("CFArrayGetCount", c.c_long, ptr)
get = func("CFDictionaryGetValue", ptr, ptr, ptr)
number = func("CFNumberGetValue", c.c_bool, ptr, c.c_int, ptr)
rect = func("CGRectMakeWithDictionaryRepresentation", c.c_bool, ptr, ptr)
display = func("CGMainDisplayID", c.c_uint32)()
width = func("CGDisplayPixelsWide", c.c_size_t, c.c_uint32)(display)
height = func("CGDisplayPixelsHigh", c.c_size_t, c.c_uint32)(display)
kpid, klayer, kid, krect = [
    ptr.in_dll(cg, "kCGWindow" + v) for v in ("OwnerPID", "Layer", "Number", "Bounds")
]
finder = int(sp.check_output(["pgrep", "-x", "-u", str(os.getuid()), "Finder"]).strip())


def windows(owner=None):
    ref = copywins(17, 0)
    if not ref:
        raise RuntimeError("no display")
    result = []
    try:
        val = c.c_int()
        bounds = (c.c_double * 4)()

        def integer(obj, key):
            if not number(get(obj, key), 3, c.byref(val)):
                raise RuntimeError("window info")
            return val.value

        for index in range(count(ref)):
            row = at(ref, index)
            if integer(row, klayer) != 0:
                continue
            if not rect(get(row, krect), bounds):
                continue
            if bounds[2] < 170 or bounds[3] < 95:
                continue
            result.append(
                [
                    integer(row, kpid) == (owner if owner else finder),
                    integer(row, kid),
                    *map(int, bounds),
                ]
            )
    finally:
        release(ref)
    return result


def now():
    return time.clock_gettime(time.CLOCK_MONOTONIC_RAW)


def send(o):
    print(json.dumps(o, separators=(",", ":")), flush=True)


def ask():
    line = sys.stdin.readline()
    if not line:
        raise EOFError()
    return json.loads(line)


def stat(pid):
    usage = (c.c_uint64 * 20)()
    if lib.proc_pid_rusage(pid, 2, c.byref(usage)):
        raise RuntimeError("App Store exited")
    return [usage[2], usage[3], usage[6], usage[18], usage[19]]


lib = c.CDLL("/usr/lib/libproc.dylib")
system = c.CDLL(None)


def network():
    head = ptr()
    if system.getifaddrs(c.byref(head)):
        return []
    try:
        a = head.value
        x = y = 0
        while a:
            next_, name, flags, addr, mask, dst, data = struct.unpack(
                "@QQI4xQQQQ", c.string_at(a, 56)
            )
            if (
                data
                and addr
                and c.string_at(addr, 2)[1] == 18
                and c.string_at(name).startswith(b"en")
            ):
                ib, ob = struct.unpack("II", c.string_at(data + 40, 8))
                x += ib
                y += ob
            a = next_
        return [x, y]
    finally:
        system.freeifaddrs(head)


def configuration():
    key = "debug.lowpri_throttle_tier{}_io_period_ssd_msecs"
    tiers = sp.check_output(
        ["/usr/sbin/sysctl", "-n", *(key.format(i) for i in (1, 2, 3))], timeout=4
    ).split()
    mode = func("CGDisplayCopyDisplayMode", ptr, c.c_uint32)(display)
    if not mode:
        raise RuntimeError("no display")
    try:
        physical = [
            func("CGDisplayModeGetPixel" + k, c.c_size_t, ptr)(mode)
            for k in ("Width", "Height")
        ]
        refresh = func("CGDisplayModeGetRefreshRate", c.c_double, ptr)(mode)
        if physical != [3840, 2160]:
            raise RuntimeError("requires the calibrated 4K mode")
    finally:
        release(mode)
    return dict(
        periods_ms=list(map(int, tiers)),
        physical=physical,
        refresh=round(refresh, 2),
        os_version=os.uname().release,
        boot_age_s=round(now()),
    )


def identify():
    p = sp.run(
        ["pgrep", "-x", "-u", str(os.getuid()), "App Store"],
        capture_output=True,
        timeout=3,
    )
    if p.returncode == 1:
        return None
    if p.returncode or len(p.stdout.splitlines()) != 1:
        raise RuntimeError("process identity")
    return int(p.stdout)


def front():
    p = sp.run(
        [
            "osascript",
            "-l",
            "JavaScript",
            "-e",
            'ObjC.import("AppKit");$.NSWorkspace.sharedWorkspace.frontmostApplication.bundleIdentifier.js==="com.apple.AppStore"',
        ],
        capture_output=True,
        timeout=3,
        text=True,
        check=True,
    )
    return p.stdout.strip() == "true"


def close_if_active(pid):
    script = (
        'ObjC.import("AppKit");'
        "const app=$.NSWorkspace.sharedWorkspace.frontmostApplication;"
        "app.processIdentifier==="
        + str(int(pid))
        + ' && app.bundleIdentifier.js==="com.apple.AppStore" && app.terminate'
    )
    p = sp.run(
        ["/usr/bin/osascript", "-l", "JavaScript", "-e", script],
        capture_output=True,
        timeout=4,
        check=True,
        text=True,
    )
    return p.stdout.strip() == "true"


def run():
    if (
        os.getuid() == 0
        or os.uname().machine != "x86_64"
        or not os.uname().release.startswith("25.")
        or windows()
        or identify()
        or os.stat("/dev/console").st_uid != os.getuid()
    ):
        raise RuntimeError(
            "run only with the test account signed in and the App Store closed"
        )
    count = func("CGEventSourceCounterForEventType", c.c_uint32, c.c_int, c.c_uint32)
    send(dict(logical=[width, height], config=configuration()))
    cmd = ask()
    while cmd == "sync":
        send(now())
        cmd = ask()
    if cmd != "start" or windows() or identify():
        raise RuntimeError("desktop changed")
    base = network()
    t0 = now()
    sp.run(
        ["/usr/bin/open", "/System/Applications/App Store.app"],
        capture_output=True,
        check=True,
        timeout=8,
    )
    view = []
    pid = None
    while now() - t0 < 8:
        pid = pid or identify()
        view = windows(pid) if pid else []
        if view and view[0][0]:
            break
        time.sleep(0.025)
    if not pid or len(view) != 1 or not view[0][0]:
        raise RuntimeError("App Store did not open alone")
    wid = view[0][1]
    t1 = now()

    def check():
        w = windows(pid)
        if len(w) != 1 or not w[0][0] or w[0][1] != wid:
            raise RuntimeError("App Store window changed, no further input")
        return w[0]

    send(dict(t0=t0, shell=t1, window=check()))

    def stats():
        return [(a - b) & 0xFFFFFFFF for a, b in zip(network(), base)]

    marker = 0
    while True:
        cmd = ask()
        if cmd == "sync":
            send(now())
        elif cmd == "front":
            if not front():
                raise RuntimeError("App Store is not frontmost")
            send(check())
        elif cmd == "mark":
            marker = count(0, 22)
            send(dict(window=check(), at=now()))
        elif cmd == "sample":
            send(
                dict(
                    window=check(),
                    at=now(),
                    stats=stat(pid),
                    nic=stats(),
                    events=(count(0, 22) - marker) & 0xFFFFFFFF,
                )
            )
        elif cmd == "closing":
            if not (identify() == pid and check()[0] and close_if_active(pid)):
                raise RuntimeError("no longer the active test window")
            send(True)
        elif cmd == "closed":
            deadline = now() + 3.5
            while now() < deadline and identify() == pid:
                time.sleep(0.10)
            send(identify() != pid)
        elif cmd == "quit":
            return
        else:
            raise RuntimeError("command")


if __name__ == "__main__":
    run()
