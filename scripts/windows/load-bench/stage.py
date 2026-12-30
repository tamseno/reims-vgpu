"""Stage or release a reusable, isolated guest lab. There is no resident service."""

import hashlib
import json
import os
import re
import subprocess as sp
import uuid
from pathlib import Path

from link import ssh

ROOT = Path(__file__).resolve().parent
STATE = Path(os.environ["W8STATE"])
CACHE = "sccache-v0.23.0-x86_64-apple-darwin.tar.gz"
SHA = "39bb185430daf7bb3fce6e1ddc5be4d97a1cb6824031818d29a1e10ebd1ebf37"
GUEST = [
    "fixtures.py",
    "engine.py",
    "catalog.py",
    "pressure.py",
    "prepare.js",
    "visionguest.py",
    "scene.py",
    "feedguest.py",
    "storeguest.py",
    "build.sh",
    "Cell.mm",
    "Grid.mm",
    "Cards.mm",
    "Pressure.mm",
    "Orbit.mm",
    "Feed.mm",
]
GUARD = r"""import json,os,sys,stat,re,pathlib
p=pathlib.Path.cwd()
marker=p/'.load-guard'
if (not re.fullmatch(r'/Users/Shared/reims-load-[A-Za-z0-9]{10}',str(p))
    or p!=p.resolve() or os.getuid()==0 or p.stat().st_uid!=os.getuid() or p.stat().st_mode&0o077
    or not marker.is_file() or marker.is_symlink() or marker.stat().st_uid!=os.getuid()
    or marker.read_text()!=sys.argv[1]):
    raise SystemExit('lab guard refused')
"""


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def shell(body, lab=True, incoming=None, timeout=60):
    r = sp.run(ssh(body, lab), input=incoming, capture_output=True, timeout=timeout)
    if r.returncode:
        msg = r.stderr.decode(errors="replace").strip().splitlines()
        safe = [
            line
            for line in msg
            if re.match(
                r"^(?:[a-zA-Z]+\.mm:\d+:\d+:|RuntimeError:|ValueError:|lab guard refused|needs |expected )",
                line,
            )
        ]
        raise RuntimeError(
            "guest exit %d %s" % (r.returncode, " ".join(safe[:3])[:420])
        )
    return r.stdout.decode().strip()


def guarded(key, work):
    if not re.fullmatch(r"[a-f0-9]{32}", key):
        raise ValueError("lab id")
    return shell("python3 - " + key, incoming=(GUARD + "\n" + work).encode())


def setup():
    cache = Path(os.environ["W8SCCACHE"])
    if not cache.is_file() or digest(cache) != SHA:
        raise RuntimeError("Expected the pinned x86_64 macOS sccache 0.23 archive")
    fingerprint = hashlib.sha256(
        "".join(digest(ROOT / p) for p in GUEST).encode()
    ).hexdigest()
    if STATE.exists():
        info = load()
        if info.get("fingerprint") == fingerprint:
            guarded(
                info["id"],
                'assert all((p/f).is_file() for f in ["Cards","Pressure","Grid","Cell","Orbit","Feed","grid-finder-96.json","grid-workspace-96.json"])',
            )
            return
        raise RuntimeError("Guest sources changed. Run Clean, then Setup.")
    tools = shell(
        'test "$(id -u)" -ne 0 && test "$(stat -f %u /dev/console)" = "$(id -u)" && test "$(uname -m)" = x86_64 && test -x /usr/bin/python3 && xcrun --find clang++ >/dev/null && echo ok',
        False,
    )
    if tools != "ok":
        raise RuntimeError(
            "expected an active Intel macOS desktop and command-line tools"
        )
    folder = shell("umask 077; mktemp -d /Users/Shared/reims-load-XXXXXXXXXX", False)
    if not re.fullmatch(r"/Users/Shared/reims-load-[A-Za-z0-9]{10}", folder):
        raise RuntimeError("guest directory")
    key = uuid.uuid4().hex
    shell(
        "set -eu; umask 077; cd "
        + folder
        + '; test "$(pwd -P)" = '
        + folder
        + '; printf "%s" '
        + key
        + " > .load-guard",
        False,
    )
    os.environ["W8GUESTLAB"] = folder
    info = dict(id=key, folder=folder)
    STATE.parent.mkdir(parents=True, exist_ok=True)
    with STATE.open("x", encoding="utf8") as f:
        json.dump(info, f)
    guarded(key, 'assert not list(p.glob("*.mm"))')
    files = [ROOT / n for n in GUEST] + [cache]
    if cache.name != CACHE:
        raise ValueError("archive name")
    args = ssh("", False)
    dest = args[-2] + ":" + folder + "/"
    opts = ["-P" if v == "-p" else v for v in args[1:-2] if v != "-T"]
    sp.run(["scp", "-q", *opts, *map(str, files), dest], check=True, timeout=45)
    manifest = "".join(digest(p) + "  " + p.name + "\n" for p in files)
    shell("shasum -a 256 -c - >/dev/null", incoming=manifest.encode())
    print("Verified guest sources and sccache", flush=True)
    shell("tar -xzf " + CACHE)
    for target in ["Cell", "Grid", "Pressure", "Cards", "Orbit", "Feed"]:
        print(shell("/bin/bash build.sh " + target), flush=True)
    print(shell("./Pressure stage; ./Cards stage; ./Feed stage"))
    shell("echo end | ./Feed run >/dev/null")
    for api in ["finder", "workspace"]:
        print(shell("python3 engine.py " + api + " 96", timeout=100), flush=True)
    print(shell("python3 fixtures.py"))
    info["fingerprint"] = fingerprint
    STATE.write_text(json.dumps(info), encoding="utf8")


def load():
    if not STATE.is_file() or STATE.is_symlink():
        raise RuntimeError("run Setup first")
    info = json.loads(STATE.read_text(encoding="utf8"))
    folder = info["folder"]
    if not re.fullmatch(r"/Users/Shared/reims-load-[A-Za-z0-9]{10}", folder):
        raise ValueError("invalid test folder")
    os.environ["W8GUESTLAB"] = folder
    return info


def ready():
    info = load()
    if "fingerprint" not in info:
        raise RuntimeError("incomplete installation, clean and retry")
    if (
        info["fingerprint"]
        != hashlib.sha256("".join(digest(ROOT / p) for p in GUEST).encode()).hexdigest()
    ):
        raise RuntimeError("Guest probe changed. Clean, then Setup.")
    guarded(
        info["id"],
        """if os.stat('/dev/console').st_uid!=os.getuid():raise RuntimeError('sign in to the test desktop')""",
    )


def clean():
    if not STATE.exists():
        return
    info = load()
    guarded(
        info["id"],
        """import shutil
if (p/'sc.sock').exists():
    import errno,socket
    if not stat.S_ISSOCK((p/'sc.sock').lstat().st_mode): raise RuntimeError('not a private socket')
    with socket.socket(socket.AF_UNIX) as probe:
        probe.settimeout(0.25)
        if probe.connect_ex(str(p/'sc.sock')) not in (errno.ECONNREFUSED,errno.ENOENT):
            raise RuntimeError('build still active')
if (p/'fixtures.py').exists():
    from fixtures import sweep,remove_abandoned
    remove_abandoned()
    if sweep()['remaining']:raise RuntimeError('remaining test registrations')
elif list(p.glob('group-*.noindex')):
    raise RuntimeError('unknown group')
os.chdir(p.parent)
shutil.rmtree(p)
print('removed owned test lab')""",
    )
    STATE.unlink()
    print("Verified removal of the isolated guest lab")
