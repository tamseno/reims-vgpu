#!/usr/bin/env python3
"""Prepare audited Windows runtime release inputs. No compiler, deployment or publication.

Requires Python 3.14, Git and MSYS2 CLANG64. Run 'source' and 'runtime' separately
with --out <private staging directory> --util-repo <checkout of reims-util>.
The runtime step also needs --portable <directory containing qemu/bin and qemu/share>.
It leaves manifest.json and final binary compression to the release coordinator.
"""
import argparse
import bz2
import hashlib
import io
import json
import os
import re
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from collections import Counter
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[2]
PUBLIC_BASE = "edc165b3cf10e198ac8b516acf005f4a9f54cd88"
PUBLIC_INPUTS = [
    "crates/reims-restore/keys/project-" + k + ".key" for k in ("root", "intermediate", "leaf")
] + ["crates/reims-restore/src/apple-root-ca.pem"]
PEM = re.compile(rb"-----BEGIN ([A-Z0-9 ]+KEY|CERTIFICATE)-----\s+[a-zA-Z0-9+/=\r\n]{96,}-----END \1-----")
RISK = re.compile(r"\.(pem|key|crt|cer|pfx|p12|der|keystore|p7b|pdb|dmp|debug|profraw|profdata|dmg|ipsw|mobileprovision|qcow2|vhdx|vmdk|iso)$", re.I)
PUBLISHER = "https://github.com/tamseno/reims-vgpu"
MAX_COMPONENT = 128 << 20


def need(ok, message):
    if not ok:
        raise ValueError(str(message))


def git(where, *args):
    return subprocess.check_output(["git", "-c", "core.symlinks=false", "-C", str(where), *args])


def sha(data):
    return hashlib.sha256(data).hexdigest()


def safe(path):
    p = PurePosixPath(path)
    need(path == str(p) and not p.is_absolute() and not (set(p.parts) & {"..", ".git"})
         and not re.search(r"[\\:\r\n\0]", path), "unsafe path " + path)
    return p


