"""Cooperative checkpoints (app-protocol adapter, ADR-0008).

The agent requests a checkpoint by writing ``/nc/control/checkpoint.json``
(``{"seq": n, "pause": bool}``) and sending SIGUSR1. At a safe point the workload calls
``save()``: state goes to ``/nc/ckpt/<seq>.tmp/``, is fsynced, renamed to ``<seq>/``
(atomic), and announced with a ``state_digest`` (SHA-256 over every file). With
``pause``, ``save()`` then blocks until the agent writes ``/nc/control/resume.json``.
That happens when a migration is rolled back. On success the paused source is simply
stopped, and the destination continues.

On restore the agent materializes the checkpoint into ``/nc/ckpt/<seq>/`` and sets
``NC_RESTORE_SEQ``. ``restore()`` re-computes the digest (verifies the state) and announces
``restored``. With ``NC_HOLD=1`` (a migration destination) it then waits for the agent's
go-ahead before the workload continues, so the source stops before the destination resumes.

A pre-warmed destination starts before the source has checkpointed (``NC_RESTORE_WAIT=1``,
no ``NC_RESTORE_SEQ``). ``restore()`` announces ``restore_waiting`` and blocks until the agent
writes ``/nc/control/restore.json`` (``{"seq": n}``) after materializing the checkpoint. So
put imports and model construction *before* ``restore()``: that work then overlaps with the
source still running instead of adding to the interruption.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import signal
import time
from typing import Callable

from . import CKPT_DIR, CONTROL_DIR, _emit

REQUEST_FILE = os.path.join(CONTROL_DIR, "checkpoint.json")
RESUME_FILE = os.path.join(CONTROL_DIR, "resume.json")
RESTORE_FILE = os.path.join(CONTROL_DIR, "restore.json")


def state_digest(directory: str) -> str:
    """SHA-256 over (relative path, size, content) of every file, in sorted order."""
    h = hashlib.sha256()
    files = []
    for root, _dirs, names in os.walk(directory):
        for n in names:
            p = os.path.join(root, n)
            files.append((os.path.relpath(p, directory).replace(os.sep, "/"), p))
    for rel, p in sorted(files):
        h.update(rel.encode())
        h.update(os.path.getsize(p).to_bytes(8, "little"))
        with open(p, "rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                h.update(block)
    return h.hexdigest()


def _fsync_tree(directory: str) -> None:
    for root, _dirs, names in os.walk(directory):
        for n in names:
            with open(os.path.join(root, n), "rb") as f:
                os.fsync(f.fileno())


def _read_json(path: str) -> dict | None:
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


class Checkpointer:
    """Use one per process. Call ``should_checkpoint()`` at safe points."""

    def __init__(self, interval_s: float | None = None) -> None:
        self._signalled = False
        self._handled_seq = 0
        self._interval_s = interval_s
        self._last_save = time.monotonic()
        self._local_seq = 0
        try:
            signal.signal(signal.SIGUSR1, self._on_signal)
        except (ValueError, AttributeError):  # not the main thread / not POSIX
            pass
        # Tell the agent it may now signal/request checkpoints. Before this, SIGUSR1's
        # default action would terminate the process, so the agent never sends it early.
        _emit("checkpoint_ready")

    def _on_signal(self, _signum, _frame) -> None:
        self._signalled = True

    # ---------------------------------------------------------------- restore

    def restore(self) -> str | None:
        """If this execution resumes from a checkpoint, verify it and return its directory."""
        seq = os.environ.get("NC_RESTORE_SEQ")
        if not seq and os.environ.get("NC_RESTORE_WAIT") == "1":
            _emit("restore_waiting")
            while True:
                r = _read_json(RESTORE_FILE)
                if r is not None and "seq" in r:
                    seq = str(int(r["seq"]))
                    break
                time.sleep(0.05)
        if not seq:
            return None
        directory = os.path.join(CKPT_DIR, seq)
        if not os.path.isdir(directory):
            raise RuntimeError(f"restore requested but {directory} is missing")
        digest = state_digest(directory)
        self._handled_seq = max(self._handled_seq, int(seq))
        self._local_seq = int(seq)
        _emit("restored", seq=int(seq), state_digest=digest)
        if os.environ.get("NC_HOLD") == "1":
            self._wait_resume(lambda r: r.get("release") is True)
        return directory

    # ---------------------------------------------------------------- save

    def _request(self) -> dict | None:
        req = _read_json(REQUEST_FILE)
        if req and int(req.get("seq", 0)) > self._handled_seq:
            return req
        return None

    def should_checkpoint(self) -> bool:
        if self._signalled or self._request() is not None:
            return True
        return self._interval_s is not None and time.monotonic() - self._last_save >= self._interval_s

    def save(self, write: Callable[[str], None], step: int | None = None) -> int:
        """Write a checkpoint via ``write(tmp_dir)``. Returns the sequence number."""
        self._signalled = False
        req = self._request()
        if req is not None:
            seq, pause = int(req["seq"]), bool(req.get("pause", False))
        else:  # workload-initiated (periodic) checkpoint
            seq, pause = max(self._local_seq, self._handled_seq) + 1, False
        t0 = time.monotonic()
        final = os.path.join(CKPT_DIR, str(seq))
        tmp = final + ".tmp"
        shutil.rmtree(tmp, ignore_errors=True)
        os.makedirs(tmp)
        write(tmp)
        _fsync_tree(tmp)
        digest = state_digest(tmp)
        shutil.rmtree(final, ignore_errors=True)
        os.replace(tmp, final)
        self._handled_seq = max(self._handled_seq, seq)
        self._local_seq = seq
        self._last_save = time.monotonic()
        _emit(
            "checkpoint",
            seq=seq,
            step=step,
            state_digest=digest,
            create_ms=int((time.monotonic() - t0) * 1000),
            pause=pause,
        )
        if pause:
            # Migration in progress: hold here. Either the agent resumes us (rollback) or
            # stops this sandbox because the destination now owns the job.
            self._wait_resume(lambda r: int(r.get("seq", -1)) == seq)
        return seq

    def _wait_resume(self, ok: Callable[[dict], bool]) -> None:
        while True:
            r = _read_json(RESUME_FILE)
            if r is not None and ok(r):
                return
            time.sleep(0.1)
