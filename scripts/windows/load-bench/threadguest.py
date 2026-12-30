"""Read timings only for a newly launched App Store owned by the console account."""

import ctypes as c
import json
import os
import select
import struct
import sys
import time

lib = c.CDLL("/usr/lib/libproc.dylib")
lib.proc_pidinfo.argtypes = [c.c_int, c.c_int, c.c_uint64, c.c_void_p, c.c_int]
lib.proc_pidinfo.restype = c.c_int
lib.proc_listpids.argtypes = [c.c_uint32, c.c_uint32, c.c_void_p, c.c_int]
lib.proc_listpids.restype = c.c_int
uid = os.getuid()


def now():
    return time.clock_gettime(time.CLOCK_MONOTONIC_RAW)


def owned_ids():
    ids = (c.c_int * 8192)()
    size = lib.proc_listpids(4, uid, c.byref(ids), c.sizeof(ids))
    if not 0 < size < c.sizeof(ids) or size % 4:
        raise RuntimeError("user process counters")
    return {v for v in ids[: size // 4] if v > 0}


def is_store(pid):
    s = c.create_string_buffer(64)
    return lib.proc_name(pid, s, len(s)) > 0 and s.value == b"App Store"


def sample(pid, keys):
    t = now()
    # Darwin libproc.h, sys/proc_info.h and sys/resource.h on x86_64.
    # RUSAGE_INFO_V4, PROC_PIDTASKINFO, PROC_PIDLISTTHREADS, PROC_PIDTHREADINFO.
    usage = (c.c_uint64 * 37)()
    task = c.create_string_buffer(96)
    if lib.proc_pid_rusage(pid, 4, c.byref(usage)) or not usage[10] or usage[11]:
        return None
    if lib.proc_pidinfo(pid, 4, 0, c.byref(task), 96) != 96:
        return None
    info = struct.unpack("6Q12i", task.raw)
    handles = (c.c_uint64 * 512)()
    size = lib.proc_pidinfo(pid, 6, 0, c.byref(handles), c.sizeof(handles))
    if size <= 0 or size >= c.sizeof(handles) or size % 8:
        return None
    rows = []
    thread = c.create_string_buffer(112)
    for handle in handles[: size // 8]:
        if handle and lib.proc_pidinfo(pid, 5, handle, c.byref(thread), 112) == 112:
            user, system, _, _, state = struct.unpack_from("2Q3i", thread.raw)
            if 1 <= state <= 5:
                rows.append([keys.setdefault(handle, len(keys)), user, system, state])
    return usage[10], dict(
        time=t,
        us=round((now() - t) * 1e6),
        cpu=usage[2] + usage[3],
        ready=usage[36],
        pageins=usage[6],
        reads=usage[18],
        faults=info[7],
        switches=info[14],
        thread_count=info[15],
        running=info[16],
        threads=rows,
    )


def watch():
    if (
        not uid
        or os.stat("/dev/console").st_uid != uid
        or os.uname().machine != "x86_64"
    ):
        raise RuntimeError("guest")
    old = owned_ids()
    if any(is_store(pid) for pid in old):
        raise RuntimeError("quit the App Store before the test")
    print('"ready"', flush=True)
    end = now() + 24.0
    rows = []
    keys = {}
    pid = None
    birth = None
    first = None
    while now() < end and not select.select([sys.stdin], [], [], 0)[0]:
        if pid is None:
            found = [v for v in owned_ids() - old if is_store(v)]
            if len(found) > 1:
                raise RuntimeError("ambiguous process")
            if not found:
                time.sleep(0.012)
                continue
            pid = found[0]
        reading = sample(pid, keys)
        if not reading:
            break
        stamp, item = reading
        if birth is None:
            birth = stamp
        if stamp != birth:
            break
        if not rows and item["thread_count"] == len(item["threads"]) == 1:
            first = item["threads"][0][0]
        rows.append(item)
        time.sleep(max(0.020, 0.100 - (now() - item["time"])))
    print(
        json.dumps(dict(rows=rows, initial_thread=first), separators=(",", ":")),
        flush=True,
    )


if __name__ == "__main__":
    watch()