def dump(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def public_inputs():
    out = {}
    for path in PUBLIC_INPUTS:
        payload = git(ROOT, "show", PUBLIC_BASE + ":" + path)
        need(payload == git(ROOT, "show", "HEAD:" + path), "restore input differs from upstream")
        out[path] = payload
    return out


def provenance(a):
    full = git(ROOT, "rev-parse", "HEAD").decode().strip()
    a.version = full[:9]
    if a.revision:
        need(full.startswith(a.revision), "unexpected runtime revision")
    cfg = tomllib.loads(git(ROOT, "show", "HEAD:Cargo.toml").decode())
    mrev = cfg["workspace"]["dependencies"]["metal2vulkan"]["rev"]
    pins = git(ROOT, "show", "HEAD:crates/reims-ctl/src/reims_util.rs").decode()
    urev = re.search(r'pub const REV: &str = "([0-9a-f]{40})";', pins)[1]
    qrev = git(ROOT, "rev-parse", "HEAD:vendor/qemu").decode().strip()
    a.qemu_repo = ROOT / "vendor/qemu"
    a.wrap = a.qemu_repo / "subprojects/keycodemapdb"
    krev = re.search(r"revision = ([0-9a-f]{40})", git(a.qemu_repo, "show",
                      qrev + ":subprojects/keycodemapdb.wrap").decode())[1]
    if not a.metal_repo:
        checkouts = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "git/checkouts"
        a.metal_repo = next(checkouts.glob("metal2vulkan-*/" + mrev[:7]), None)
    need(a.metal_repo, "use --metal-repo for the pinned checkout")
    a.sources = [(ROOT, full, "reims-vgpu-" + a.version),
                 (a.qemu_repo, qrev, "reims-vgpu-" + a.version + "/vendor/qemu"),
                 (a.wrap, krev, "reims-vgpu-" + a.version + "/vendor/qemu/subprojects/keycodemapdb"),
                 (a.util_repo, urev, "reims-util-" + urev[:7]),
                 (a.metal_repo, mrev, "metal2vulkan-" + mrev[:7])]
    for tree, commit, folder in a.sources:
        need(git(tree, "rev-parse", "HEAD").decode().strip() == commit, "wrong revision " + folder)
        if tree not in (a.qemu_repo, a.wrap):
            status = git(tree, "status", "--porcelain", "--ignore-submodules", "-uno")
            need(not status, "unexpected tracked edits in " + folder)
    patch = git(ROOT, "show", "HEAD:patches/qemu.patch")
    edits = re.findall(rb"^diff --git a/(\S+) b/\1\n(?:new file mode \d+\n)?index [0-9a-f]{40}\.\.([0-9a-f]{40})", patch, re.M)
    need(len(edits) == patch.count(b"diff --git "), "unrecognised QEMU change")
    changed = {p.decode() for p, _ in edits}
    actual = {line[3:].decode() for line in git(a.qemu_repo, "status", "--porcelain", "-uall").splitlines()}
    need(changed == actual, ("QEMU change set mismatch", sorted(changed ^ actual)))
    # The patch can be rebased onto a new QEMU revision. Reapply it to its actual
    # pinned inputs and compare bytes instead of relying on the old index lines.
    a.out = a.out.resolve()
    a.audit = a.out / "audit"
    a.audit.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=a.audit) as scratch:
        base = Path(scratch)
        tracked = set(git(a.qemu_repo, "ls-files", "--", *sorted(changed)).decode().splitlines())
        for path in tracked:
            dest = base / safe(path)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(git(a.qemu_repo, "show", qrev + ":" + path))
        subprocess.run(["git", "apply", "-"], input=patch, cwd=base, check=True,
                       env=dict(os.environ, GIT_CEILING_DIRECTORIES=str(base.parent)))
        for path in changed:
            need((base / safe(path)).read_bytes() == (a.qemu_repo / path).read_bytes(), path)
    git(a.qemu_repo, "apply", "--check", "--reverse", str(ROOT / "patches/qemu.patch"))
    a.public = public_inputs()
    a.allowed_pem = {m.group().replace(b"\r", b"") for b in a.public.values() for m in PEM.finditer(b)}
    need(len(a.allowed_pem) == 4, "expected the four public restore inputs")
    a.meta = dict(full_commit=full, commit=a.version, vendor_qemu_commit=qrev, util_commit=urev,
                  metal2vulkan_commit=mrev, keycodemapdb_commit=krev, qemu_patch_sha256=sha(patch),
                  source_package="reims-runtime-src-" + a.version + ".tar.zst")
    if a.pgo_use is not None:
        need(re.fullmatch("[0-9a-f]{64}", a.pgo_use), "expected a PGO digest")
        a.meta["pgo_profile_sha256"] = a.pgo_use
    print("Validated revisions and", len(edits), "QEMU changes")
    # Source staging can precede the build, when no training digest is known.
    a.origins = a.audit / "origins.json"
    a.listing = a.audit / "runtime-files.tsv"
    a.previous = a.origins.read_bytes() if a.origins.exists() else None
    need(a.previous is not None or not a.listing.exists(), "missing prior runtime provenance")
    if a.previous is not None:
        old = json.loads(a.previous)
        if a.step == "source" and a.pgo_use is None:
            old.pop("pgo_profile_sha256", None)
        elif a.step != "source" and not a.listing.exists() and a.pgo_use is not None:
            old.setdefault("pgo_profile_sha256", a.pgo_use)
        need(old == a.meta, "staging revision or profile changed, use a fresh output directory")


def record_origins(a):
    # Never relabel an existing runtime or replace its metadata on a source retry.
    if a.previous is not None and (a.step == "source" or a.listing.exists()):
        return
    with tempfile.TemporaryDirectory(dir=a.audit) as tmp:
        pending = Path(tmp) / "origins.json"
        dump(pending, json.dumps(a.meta, indent=2) + "\n")
        pending.replace(a.origins)


