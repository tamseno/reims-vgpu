#!/usr/bin/env python3
"""Finalize stage-runtime.py's audited Windows payload for the Tamseno alpha feed."""
import argparse
import csv
from datetime import datetime, timezone
from hashlib import file_digest
import json
import os
from pathlib import Path
import subprocess
import tarfile


def checksum(path):
    with path.open("rb") as file:
        return file_digest(file, "sha256").hexdigest()


def version(path):
    # No DLL search through a developer's toolchain or previous runtime.
    env = {**os.environ, "PATH": str(path.parent) + os.pathsep + os.environ["SystemRoot"] + r"\System32"}
    return subprocess.check_output([str(path), "--version"], cwd=path.parent,
                                   env=env, text=True, timeout=15).splitlines()[0]


def normalized(info):
    if not info.isreg() and not info.isdir():
        raise ValueError("unexpected file type: " + info.name)
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mtime = 0
    info.mode = 0o755 if info.isdir() or info.name.endswith(".exe") else 0o644
    return info


def pack(out):
    meta = json.loads((out / "audit/origins.json").read_text(encoding="utf-8"))
    rev = meta["commit"]
    if len(rev) != 9 or rev != meta["full_commit"][:9] or not all(c in "0123456789abcdef" for c in rev):
        raise ValueError("invalid revision")
    source = out / f"reims-runtime-src-{rev}.tar.zst"
    if source.name != meta["source_package"] or not source.is_file():
        raise ValueError("missing corresponding source")
    msys = out / f"reims-runtime-msys2-src-{rev}.tar.zst"
    if not msys.is_file():
        raise ValueError("run stage-msys2-sources.py before packing")
    root = out / f"reims-runtime-win-x64-{rev}"
    manifest = root / "manifest.json"
    files = sorted(p for p in root.rglob("*") if p.is_file() and p != manifest)
    if not files or not (root / "licenses").is_dir() or not (root / "NOTICE.md").is_file():
        raise ValueError("incomplete staging tree")
    with (out / "audit/runtime-files.tsv").open(encoding="utf-8") as rows:
        approved = {row["path"]: row["sha256"] for row in csv.DictReader(rows, delimiter="\t")}
    checked = {}
    for path in files:
        if path.is_symlink() or not path.resolve().is_relative_to(root.resolve()):
            raise ValueError("unexpected link: " + path.name)
        checked[path.relative_to(root).as_posix()] = checksum(path)
    if checked != approved:
        raise ValueError("runtime inputs differ from the audited staging list")
    qemu = version(root / "qemu/bin/qemu-system-x86_64.exe")
    version(root / "qemu/bin/qemu-img.exe")
    util = version(root / "bin/reims-util.exe")
    if meta["util_commit"][:7] not in util:
        raise ValueError("incorrect reims-util revision")
    ctl = root / "bin/reims-ctl.exe"
    if not ctl.is_file() or not (root / "qemu/bin/reims-vgpu-compile.exe").is_file():
        raise ValueError("missing runtime component")
    meta.update(
        schema_version=2, name="reims-vgpu", kind="reims-vgpu", runtime_api="1.0.0",
        platform="windows-x86_64", channel="alpha", origin="third-party", publisher="tamseno",
        license="GPL-2.0-only AND GPL-2.0-or-later (component terms in NOTICE.md and licenses/)",
        upstream_repo="https://github.com/tamseno/reims-vgpu",
        qemu_version=qemu, util_version=util,
        patches=[dict(name="patches/qemu.patch", target="vendor/qemu", sha256=meta["qemu_patch_sha256"])],
        capabilities=["windows-dcomp-high-refresh"],
        built_at=datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        file_count=len(files), dll_count=sum(p.suffix.lower() == ".dll" for p in files),
        raw_bytes=sum(p.stat().st_size for p in files),
        sha256=checked, source_sha256=checksum(source),
    )
    manifest.write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8", newline="\n")
    result = out / (root.name + ".tar.zst")
    tmp = result.with_suffix(".tmp")
    with tarfile.open(tmp, "w:zst", level=9) as tar:
        for path in [manifest, *files]:
            tar.add(path, arcname=path.relative_to(root).as_posix(), recursive=False, filter=normalized)
    with tarfile.open(tmp, "r|zst") as tar:
        want = {**meta["sha256"], "manifest.json": checksum(manifest)}
        for item in tar:
            if file_digest(tar.extractfile(item), "sha256").hexdigest() != want.pop(item.name):
                raise ValueError("archive mismatch: " + item.name)
        if want:
            raise ValueError("missing archive entries")
    tmp.replace(result)
    sums = "".join(f"{checksum(p)}  {p.name}\n" for p in [result, source, msys])
    (out / "SHA256SUMS.txt").write_text(sums, encoding="ascii", newline="\n")
    print(qemu, util, len(files), "files")
    print(sums)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("out", type=Path)
    pack(cli.parse_args().out.resolve())
