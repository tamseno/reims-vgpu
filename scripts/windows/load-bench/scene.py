import json
import subprocess
import sys

from pressure import Pressure
from visionguest import windows

if windows():
    raise RuntimeError("close guest windows")
for line in sys.stdin:
    config = json.loads(line)
    if config == "quit":
        break
    with Pressure(config["load"]) as load:
        with subprocess.Popen(
            ["./Orbit", "3700", "850", "0", "76", "128"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        ) as proc:
            for b in proc.stdout:
                row = json.loads(b)
                if row.get("type") in ["sample", "start"]:
                    print(json.dumps(row, separators=(",", ":")), flush=True)
            if proc.wait(timeout=12):
                raise RuntimeError("motion")
    print(json.dumps(dict(pressure=load.result)), flush=True)
