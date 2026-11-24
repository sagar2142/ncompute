"""Distributed object memory (Phase 12): named, immutable objects shared between jobs.

An explicit, slower tier than local memory, not transparent remote RAM.

Producer: write files into ``output_dir(name)`` (``/nc/out/objects/<name>/``). When the
workload exits successfully the agent stores the directory and publishes it as ``name``,
scoped to this job, or to its DISTRIBUTED group if this is a partition or reduce stage.

Consumer: list the object in the job spec (``objects: [{"scope": <job id>, "name": ...}]``;
a group's reduce stage gets every object its partitions published automatically). The
agent fetches it from the devices holding it before the workload starts, and it appears
read-only at ``input_dir(name)`` (``/nc/in/objects/<name>/``).
"""

from __future__ import annotations

import os
import re

from . import IN_DIR, OUT_DIR

_NAME = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")


def _check(name: str) -> str:
    if not _NAME.match(name):
        raise ValueError(f"object name {name!r}: 1–64 of a-z 0-9 . _ - (starting with a letter or digit)")
    return name


def output_dir(name: str) -> str:
    """Directory to fill with the object's files; published when the workload succeeds."""
    path = os.path.join(OUT_DIR, "objects", _check(name))
    os.makedirs(path, exist_ok=True)
    return path


def input_dir(name: str) -> str:
    """Where an input object was mounted (read-only)."""
    path = os.path.join(IN_DIR, "objects", _check(name))
    if not os.path.isdir(path):
        raise FileNotFoundError(f"object {name!r} is not an input of this job")
    return path


def inputs() -> list[str]:
    """Names of the input objects mounted for this job."""
    root = os.path.join(IN_DIR, "objects")
    return sorted(os.listdir(root)) if os.path.isdir(root) else []
