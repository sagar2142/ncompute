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
import os
import sys
import time
from typing import Any

__all__ = [
    "progress", "result", "log", "job_id", "epoch", "partition", "shard_range", "is_reduce", "partials",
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
