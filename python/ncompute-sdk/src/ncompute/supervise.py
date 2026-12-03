"""In-sandbox lease supervisor (runs as the container entrypoint, under tini).

Starts the workload as a child process group, forwards signals to it, and enforces the
execution lease *inside the container*: the agent writes ``/nc/control/lease.json``
(``{"deadline_unix": <float>, "epoch": <int>}``) on every successful lease renewal. If
the deadline passes — the agent crashed, the machine lost its network, or the control
plane fenced this execution — the workload is stopped even though no one is left to
stop it from outside.

The workload cannot defeat this: ``/nc/control`` is mounted read-only, and if the
workload kills this supervisor, tini (PID 1) exits and the whole container stops.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import time

from . import CONTROL_DIR

LEASE_FILE = os.path.join(CONTROL_DIR, "lease.json")
TERM_GRACE_S = 5.0


_MISSING = object()


def _deadline(last: float | None):
    """Current deadline; ``_MISSING`` if the file does not exist; ``last`` if the file is
    momentarily unreadable (e.g. read during the agent's atomic replace)."""
    try:
        with open(LEASE_FILE, encoding="utf-8") as f:
            return float(json.load(f)["deadline_unix"])
    except FileNotFoundError:
        return _MISSING
    except (OSError, ValueError, KeyError, TypeError):
        return last


def _say(message: str) -> None:
    sys.stdout.write("##NC " + json.dumps({"event": "log", "message": message}) + "\n")
    sys.stdout.flush()


def _stop_group(child: subprocess.Popen) -> int:
    try:
        os.killpg(child.pid, signal.SIGTERM)
        child.wait(timeout=TERM_GRACE_S)
    except subprocess.TimeoutExpired:
        os.killpg(child.pid, signal.SIGKILL)
        child.wait()
    except ProcessLookupError:
        pass
    return 137


def command(argv: list[str]) -> list[str]:
    """The process to start: a script path as the first argument runs in its language's
    interpreter (``.py`` here; ``.js``, ``.mjs`` and ``.cjs`` in Node.js, which the Node
    worker image provides), so a project's entry script needs no command."""
    args = argv or ["/nc/in/main.py"]
    if args[0].endswith(".py"):
        return [sys.executable, "-u", *args]
    if args[0].endswith((".js", ".mjs", ".cjs")):
        return ["node", *args]
    return args


def main(argv: list[str]) -> int:
    child = subprocess.Popen(command(argv), start_new_session=True)

    def forward(signum, _frame):
        try:
            os.killpg(child.pid, signum)
        except ProcessLookupError:
            pass

    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGUSR1, signal.SIGUSR2, signal.SIGHUP):
        signal.signal(s, forward)

    last: float | None = None
    missing = 0
    while True:
        try:
            rc = child.wait(timeout=1.0)
            return rc if rc >= 0 else 128 - rc
        except subprocess.TimeoutExpired:
            pass
        d = _deadline(last)
        if d is _MISSING:
            missing += 1
            # Standalone runs (no agent) have no lease file: nothing to enforce. Once a
            # lease was seen, a persistently missing file means the lease is gone.
            if last is not None and missing >= 3:
                _say("lease file removed: stopping workload")
                return _stop_group(child)
            continue
        missing = 0
        if d is None:
            continue
        last = d
        if time.time() > d:
            _say("execution lease expired (agent unreachable or execution fenced): stopping workload")
            return _stop_group(child)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
