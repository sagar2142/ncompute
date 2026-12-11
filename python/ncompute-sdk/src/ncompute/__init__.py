"""Ncompute workload SDK.

Workloads run inside the Ncompute sandbox. They talk to the node agent through a tiny
line protocol on stdout (``##NC <json>``) and a few well-known directories:

- ``/nc/in``     read-only inputs (your script and its data)
- ``/nc/out``    outputs; ``result.json`` is returned to the submitter
- ``/nc/ckpt``   checkpoints (see ``ncompute.checkpoint``)
- ``/nc/control`` agent → workload requests (checkpoint, resume)

Nothing here needs network access, and nothing reads host files.

On your own computer, ``ncompute.remote`` runs a Python function on your group's computers
through the Ncompute app (see ``ncompute.remoting``).
"""

from __future__ import annotations

import json
import math
import os
import re
import sys
import time
from typing import Any

__all__ = [
    "progress", "result", "log", "metric", "job_id", "epoch", "partition", "shard_range", "is_reduce", "partials",
    "OUT_DIR", "IN_DIR", "CKPT_DIR", "CONTROL_DIR",
]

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


_METRIC_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_./-]{0,63}")


def metric(values: "dict[str, float] | None" = None, /, *, step: int | None = None, **more: float) -> None:
    """Record numbers for this run's charts and for comparing trials of a sweep:

        ncompute.metric(loss=0.31, accuracy=0.88, step=epoch)
        ncompute.metric({"val/loss": 0.4}, step=epoch)      # names that are not Python names

    Names are 1-64 of letters, digits and ``_ . / -``; values are finite numbers; at most 32 per
    call. ``step`` is the training step or epoch (a whole number, 0 or more): without it, each
    call is the step after the previous one. Recording the same step again replaces it (as a
    run that resumes from a checkpoint does). A sweep can stop trials that fall behind on one
    of these metrics, so their computers go to the trials still waiting.
    """
    data = {**(values or {}), **more}
    if not data:
        raise ValueError("record at least one metric, like ncompute.metric(loss=0.3)")
    if len(data) > 32:
        raise ValueError("record at most 32 metrics in one call")
    clean = {}
    for name, value in data.items():
        if not isinstance(name, str) or not _METRIC_NAME.fullmatch(name):
            raise ValueError(f"metric name {name!r} must be 1-64 of letters, digits, _ . / -")
        if isinstance(value, bool) or not isinstance(value, (int, float)) and not hasattr(value, "__float__"):
            raise ValueError(f"metric {name} must be a number, not {type(value).__name__}")
        number = float(value)  # also numpy and torch scalars
        if not math.isfinite(number):
            raise ValueError(f"metric {name} is {number}: only finite numbers can be charted")
        clean[name] = number
    if step is not None and (isinstance(step, bool) or not isinstance(step, int) or step < 0):
        raise ValueError("step must be a whole number, 0 or more")
    _emit("metric", step=step, values=clean)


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


# ---------------------------------------------------------------- DISTRIBUTED jobs (Phase 5)

def partition() -> tuple[int, int] | None:
    """``(index, count)`` when this execution is one partition of a DISTRIBUTED job (index
    is 0-based), else ``None``."""
    i, k = os.environ.get("NC_PARTITION"), os.environ.get("NC_PARTITIONS")
    if i is None or k is None:
        return None
    return int(i), int(k)


def shard_range(n: int) -> range:
    """The contiguous slice of ``range(n)`` this partition owns (all of it outside a
    DISTRIBUTED job). Slices of all partitions cover ``range(n)`` exactly once."""
    p = partition()
    if p is None:
        return range(n)
    i, k = p
    return range(n * i // k, n * (i + 1) // k)


def is_reduce() -> bool:
    """This execution is the reduce stage of a DISTRIBUTED job."""
    return os.environ.get("NC_REDUCE") == "1"


def partials() -> list[Any]:
    """In the reduce stage: every partition's result, in partition order."""
    with open(os.path.join(IN_DIR, "partials.json"), encoding="utf-8") as f:
        return json.load(f)


_LAZY = {
    "remote": "remoting", "RemoteError": "remoting", "RemoteJob": "remoting", "RemoteFunction": "remoting",
    "Agent": "client", "AgentError": "client",
}


def __getattr__(name: str) -> Any:
    """Submitter-side helpers load on first use, so jobs inside the sandbox never import them."""
    if name in _LAZY:
        import importlib

        value = getattr(importlib.import_module(f".{_LAZY[name]}", __name__), name)
        globals()[name] = value
        return value
    raise AttributeError(f"module 'ncompute' has no attribute {name!r}")
