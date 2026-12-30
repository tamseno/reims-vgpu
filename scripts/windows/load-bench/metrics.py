import ctypes as c
import json
import os
import re
import struct
import time
from pathlib import Path

import psutil


class QMP:
    def __init__(self):
        self.proc = psutil.Process(int(os.environ["W8TARGET"]))
        assert self.proc.pid != 16344
        assert (
            Path(self.proc.exe()).resolve()
            == (
                Path(os.environ["W8RUNTIME"]) / "qemu/bin/qemu-system-x86_64.exe"
            ).resolve()
        )
        assert (
            len(self.proc.cpu_affinity()) == 32
            and self.proc.nice() == psutil.NORMAL_PRIORITY_CLASS
        )
        self.log = Path(os.environ["W8LOG"])
        q = os.environ["W8QMP"].encode()
        assert len(q) < 108
        self.w = c.WinDLL("Ws2_32")
        self.w.socket.restype = c.c_size_t
        self.s = c.c_size_t(self.w.socket(1, 1, 0))
        for arg in (4101, 4102):
            assert self.w.setsockopt(self.s, 65535, arg, c.byref(c.c_int(3000)), 4) == 0
        assert self.w.connect(self.s, struct.pack("H108s", 1, q), 110) == 0, (
            self.w.WSAGetLastError()
        )
        self.buf = b""
        assert "QMP" in self.line()
        self.cmd("qmp_capabilities")
        self.threads()

    def threads(self):
        k = c.WinDLL("kernel32", use_last_error=True)
        k.OpenThread.restype = c.c_void_p
        self.tids = {}
        self.handles = {}
        self.api = k
        for t in self.proc.threads():
            h = c.c_void_p(k.OpenThread(0x800, False, t.id))
            if h:
                try:
                    desc = c.c_wchar_p()
                    if (
                        k.GetProcessIdOfThread(h) == self.proc.pid
                        and k.GetThreadDescription(h, c.byref(desc)) >= 0
                    ):
                        self.tids[t.id] = desc.value or "other"
                        k.LocalFree(desc)
                        self.handles[t.id] = h
                finally:
                    if t.id not in self.handles:
                        k.CloseHandle(h)

    def line(self):
        while b"\n" not in self.buf:
            s = c.create_string_buffer(65536)
            size = self.w.recv(self.s, s, len(s), 0)
            if size < 1:
                raise IOError(self.w.WSAGetLastError())
            self.buf += s.raw[:size]
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line)

    def cmd(self, name, **args):
        b = json.dumps(dict(execute=name, arguments=args)).encode() + b"\r\n"
        assert self.w.send(self.s, b, len(b), 0) == len(b)
        while True:
            resp = self.line()
            if "event" not in resp:
                break
        if "error" in resp:
            raise Exception(resp["error"]["desc"])
        return resp["return"]

    def stats(self):
        # The synchronous qom-set only emits cumulative counters when they changed.
        # Scan everything since our own previous read, including timer-driven updates.
        self.cmd(
            "qom-set",
            path="/machine/peripheral/gfx",
            property="x-write-counts",
            value=True,
        )
        with self.log.open("rb") as f:
            end = f.seek(0, 2)
            start = getattr(self, "offset", max(0, end - 2 * 1024 * 1024))
            if start > end:
                raise IOError("log rotated")
            f.seek(start)
            lines = f.read(end - start)
        upto = lines.rfind(b"\n") + 1
        self.offset = start + upto
        for line in reversed(lines[:upto].splitlines()):
            if b"reims-vgpu: counts: " in line:
                self.latest = {
                    k: int(v)
                    for k, v in re.findall(r"([\w.-]+) (\d+)(?:,|\s*$)", line.decode())
                }
                break
        if not getattr(self, "latest", None):
            raise IOError("missing x-write-counts")
        return self.latest

    def load(self):
        rd = next(
            d["stats"] for d in self.cmd("query-blockstats") if d["device"] == "disk"
        )
        disk = {
            k: v
            for k, v in rd.items()
            if k.startswith(("rd_", "wr_", "flush_", "failed_", "invalid_"))
            and isinstance(v, int)
        }
        th = {}
        cycles = {}
        v = (c.c_uint64 * 5)()
        a, b, k, u, y = [c.byref(v, x * 8) for x in range(5)]
        times, ticks = self.api.GetThreadTimes, self.api.QueryThreadCycleTime
        for tid, h in self.handles.items():
            if times(h, a, b, k, u):
                th[tid] = (v[2] + v[3]) / 1e7
            if ticks(h, y):
                cycles[tid] = v[4]
        syscpu = psutil.cpu_times()
        # Account for work by short-lived threads, including workers that
        # exited between snapshots. GetThreadTimes alone can miss a whole
        # burst when it falls between Windows' CPU accounting ticks.
        self.api.OpenProcess.restype = c.c_void_p
        process = c.c_void_p(self.api.OpenProcess(0x1000, False, self.proc.pid))
        if not process:
            raise c.WinError(c.get_last_error())
        try:
            if not self.api.QueryProcessCycleTime(process, y):
                raise c.WinError(c.get_last_error())
            if not self.api.GetProcessTimes(process, a, b, k, u):
                raise c.WinError(c.get_last_error())
        finally:
            self.api.CloseHandle(process)
        return [
            time.perf_counter(),
            disk,
            th,
            [syscpu.user, syscpu.system, syscpu.idle],
            cycles,
            v[4],
            (v[2] + v[3]) / 1e7,
        ]

    def close(self):
        for h in self.handles.values():
            self.api.CloseHandle(h)
        self.handles.clear()
        self.w.closesocket(self.s)