def inspect(a, name, data, allow_public=False, program=False):
    need(not RISK.search(name) or allow_public, "sensitive extension " + name)
    for m in PEM.finditer(data):
        need(allow_public and m.group().replace(b"\r", b"") in a.allowed_pem, "unapproved PEM " + name)
    # Never print the strings being tested. Compiler diagnostics can embed build roots.
    if b"Users" in data or b"users" in data or program:
        low = data.lower().replace(b"\\", b"/")
        for root in (Path.home(), ROOT, a.out):
            token = root.as_posix().lower().encode()
            need(token not in low and root.as_posix().lower().encode("utf-16le") not in
                 low.replace(b"\\\0", b"/\0"), "local build path " + name)
        if program:
            need(not re.search(rb"[a-z]:/users/[^/\\\x00\r\n]+/", low), "user directory " + name)


def emit(tf, name, data, mode=0o644):
    info = tarfile.TarInfo(name)
    info.mode = mode
    info.size = len(data)
    tf.addfile(info, io.BytesIO(data))


def sources(a):
    root = "reims-runtime-src-" + a.version
    target = a.out / (root + ".tar.zst")
    tmp = target.with_suffix(".partial")
    inventory = []
    skipped = []
    included = set()
    version = [f"{folder}  {commit}" for _, commit, folder in a.sources]
    reproduction = f"""# Corresponding Windows runtime source {a.version}

The release records these source revisions.

""" + "\n".join("- " + s for s in version) + f"""

The QEMU tree is at its pinned revision. Apply patches/qemu.patch from
reims-vgpu-{a.version} in vendor/qemu before building. The patch has SHA-256
{a.meta['qemu_patch_sha256']}. The keycodemapdb Meson input is included.
In an MSYS2 CLANG64 shell follow the prerequisites in docs/development.md.
Use scripts/windows/build-incremental.sh --release-lto --no-debug, then
build the qemu-img.exe target in target/qemu-build-windows-x86_64. Build
the pinned reims-util separately in release mode. The Metal workspace is
also supplied at its pinned revision. Cargo.lock files pin Rust dependencies.
The archive builds a regular ThinLTO runtime without a Git checkout. For
profile-guided releases the paired manifest names the private training digest.
The profile is excluded. See scripts/windows/PGO.md in a clean checkout to
train a new profile and compare it with the regular build.
Use the versions in MSYS2-PACKAGES.txt from the paired runtime for its DLLs.
The distribution omits unrelated OS images and QEMU test key fixtures.
The upstream reims-restore public project fixtures match {PUBLIC_BASE}.
"""
    with tarfile.open(tmp, "w:zst", level=5) as tf:
        emit(tf, root + "/README.md", reproduction.encode())
        for tree, rev, folder in a.sources:
            n = 0
            with subprocess.Popen(["git", "-C", str(tree), "archive", "--format=tar", rev],
                                  stdout=subprocess.PIPE) as proc:
                with tarfile.open(fileobj=proc.stdout, mode="r|", bufsize=1 << 20) as src:
                    for m in src:
                        if m.isdir():
                            continue
                        k = m.name
                        safe(k)
                        if (tree == ROOT and k.startswith("os/")) or (
                            tree == a.qemu_repo and (k.startswith("tests/keys/") or
                                      k.endswith(".qcow2") or
                                      k.startswith("tests/qemu-iotests/") or
                                      k == "tests/unit/crypto-tls-x509-helpers.c")):
                            skipped.append(folder + "/" + k)
                            continue
                        name = root + "/" + folder + "/" + k
                        need(name not in included and m.size <= MAX_COMPONENT, name)
                        included.add(name)
                        m.name = name
                        m.uid = m.gid = 0
                        m.uname = m.gname = ""
                        m.pax_headers = {}
                        if m.issym():
                            path = PurePosixPath(name).parent
                            need(not m.linkname.startswith(("/", "\\")) and ":" not in m.linkname, name)
                            for part in PurePosixPath(m.linkname).parts:
                                path = path.parent if part == ".." else path / part
                                need(path.parts and path.parts[0] == root, name)
                            tf.addfile(m)
                            digest = "symlink"
                        else:
                            need(m.isfile(), name)
                            # Read the original member by its stream offset. Never extract on disk.
                            b = src.extractfile(m).read()
                            public = tree == ROOT and k in a.public
                            if public:
                                need(b == a.public[k], name)
                            inspect(a, name, b, public)
                            tf.addfile(m, io.BytesIO(b))
                            digest = sha(b)
                        n += 1
                        inventory.append(f"{digest}  {name}")
                need(proc.wait() == 0, "git archive " + folder)
            print("Archived", n, folder, flush=True)
        emit(tf, root + "/SOURCES.sha256", ("\n".join(x for x in inventory if
             not x.startswith("symlink ")) + "\n").encode())
    with tarfile.open(tmp, "r|zst") as tf:
        recovered = {m.name for m in tf}
    need(recovered == included | {root+"/README.md",root+"/SOURCES.sha256"}, "archive listing mismatch")
    os.replace(tmp, target)
    dump(a.audit / "source-files.txt", "\n".join(inventory) + "\n")
    dump(a.audit / "source-omissions.txt", "\n".join(skipped) + "\n")
    print(target.name, target.stat().st_size, sha(target.read_bytes()))


