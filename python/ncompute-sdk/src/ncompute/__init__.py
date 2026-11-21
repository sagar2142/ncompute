"""Ncompute workload SDK.

Workloads run inside the Ncompute sandbox. They talk to the node agent through a tiny
line protocol on stdout (``##NC <json>``) and a few well-known directories:

- ``/nc/in``     read-only inputs (your script and its data)
- ``/nc/out``    outputs; ``result.json`` is returned to the submitter
- ``/nc/ckpt``   checkpoints (see ``ncompute.checkpoint``)
- ``/nc/control`` agent → workload requests (checkpoint, resume)

Nothing here needs network access, and nothing reads host files.
"""

from __future__ import annotations

import json
import os
import sys
import time
from typing import Any

__all__ = ["progress", "result", "log", "job_id", "epoch", "OUT_DIR", "IN_DIR", "CKPT_DIR", "CONTROL_DIR"]

IN_DIR = os.environ.get("NC_IN_DIR", "/nc/in")
OUT_DIR = os.environ.get("NC_OUT_DIR", "/nc/out")
CKPT_DIR = os.environ.get("NC_CKPT_DIR", "/nc/ckpt")
CONTROL_DIR = os.environ.get("NC_CONTROL_DIR", "/nc/control")

_PREFIX = "##NC "


def job_id() -> str | None:
    return os.environ.get("NC_JOB_ID")


def epoch() -> int | None:
    e = os.environ.get("NC_EPOCH")
    return int(e) if e is not None else None


def _emit(event: str, **fields: Any) -> None:
    line = json.dumps({"event": event, "t": time.time(), **fields}, separators=(",", ":"))
    sys.stdout.write(_PREFIX + line + "\n")
    sys.stdout.flush()


def progress(fraction: float, step: int | None = None, message: str | None = None) -> None:
    """Report progress in [0, 1]. Cheap; call as often as once per second."""
    f = max(0.0, min(1.0, float(fraction)))
    _emit("progress", fraction=f, step=step, message=message)


def log(message: str) -> None:
    """Structured log line (plain print() output is captured too)."""
    _emit("log", message=str(message))


def result(value: Any) -> str:
    """Write the job result (JSON-serializable, ≤ 1 MiB) and announce it."""
    os.makedirs(OUT_DIR, exist_ok=True)
    path = os.path.join(OUT_DIR, "result.json")
    tmp = path + ".tmp"
    data = json.dumps(value)
    if len(data.encode()) > 1 << 20:
        raise ValueError("result exceeds 1 MiB; write large outputs as files in /nc/out")
    with open(tmp, "w", encoding="utf-8") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)
    _emit("result", path="result.json", bytes=len(data))
    return path
