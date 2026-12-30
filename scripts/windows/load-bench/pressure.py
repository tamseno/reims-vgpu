import json
import subprocess
from time import sleep


class Pressure:
    MODES = {
        "idle": (0, 0),
        "read": (500, 0),
        "passive": (500, 1),
        "burst": (5000, 0),
        "login": (500, 0),
        "login-passive": (500, 1),
        "queue": (0, 0),
        "utility": (500, 0),
        "steady": (500, 1),
        "equal": (400, 0),
    }

    def __init__(self, mode, probe=False):
        self.mode = mode
        self.probe = (
            12
            if mode in ("login", "login-passive", "queue", "utility", "steady", "equal")
            else int(probe)
        )
        self.tier = "utility" if mode in ("utility", "steady", "equal") else "throttle"
        self.pacing = "paced" if mode == "equal" else "continuous"
        self.result = {}
        self.reader = None

    def __enter__(self):
        rate, policy = self.MODES[self.mode]
        if rate or self.probe:
            self.reader = subprocess.Popen(
                [
                    "./Pressure",
                    str(rate),
                    str(policy),
                    str(self.probe),
                    self.tier,
                    self.pacing,
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
            if self.reader.stdout.readline().strip() != b"ready":
                self.reader.communicate(timeout=4)
                raise RuntimeError("pressure failed to start")
            sleep(0.035)
        return self

    def __exit__(self, kind, value, tb):
        if not self.reader:
            return
        data = self.reader.communicate(timeout=22)[0]
        if self.reader.returncode:
            raise RuntimeError("read verification failed")
        self.result = json.loads(data)
        if self.MODES[self.mode][0] and not self.result["count"]:
            raise RuntimeError("no pressure I/O")
        samples = self.result["per_lane"]
        if len(samples) != self.probe or sum(samples) != self.result["probe_count"]:
            raise RuntimeError("incomplete pressure results")
        if samples and not min(samples) and self.pacing == "continuous":
            raise RuntimeError("missing a load thread")
        if self.pacing == "paced" and abs(self.result["iops"] - 400) > 20:
            raise RuntimeError("load rate out of tolerance")