def pe_check(name, data):
    need(data[:2] == b"MZ", name)
    pe = struct.unpack_from("<I", data, 60)[0]
    need(data[pe:pe+4] == b"PE\0\0", name)
    cpu, sections, _, _, symbols, optsz = struct.unpack_from("<HHIIIH", data, pe+4)
    need(cpu == 0x8664 and struct.unpack_from("<H", data, pe+24)[0] == 0x20B,
         "not a 64-bit Windows image " + name)
    pos = pe + 24 + 112
    need(struct.unpack_from("<II", data, pos+32) == (0, 0), "PE certificate " + name)
    off = pe+24+optsz
    names = [data[i:i+8].rstrip(b"\0") for i in range(off,off+40*sections,40)]
    need(not any(x.startswith((b".debug",b".zdebug",b".gnu_deb",b"/")) for x in names),
         "debug or indirect section " + name)
    need(not symbols, "COFF symbols " + name)
    need(not re.search(rb"[A-Za-z]:[\\/][^\x00\r\n]{1,512}\.pdb\0", data), "PDB path " + name)


def images(b):
    """Ensure stripping symbols does not change any loaded machine code, data or exports."""
    pe = struct.unpack_from("<I", b, 60)[0]
    off = pe + 24 + struct.unpack_from("<H", b, pe+20)[0]
    out = {}
    for j in range(struct.unpack_from("<H", b, pe+6)[0]):
        s = off+40*j
        label, size, addr, count, start = struct.unpack_from("<8sIIII", b, s)
        if label.startswith((b"/", b".debug", b".gnu_deb")):
            continue
        out[(label,addr,size)] = sha(b[start:start+min(size,count)])
    return out


def stripped(a, path, raw):
    with tempfile.TemporaryDirectory(dir=a.audit) as tmp:
        dest = Path(tmp)/path.name
        subprocess.run([a.msys/"clang64/bin/llvm-strip.exe","--strip-all","-o",dest,path],check=True)
        data = dest.read_bytes()
        need(images(data) == images(raw), "strip changed mapped contents " + path.name)
        return data


