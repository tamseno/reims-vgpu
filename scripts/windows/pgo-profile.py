"""Compare indexed LLVM profiles locally, without printing names, counters or paths."""
from collections import Counter
from hashlib import sha256
from pathlib import Path
import re
import subprocess
import sys


def need(condition):
    if not condition:
        raise ValueError


def shape(data, trained):
    lines = iter(data.splitlines())
    need(next(lines) == b"Counters:")
    functions = Counter()
    required = {b"rvg_graphics_", b"reims_vgpu", b"metal2vulkan_runtime"}
    sites = total = 0
    row = next(lines)
    while row.startswith(b"  "):
        need(row.endswith(b":") and len(row) > 3)
        name = row[2:-1]
        cfg = re.fullmatch(rb"    Hash: 0x([0-9a-fA-F]{16})", next(lines))
        count = re.fullmatch(rb"    Counters: ([0-9]+)", next(lines))
        blocks = re.fullmatch(rb"    Block counts: \[([0-9, ]+)\]", next(lines))
        need(cfg and count and blocks)
        vals = blocks[1].split(b", ")
        need(len(vals) == int(count[1]) and all(v.isdigit() for v in vals))
        mass = sum(map(int, vals))
        if mass:
            required = {key for key in required if key not in name}
        functions[sha256(name).digest(), cfg[1], len(vals)] += 1
        total += mass
        sites += len(vals)
        row = next(lines)
        if row.startswith(b"    Block uniformity: ["):
            row = next(lines)
    need(re.fullmatch(rb"Instrumentation level: IR +entry_first = [01] +instrument_loop_entries = [01]", row))
    counts = []
    for label in (b"Functions shown", b"Total functions", b"Maximum function count",
                  b"Maximum internal block count", b"Total number of blocks", b"Total count"):
        line = next(lines)
        field, sep, value = line.partition(b": ")
        need(field == label and sep and value.isdigit())
        counts.append(int(value))
    need(next(lines, None) is None and sites > 0 and counts[4:] == [sites, total])
    need(counts[0] == counts[1] == sum(functions.values()))
    need(not trained or not required)
    return row, functions


def inspect(tool, file, trained):
    path = Path(file)
    need(path.is_file() and path.resolve() == path.absolute())
    # llvmorg-23.1.0 llvm/include/llvm/ProfileData/InstrProf.h,
    # IndexedInstrProf::Magic. A renamed raw or text profile is not usable.
    with path.open("rb") as f:
        need(int.from_bytes(f.read(8), "little") == 0x8169666F72706CFF)
    result = subprocess.run([tool, "show", "--all-functions", "--counts", path], capture_output=True)
    need(result.returncode == 0 and not result.stderr)
    return shape(result.stdout, trained)


if __name__ == "__main__":
    try:
        need(len(sys.argv) == 4)
        _, tool, reference, candidate = sys.argv
        need(inspect(tool, reference, False) == inspect(tool, candidate, True))
    except (ValueError, OSError, MemoryError, StopIteration):
        raise SystemExit("Rejected PGO profile.") from None
