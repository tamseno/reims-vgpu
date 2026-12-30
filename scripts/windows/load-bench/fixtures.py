"""Synthetic local applications. No installed app, icon cache, or system index is deleted."""

import ctypes
import fcntl
import json
import os
import plistlib
import re
import shutil
import subprocess
import time
import uuid
from contextlib import contextmanager
from pathlib import Path

base = Path.cwd()
lsregister = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def guard():
    if (
        not __debug__
        or os.getuid() == 0
        or base != base.resolve()
        or not re.fullmatch("/Users/Shared/reims-load-[A-Za-z0-9]{10}", str(base))
        or base.stat().st_uid != os.getuid()
        or base.stat().st_mode & 0o077
        or not (base / ".load-guard").is_file()
        or (base / ".load-guard").is_symlink()
    ):
        raise RuntimeError("not the test area")


guard()
running = (base / ".load-guard").open("rb")
fcntl.flock(running, fcntl.LOCK_SH | fcntl.LOCK_NB)
sources = []
for directory in [
    "/System/Applications",
    "/System/Applications/Utilities",
    "/System/Library/CoreServices/Applications",
]:
    for file in sorted(Path(directory).glob("*.app")):
        if file.is_dir() and not file.is_symlink() and file.resolve() == file:
            sources.append(file)

clone = ctypes.CDLL(None, use_errno=True).clonefile
clone.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
clone.restype = ctypes.c_int
fields = {
    "CFBundleIconFile",
    "CFBundleIconName",
    "CFBundleIcons",
    "CFBundleIcons~mac",
    "CFBundleDevelopmentRegion",
    "CFBundlePackageType",
    "CFBundleInfoDictionaryVersion",
    "DTPlatformName",
    "NSHighResolutionCapable",
}


def slot(src, dst, nonce, index):
    info = plistlib.loads((src / "Contents/Info.plist").read_bytes())
    meta = {k: v for k, v in info.items() if k in fields}
    meta.update(
        CFBundleIdentifier="test.reims.load.g" + nonce + ".item" + str(index),
        CFBundleName="Cell%03d" % index,
        CFBundleExecutable="Cell",
        CFBundleVersion="1.0." + str(time.monotonic_ns() // 1_000_000),
    )
    contents = dst / "Contents"
    (contents / "MacOS").mkdir(parents=True, mode=0o700)
    os.link(base / "Cell", contents / "MacOS/Cell")
    (contents / "Info.plist").write_bytes(plistlib.dumps(meta))
    resources = contents / "Resources"
    resources.mkdir()
    for r in (src / "Contents/Resources").glob("*"):
        if r.suffix not in (".car", ".icns") or r.is_symlink() or not r.is_file():
            continue
        directory = base / "pixels.noindex" / str(src.stat().st_ino)
        directory.mkdir(parents=True, exist_ok=True)
        if directory != directory.resolve():
            raise RuntimeError("resource path")
        saved = directory / r.name
        if saved.is_symlink():
            raise RuntimeError("resource file")
        if not saved.exists() or saved.stat().st_size != r.stat().st_size:
            tmp = directory / ("tmp-" + nonce)
            shutil.copyfile(r, tmp)
            os.replace(tmp, saved)
        if clone(os.fsencode(saved), os.fsencode(resources / r.name), 0):
            raise RuntimeError("APFS clonefile failed (%d)" % ctypes.get_errno())


def unregister(paths):
    if paths:
        subprocess.run(
            [lsregister, "-u", *map(str, paths)],
            check=True,
            timeout=12,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


@contextmanager
def group(indices):
    guard()
    if not 2 <= len(indices) <= 96 or len(set(indices)) != len(indices):
        raise ValueError("group size")
    nonce = uuid.uuid4().hex
    root = base / ("group-" + nonce + ".noindex")
    root.mkdir(mode=0o700)
    try:
        (root / ".owner").write_bytes((base / ".load-guard").read_bytes())
        apps = []
        for k, i in enumerate(indices):
            dst = root / ("Cell%03d.app" % k)
            slot(sources[i], dst, nonce, k)
            apps.append(dst)
        yield root, apps
    finally:
        guard()
        if root != root.resolve() or root.is_symlink() or root.parent != base:
            raise RuntimeError("unsafe fixture")
        check = False
        try:
            unregister(
                [
                    item
                    for item in root.iterdir()
                    if re.fullmatch(r"Cell[0-9]{3}\.app", item.name)
                    and not item.is_symlink()
                ]
            )
        except subprocess.CalledProcessError:
            # A test interrupted before first use may not have registered any bundle.
            check = True
        finally:
            shutil.rmtree(root)
        if check and sweep()["remaining"]:
            raise RuntimeError("test registration remains")


def remove_abandoned():
    guard()
    fcntl.flock(running, fcntl.LOCK_EX | fcntl.LOCK_NB)
    for root in base.glob("group-*.noindex"):
        stamp = root / ".owner"
        if (
            not re.fullmatch(r"group-[a-f0-9]{32}\.noindex", root.name)
            or root.resolve() != root
            or not root.is_dir()
            or root.stat().st_uid != os.getuid()
            or root.stat().st_mode & 0o077
            or stamp.is_symlink()
            or not stamp.is_file()
            or stamp.read_bytes() != (base / ".load-guard").read_bytes()
        ):
            raise RuntimeError("unrecognised group; keeping the directory")
        shutil.rmtree(root)


def sweep():
    """Undo residual registrations only for non-existent, owned test bundles."""
    guard()

    def missing():
        paths = set()
        token = re.compile(
            r"^path:\s+("
            + re.escape(str(base))
            + r"/group-[a-f0-9]{32}\.noindex/Cell[0-9]{3}\.app)(?:\s|$)"
        )
        with subprocess.Popen(
            [lsregister, "-dump"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        ) as p:
            for b in p.stdout:
                if not b.startswith(b"path:"):
                    continue
                match = token.match(b.decode(errors="ignore"))
                if match and not os.path.lexists(os.path.dirname(match[1])):
                    paths.add(match[1])
        if p.returncode:
            raise RuntimeError("registration check failed")
        return sorted(paths)

    paths = missing()
    for i in range(0, len(paths), 48):
        unregister(paths[i : i + 48])
    return dict(stale=len(paths), remaining=len(missing()) if paths else 0)


if __name__ == "__main__":
    print(json.dumps(sweep()))
