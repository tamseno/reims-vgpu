#!/usr/bin/env python3
"""Build a separate verified source archive for the runtime's copyleft MSYS2 DLLs.

Takes stage-runtime.py's audit records and reads the paired DLL manifest.
Uses only MSYS2's public verification keyring and never installs packages.
Invoke with Python 3.14 and --out pointing at the runtime-stage parent of audit/.
"""
import argparse
import concurrent.futures
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile

ROOTS = ("https://repo.msys2.org/mingw/sources/",
         "https://mirror.msys2.org/mingw/sources/")


def need(ok, message):
    if not ok:
        raise ValueError(message)


def digest(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def required(text):
    # Match reims-go/reims-vgpu packaging/windows-runtime/scripts/pack-msys2-sources.ps1.
    return any(all(re.search("GPL|MPL", term) for term in line.split(" OR "))
               for line in text.splitlines() if not line.startswith("documentation:"))


def fetch(cache, name):
    need(re.fullmatch(r"mingw-w64-[A-Za-z0-9_.+~-]+\.src\.tar\.zst(?:\.sig)?", name), name)
    dest = cache / name
    if dest.is_file():
        return dest
    tmp = dest.with_name(name+".part")
    for root in ROOTS:
        result = subprocess.run(["curl.exe", "-fsSL", "--proto", "=https",
                                "--proto-redir", "=https", "--max-time", "110",
                                "--connect-timeout", "12", "--retry", "1",
                                "--output", tmp, root+name], capture_output=True)
        if result.returncode == 0:
            with tmp.open("rb") as f:
                header = f.read(4)
            if header == b"\x28\xb5\x2f\xfd" or (name.endswith(".sig") and
                                                 header and header[0] >= 0x80):
                os.replace(tmp, dest)
                return dest
    raise ValueError("could not download " + name)


def verify(a, file):
    sig = fetch(a.cache, file+".sig")
    src = fetch(a.cache, file)
    result = subprocess.run([a.msys/"usr/bin/gpgv.exe","--keyring",
                             "/etc/pacman.d/gnupg/pubring.gpg", "--status-fd", "1",
                             sig.name, src.name], cwd=a.cache, capture_output=True)
    found = re.search(rb"\[GNUPG:\] VALIDSIG ([0-9A-F]{40,64}) ", result.stdout)
    need(result.returncode == 0 and found, "GPG verification failed " + file + " " +
         " ".join(re.findall(r"\[GNUPG:\] (\w+)",result.stdout.decode(errors="ignore"))))
    # Check actual source members before republishing the original signed bytes.
    with tarfile.open(src,"r|zst") as tf:
        members = [m.name for m in tf if m.isfile()]
    need(any(k.endswith("/PKGBUILD")or k=="PKGBUILD" for k in members), "missing PKGBUILD " + file)
    print(file,src.stat().st_size,"verified",len(members),"members",flush=True)
    return dict(signer=found[1].decode(), sha256=digest(src), sig_sha256=digest(sig),
                bytes=src.stat().st_size, members=members)


def put(tf, name, b):
    ti = tarfile.TarInfo(name)
    ti.size = len(b)
    tf.addfile(ti,io.BytesIO(b))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out",type=Path,required=True)
    parser.add_argument("--msys",type=Path,default=Path("C:/msys64"))
    parser.add_argument("--workers",type=int,choices=range(1,5),default=3)
    a=parser.parse_args()
    orig=json.loads((a.out/"audit/origins.json").read_text(encoding="utf8"))
    rev=orig["commit"]
    need(re.fullmatch("[a-f0-9]{9}",rev) and orig["full_commit"].startswith(rev),"revision mismatch")
    packages=json.loads((a.out/"audit/packages.json").read_text(encoding="utf8"))
    pairing=a.out/("reims-runtime-win-x64-"+rev)/"MSYS2-PACKAGES.txt"
    listed={}
    with pairing.open(encoding="utf8") as f:
        for row in csv.reader(f,delimiter="\t"):
            if row[0].startswith("#"):continue
            dll,name,version,base,lic=row
            p=packages[name]
            need((p["version"],p["pkgbase"],p["license"].replace("\n",", "))==
                 (version,base,lic), "manifest mismatch " + name)
            listed[name] = base+"-"+version+".src.tar.zst" if required(p["license"]) else None
    need(set(listed)==set(packages),"package list mismatch")
    a.cache=a.out.parent/("msys2-source-cache-"+rev)
    a.cache.mkdir(parents=True,exist_ok=True)
    targets=sorted(set(listed.values())-{None})
    print(len(targets),"source packages for",len(packages),"installed packages",flush=True)
    good,missing={},{}
    with concurrent.futures.ThreadPoolExecutor(max_workers=a.workers)as pool:
        queue={pool.submit(verify,a,filename):filename for filename in targets}
        for future in concurrent.futures.as_completed(queue):
            filename=queue[future]
            try:
                good[filename]=future.result()
            except Exception as err:
                missing[filename]=str(err)
                print("ERROR",filename,str(err),flush=True)
    summary={"commit":orig["full_commit"],"manifest_sha256":digest(pairing),
             "included":good,"missing":missing}
    (a.cache/"audit.json").write_text(json.dumps(summary,indent=2,sort_keys=True)+"\n",encoding="utf8")
    if missing:raise SystemExit("No publication archive created. Missing: "+", ".join(sorted(missing)))
    root="reims-runtime-msys2-src-"+rev
    destination=a.out/(root+".tar.zst")
    tmp=destination.with_suffix(".partial")
    lines=["# MSYS2 sources for reims-runtime-win-x64-"+rev,"",
           "The CLANG64 packages below are paired with the DLLs in this Windows runtime.",
           "Source archives and their detached signatures are unmodified from",
           ROOTS[0]+" and its MSYS2 mirrors. Each signature was checked with gpgv",
           "against the MSYS2 public keyring. Each package includes the MSYS2 PKGBUILD.",
           "Use makepkg-mingw in MSYS2 to rebuild the package. The accompanying runtime",
           "contains component licenses, including those offering a permissive alternative.",
           "", "MSYS2-PACKAGES.txt SHA-256  "+digest(pairing),"",
           "| CLANG64 package | Version | License | Source |",
           "| --- | --- | --- | --- |"]
    for name,source in sorted(listed.items()):
        row=packages[name]
        fields=[name,row["version"],row["license"].replace("\n",", ").replace("|","/"),
                "sources/"+source if source else "Permissive terms available"]
        lines.append("| "+" | ".join(fields)+" |")
    checks={}
    with tarfile.open(tmp,"w:zst",level=2)as tf:
        put(tf,root+"/README.md",("\n".join(lines)+"\n").encode())
        put(tf,root+"/MSYS2-PACKAGES.txt",pairing.read_bytes())
        for fname,attrs in sorted(good.items()):
            for suffix,tag in (("","sha256"),(".sig","sig_sha256")):
                path=a.cache/(fname+suffix)
                need(digest(path)==attrs[tag],"changed after verification " + fname)
                label="sources/"+path.name
                checks[label]=attrs[tag]
                ti=tarfile.TarInfo(root+"/"+label)
                ti.size=path.stat().st_size
                with path.open("rb")as data:tf.addfile(ti,data)
        put(tf,root+"/SHA256SUMS.txt","".join(h+"  "+k+"\n"for k,h in sorted(checks.items())).encode())
    with tarfile.open(tmp,"r|zst")as tf:
        for m in tf:
            name=m.name.removeprefix(root+"/")
            if name.startswith("sources/"):
                need(hashlib.file_digest(tf.extractfile(m),"sha256").hexdigest()==checks.pop(name),
                     "archive mismatch "+name)
    need(not checks,"incomplete archive")
    os.replace(tmp,destination)
    print(destination.name,destination.stat().st_size,digest(destination))


if __name__=="__main__":
    main()