def installed(msys, files):
    """Identify DLLs by matching the package manager's list and exact installed bytes."""
    wanted = {("clang64/bin/" + name).casefold() for name in files}
    owners = {}
    for index in (msys/"var/lib/pacman/local").glob("mingw-w64-clang-x86_64-*/files"):
        listing = index.read_text(encoding="utf8").splitlines()
        matching = [k for k in listing if k.casefold() in wanted]
        if not matching:
            continue
        desc = (index.parent/"desc").read_text(encoding="utf8")
        props = {k:v.strip() for k,v in re.findall(r"%([A-Z]+)%\n(.*?)(?:\n\n|\Z)",desc,re.S)}
        texts = [f for f in listing if f.startswith("clang64/share/licenses/") and
                 not f.endswith("/")]
        for path in matching:
            key = Path(path).name.lower()
            need(key not in owners, "two packages own " + key)
            owners[key] = props, texts
    missing = [n for n in files if n.lower() not in owners]
    need(not missing, ("unknown DLLs",missing))
    return owners


def runtime(a):
    need(a.portable and a.portable.is_dir(), "--portable is required")
    mode = "release-lto" + ("-pgo-" + a.pgo_use if a.pgo_use else "")
    need((ROOT/"target/.last-build-mode").read_text().strip() == mode, "matching LTO build required")
    receipt = ROOT/"target/qemu-package-windows-x86_64/release-mode"
    need(receipt.is_file() and not receipt.is_symlink(), "run build-package-qemu.sh first")
    stamp = receipt.read_bytes()
    parts = stamp.decode("ascii").split()
    names = ("qemu/bin/qemu-system-x86_64.exe", "qemu/bin/qemu-img.exe",
             "bin/reims-ctl.exe", "qemu/bin/reims-vgpu-compile.exe")
    need(parts[:2] == [mode, a.meta["full_commit"]] and len(parts) == 2 + len(names)
         and all(re.fullmatch("[0-9a-f]{64}", d) for d in parts[2:]), "invalid package receipt")
    pins = dict(zip(names, parts[2:], strict=True))
    if a.pgo_use:
        need(not (a.compiler or a.qemu or a.img or a.ctl), "no program overrides for PGO")
        use = ROOT/"target/windows-pgo/use"
        need((use/"key").read_text().strip() == a.pgo_use, "PGO digest mismatch")
        a.compiler = use/"dist-vulkan/bin/reims-vgpu-compile.exe"
    target = a.out / ("reims-runtime-win-x64-" + a.version)
    target.mkdir(parents=True,exist_ok=True)
    need(target.resolve().parent == a.out and not target.is_symlink(), "release directory link")
    files = {}
    def put(k, data, owner, program=False):
        leaf = target / safe(k)
        allow_public = k in {"bin/reims-ctl.exe", "qemu/bin/libgnutls-30.dll"}
        inspect(a, k, data, allow_public, program)
        if program:
            pe_check(k, data)
        need(leaf.resolve() == leaf and not leaf.is_symlink(), "unexpected output link " + k)
        if k in files:
            need(files[k][0] == sha(data), "duplicate " + k)
            return
        leaf.parent.mkdir(parents=True,exist_ok=True)
        if leaf.exists():
            need(leaf.read_bytes() == data, "different prior staged file " + k)
        else:
            leaf.write_bytes(data)
        files[k] = sha(data), len(data), owner

    def checked_read(path, base):
        need(path.resolve().is_relative_to(base.resolve()) and not path.is_symlink()
             and path.is_file(), str(path.name))
        return path.read_bytes()

    for tree, _, folder in a.sources:
        label = ("keycodemapdb" if tree == a.wrap else "qemu" if tree == a.qemu_repo else
                 "reims-vgpu" if tree == ROOT else "reims-util" if tree == a.util_repo else "metal2vulkan")
        if tree == a.qemu_repo:
            names = ["LICENSE","COPYING","COPYING.LIB","pc-bios/README","pc-bios/edk2-licenses.txt"]
        else:
            names = [p.name for p in sorted(tree.glob("LICENSE*")) if p.is_file()]
            names += ["LICENSES/"+p.name for p in sorted((tree/"LICENSES").glob("*")) if p.is_file()]
        for name in names:
            raw = checked_read(tree/name, tree)
            need(raw == git(tree, "show", "HEAD:"+name), "untracked license " + name)
            put("licenses/"+label+"/"+name, raw, label)

    for key in ("guest/graft/LICENSE", "guest/wlan/src/abi/NOTICE"):
        if (ROOT/key).is_file():
            put("licenses/reims-vgpu/"+key, git(ROOT,"show","HEAD:"+key), "reims-vgpu")
    put("patches/qemu.patch",git(ROOT,"show","HEAD:patches/qemu.patch"),"reims-vgpu")
    put("patches/series.txt",b"vendor/qemu  qemu.patch\n","release")
    put("VERSION",(a.version+"\n").encode(),"release")
    # The runtime is x86-64 only. Use files present in the pinned QEMU release.
    # Never ship installed host firmware descriptors, installers, launchers or local VM data.
    bios = a.qemu_repo/"pc-bios"
    roots = (a.portable/"qemu/share")
    fw = {"bios.bin","bios-256k.bin","bios-microvm.bin","kvmvapic.bin","linuxboot_dma.bin",
          "multiboot_dma.bin","pvh.bin","qboot.rom","edk2-x86_64-code.fd","edk2-x86_64-secure-code.fd",
          "edk2-licenses.txt"}
    fw.update(p.name for p in bios.iterdir() if re.fullmatch(r"(?:efi-|pxe-)[a-z0-9_-]+\.rom|vgabios(?:-[a-z0-9_-]+)?\.bin",p.name))
    fw.update("keymaps/"+p.name for p in (roots/"keymaps").iterdir() if p.is_file())
    for k in sorted(fw):
        disk = checked_read(roots/k,roots)
        src = "pc-bios/" + k + (".bz2" if k.endswith(".fd") else "")
        expected = git(a.qemu_repo,"show","HEAD:"+src)
        if k.endswith(".fd"):
            expected = bz2.decompress(expected)
        need(disk == expected, "QEMU resource differs from pinned source " + k)
        put("qemu/share/"+k, disk, "qemu")
    dlls = sorted((a.portable/"qemu/bin").glob("*.dll"))
    owners = installed(a.msys, [p.name for p in dlls])
    meta = ["# DLL\tMSYS2 package\tversion\tpkgbase\tlicense"]
    packages = {}
    for p in dlls:
        props, texts = owners[p.name.lower()]
        package = props["NAME"]
        need(re.fullmatch(r"mingw-w64-clang-x86_64-[a-zA-Z0-9+_.-]+",package), "MSYS2 package name")
        actual = checked_read(p,a.portable)
        need(actual == checked_read(a.msys/"clang64/bin"/p.name,a.msys), "unverified DLL " + p.name)
        if p.name == "libgnutls-30.dll":
            # GnuTLS ships asymmetric self-tests. Only trust the pinned package's exact
            # published vectors after checking the original MSYS2 package and both DLLs.
            original = a.msys/"var/cache/pacman/pkg/mingw-w64-clang-x86_64-gnutls-3.8.14-4-any.pkg.tar.zst"
            need(sha(original.read_bytes()) == "338617705f5f7af87bbb7e2581fe128ef78a3be27d49c75708214bfdcd3f66b7",
                 "unrecognised MSYS2 GnuTLS input")
            with tarfile.open(original, "r:zst") as package_tar:
                need(package_tar.extractfile("clang64/bin/libgnutls-30.dll").read() == actual,
                     "unverified public test vectors")
            a.allowed_pem.update(m.group().replace(b"\r",b"") for m in PEM.finditer(actual))
        clean = stripped(a,p,actual)
        put("qemu/bin/"+p.name, clean, package, True)
        if p.name.lower() == "libusb-1.0.dll":
            need(actual == checked_read(a.portable/"bin"/p.name,a.portable), "libusb mismatch")
            put("bin/"+p.name,clean,package,True)
        meta.append("\t".join([p.name,package,props["VERSION"],props["BASE"],props.get("LICENSE","").replace("\n",", ")]))
        if package in packages:
            continue
        packages[package] = {"version":props["VERSION"],"pkgbase":props["BASE"],
                             "license":props.get("LICENSE",""),"texts":len(texts)}
        for f in texts:
            rel = f.removeprefix("clang64/share/licenses/")
            put("licenses/msys2/"+rel,checked_read(a.msys/safe(f),a.msys),package)
        # Several MSYS2 packages declare the license in desc but install no license file.
        # Supply the matching full texts. Stop on versions requiring a fresh review.
        if not texts:
            slug = package.removeprefix("mingw-w64-clang-x86_64-")
            ids = re.findall(r"spdx:([A-Za-z0-9.+-]+)", props["LICENSE"])
            need(ids, "unreviewed license " + package)
            for spdx in ids:
                if spdx == "BSD-3-Clause" and slug == "p11-kit" and props["VERSION"] == "0.26.6-1":
                    # p11-glue/p11-kit 0.26.6, p11-kit/modules.c notices and COPYING
                    # (Git blob 40fd587a585a0ce5b4c14b15415da9a54fe8955b).
                    notice_bytes = """Copyright (C) 2008 Stefan Walter
Copyright (C) 2011 Collabora Ltd.
Copyright (C) 2017-2023 Red Hat, Inc.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

    * Redistributions of source code must retain the above
      copyright notice, this list of conditions and the
      following disclaimer.
    * Redistributions in binary form must reproduce the
      above copyright notice, this list of conditions and
      the following disclaimer in the documentation and/or
      other materials provided with the distribution.
    * The names of contributors to this software may not be
      used to endorse or promote products derived from this
      software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS
OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED
AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF
THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH
DAMAGE.
""".encode()
                else:
                    need(spdx in {"GPL-2.0-or-later","GPL-3.0-or-later","LGPL-2.1-or-later",
                                  "LGPL-3.0-or-later"}, "unreviewed terms " + package)
                    notice_bytes = git(ROOT, "show", "HEAD:LICENSES/"+spdx+".txt")
                put("licenses/msys2/"+slug+"/"+spdx+".txt",notice_bytes,package)
            packages[package]["texts"] = len(ids)
            packages[package]["supplied"] = True
    need(len(dlls) >= 1, "no MSYS2 dependencies")
    dump(a.audit/"packages.json",json.dumps(packages,indent=2,sort_keys=True)+"\n")
    put("MSYS2-PACKAGES.txt",("\n".join(meta)+"\n").encode(),"release")
    notice = f"""# Third-party notices for runtime {a.version}

This Windows x64 runtime runs independently of the desktop client.
Corresponding source is in {a.meta['source_package']}. Each project's
copyright notices and licensing terms are under licenses/.

* reims-vgpu, reims-ctl and the Windows Bluetooth bridge are from {PUBLISHER}
  at {a.meta['full_commit']}. Upstream is https://github.com/steelbrain/reims-vgpu.
  The project offers GPL-2.0-or-later or LGPL-3.0-or-later.
* metal2vulkan and metal2vulkan-runtime are from https://github.com/tamseno/metal2vulkan
  at {a.meta['metal2vulkan_commit']}, under GPL-2.0-or-later or LGPL-3.0-or-later.
* reims-util is from https://github.com/steelbrain/reims-util at {a.meta['util_commit']}.
  Its terms are GPL-2.0-or-later or LGPL-3.0-or-later. Its OpenCore-derived
  tables also carry the OpenCorePkg BSD-3-Clause terms.
* QEMU is from https://github.com/tamseno/qemu-reims-vgpu at
  {a.meta['vendor_qemu_commit']} with the supplied patches/qemu.patch.
  Upstream is https://github.com/steelbrain/qemu-reims-vgpu.
  See licenses/qemu for the GPL v2, LGPL and individual component terms,
  firmware attribution and notices. QEMU uses keycodemapdb at
  {a.meta['keycodemapdb_commit']}.
* Each MSYS2 CLANG64 DLL keeps its own terms. See MSYS2-PACKAGES.txt for
  the exact packages and licenses/msys2 for the installed notices.
  Build recipes and published sources can be found at
  https://github.com/msys2/MINGW-packages and https://repo.msys2.org/mingw/sources/.
* The project public arm64 restore test credentials and public verification
  root in reims-ctl match upstream {PUBLIC_BASE}. Do not use test credentials
  to protect private data.

Distributed without warranty under the applicable licenses.
"""
    put("NOTICE.md",notice.encode(),"release")
    print("Prepared",len(dlls),"MSYS2 libraries from",len(packages),"packages and",len(fw),"QEMU resources")
    print("MSYS2 packages without installed notices:",[k for k,v in packages.items() if not v["texts"]])
    built = ROOT/"target"
    qdir = built/"qemu-package-windows-x86_64"
    programs = {
        "bin/reims-ctl.exe": a.ctl or built/"ctl-package-target/release/reims-ctl.exe",
        "bin/reims-util.exe": a.util or a.util_repo/"target/release/reims-util.exe",
        "bin/reims-win-bt-bridge.exe": a.bridge or ROOT/"tools/reims-win-bt-bridge/target/release/reims-win-bt-bridge.exe",
        "qemu/bin/reims-vgpu-compile.exe": a.compiler or built/"dist-vulkan/bin/reims-vgpu-compile.exe",
        "qemu/bin/qemu-system-x86_64.exe": a.qemu or qdir/"qemu-system-x86_64.exe",
        "qemu/bin/qemu-img.exe": a.img or qdir/"qemu-img.exe",
    }
    programs_audit = {}
    for name, path in programs.items():
        if a.step == "prepare" and name.startswith("qemu/bin/qemu-"):
            continue
        need(path.is_file() and not path.is_symlink(), "missing release input " + name)
        raw = path.read_bytes()
        digest = sha(raw)
        if name in pins:
            need(digest == pins[name], "package input changed " + name)
        data = stripped(a, path, raw)
        put(name, data, "release-lto" if "util.exe" not in name else "reims-util", True)
        programs_audit[name] = {"input": digest, "stripped": sha(data)}
    staged = {p.relative_to(target).as_posix() for p in target.rglob("*") if p.is_file()}
    need(staged == set(files), ("unexpected files", sorted(staged ^ set(files))))
    rows = ["sha256\tbytes\torigin\tpath"]
    for name,(digest,size,owner) in sorted(files.items()):
        need(sha((target/name).read_bytes())==digest,name)
        rows.append(f"{digest}\t{size}\t{owner}\t{name}")
    need(receipt.read_bytes() == stamp and (ROOT/"target/.last-build-mode").read_text().strip() == mode,
         "package changed during staging")
    dump(a.audit/"programs.json", json.dumps(programs_audit, indent=2) + "\n")
    record_origins(a)
    dump(a.listing, "\n".join(rows) + "\n")
    print(a.step, len(files), "files,", sum(v[1]for v in files.values()),"bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("step", choices=["source", "prepare", "runtime"])
    parser.add_argument("--revision")
    parser.add_argument("--pgo-use", metavar="SHA256")
    for name in ("out", "util-repo", "metal-repo", "portable", "ctl", "compiler", "bridge", "img", "util", "qemu"):
        parser.add_argument("--" + name, type=Path, required=name in ("out","util-repo"))
    parser.add_argument("--msys", type=Path, default=Path("C:/msys64"))
    a = parser.parse_args()
    provenance(a)
    if a.step == "source":
        sources(a)
        record_origins(a)
    else:
        runtime(a)


if __name__ == "__main__":
    main()
