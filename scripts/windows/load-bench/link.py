"""Transport for the local, guarded bench VM. Never use a password or persist SSH output."""

import json
import os
import re
import subprocess
from collections import Counter
from pathlib import Path

if not __debug__:
    raise RuntimeError("Assertions must be enabled")


def ssh(command, lab=True):
    user = os.environ.get("W8ACCOUNT", os.environ.get("USERNAME", "").lower())
    if not re.fullmatch(r"[a-zA-Z][a-zA-Z0-9_-]{0,31}", user):
        raise ValueError("account")
    key = os.environ.get("W8KEY", str(Path.home() / ".ssh/id_ed25519"))
    if lab:
        base = os.environ["W8GUESTLAB"]
        if not re.fullmatch("/Users/Shared/reims-load-[0-9A-Za-z]{10}", base):
            raise RuntimeError("guest path")
        command = (
            "set -eu; cd "
            + base
            + '; test "$(pwd -P)" = '
            + base
            + "; test -f .load-guard; "
            + command
        )
    return [
        "ssh",
        "-i",
        key,
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "ServerAliveInterval=4",
        "-o",
        "ServerAliveCountMax=2",
        "-p",
        "2223",
        user + "@127.0.0.1",
        command,
    ]


class Channel:
    def __init__(self, command, lab=True):
        self.proc = subprocess.Popen(
            ssh(command, lab), stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )

    def send(self, value):
        self.proc.stdin.write(json.dumps(value, separators=(",", ":")).encode() + b"\n")
        self.proc.stdin.flush()

    def read(self):
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError("guest probe ended unexpectedly")
        return json.loads(line)

    def ask(self, value):
        self.send(value)
        return self.read()

    def __enter__(self):
        return self

    def __exit__(self, kind, value, trace):
        try:
            if self.proc.poll() is None:
                if not kind:
                    self.send("quit")
                self.proc.stdin.close()
        except (OSError, BrokenPipeError):
            pass
        self.proc.stdout.read()
        status = self.proc.wait(timeout=15)
        if status and not kind:
            raise RuntimeError("guest probe exit " + str(status))


def delta(start, end):
    return {k: v - start.get(k, 0) for k, v in end.items() if v != start.get(k, 0)}


def summarize(before, after, q, counts):
    disk = delta(before[1], after[1])
    group = Counter()
    cycles = Counter()
    for key, value in delta(before[2], after[2]).items():
        if key not in before[2]:
            continue
        name = q.tids.get(key, "?")
        name = (
            "vcpu"
            if name.startswith("CPU ")
            else name.split("-0x")[0].replace("reims-vgpu.", "")
        )
        group[name] += round(value * 1000, 3)
        cycles[name] += after[4].get(key, 0) - before[4].get(key, 0)
    u, s, i = [y - x for x, y in zip(before[3], after[3])]
    return dict(
        io=disk,
        threads=group,
        cycles=cycles,
        counts=counts,
        host_pct=round(100 * (u + s) / max(0.01, u + s + i), 2),
        interval=round((after[0] - before[0]) * 1000, 3),
    )


def outfile(label, suffix=".json"):
    if not re.fullmatch("[A-Za-z0-9_-]{1,72}", label):
        raise ValueError("label")
    out = Path(os.environ.get("W8RESULTS", Path(__file__).resolve().parent))
    out.mkdir(exist_ok=True)
    dest = out / (label + suffix)
    if dest.exists():
        raise RuntimeError("result already exists")
    return dest
