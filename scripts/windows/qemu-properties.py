"""Record static Windows QEMU property help for a single, byte-pinned binary.

Only options that describe the compiled device model belong here. Leave all
environment discovery and backend checks to the launcher at invocation time.
Missing or unsuccessful answers use the ordinary launcher's live checks.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

DEVICES = (
    "qemu64-x86_64-cpu", "usb-kbd", "usb-tablet", "usb-host",
    "nvme", "virtio-blk-pci", "reims-wlan", "usb-reims-bt",
)
SHAPES = [("-device", name + ",help") for name in DEVICES] + [
    ("-object", "whpx-accel,help"),
    ("-smbios", "type=17,slots=4,form_factor=13,memory_type=26",
     "-smbios", "type=16,error_correction=3", "-version"),
]


def snapshot(binary):
    digest = hashlib.sha256(binary.read_bytes()).digest()
    answers = []
    for args in SHAPES:
        try:
            probe = subprocess.run(
                [str(binary), *args], cwd=binary.parent, stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                timeout=10, check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            continue
        if probe.returncode or not probe.stdout or len(probe.stdout) > 128 * 1024:
            continue
        # The SMBIOS test needs only the exit status. Keep no version text.
        if args[0] == "-smbios":
            text = ""
        else:
            text = probe.stdout.decode("utf-8", errors="replace")
            if "=<" not in text:
                continue
            # A dynamic host path does not belong in a distributed binary.
            if ":\\" in text or ":/" in text:
                continue
        answers.append((args, text))
    if digest != hashlib.sha256(binary.read_bytes()).digest():
        raise RuntimeError("QEMU changed while collecting its property lists")
    return dict(length=binary.stat().st_size, digest=list(digest), answers=answers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--strip", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if binary.name != "qemu-system-x86_64.exe":
        parser.error("expected the built Windows x86_64 QEMU")
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temp:
        if args.strip:
            original = binary
            binary = Path(temp).resolve() / original.name
            subprocess.run([str(args.strip.resolve(strict=True)), "--strip-all",
                            "-o", str(binary), str(original)], check=True)
        data = snapshot(binary)
        if not data["answers"]:
            print("Property snapshot unavailable, using live QEMU queries")
        body = json.dumps(data, ensure_ascii=True, separators=(",", ":")).encode()
        if len(body) > 1024 * 1024:
            raise RuntimeError("oversized QEMU help")
        if not args.output.is_file() or args.output.read_bytes() != body:
            output = Path(temp) / "snapshot.json"
            output.write_bytes(body)
            output.replace(args.output)
    print("Pinned", len(data["answers"]), "QEMU queries", bytes(data["digest"]).hex())


if __name__ == "__main__":
    main()
