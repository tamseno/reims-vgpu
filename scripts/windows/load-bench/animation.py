"""Keep short diagnostics distinguishable from mirrored animation runs."""

import json
import math
from typing import NamedTuple


class Timing(NamedTuple):
    levels: tuple
    duration_ms: int
    settle_ms: int


def sequence(screen, levels, duration_ms, settle_ms):
    # The intermediate density can expose improvements hidden on a frame-rate plateau.
    if screen:
        return Timing((74, 82, 93, 128), 1800, 350)
    return Timing(tuple(levels), duration_ms, settle_ms)


def timing_ok(timing, host_seconds, guest_seconds):
    if not math.isfinite(host_seconds) or not math.isfinite(guest_seconds):
        return False
    duration = timing.duration_ms
    return (
        (duration - 10) / 1000 <= guest_seconds <= (duration + 100) / 1000
        and abs(host_seconds - guest_seconds) <= min(0.055, duration / 40000)
    )


def fingerprint(protocol, timing):
    digest = protocol.copy()
    digest.update(json.dumps(timing, separators=(",", ":")).encode("ascii"))
    return digest.hexdigest()[:16]
