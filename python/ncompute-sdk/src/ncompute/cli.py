"""The ``ncompute`` command: run scripts and project folders on your group's computers.

    ncompute run train.py                        # runs on a computer of your group, shows its log
    ncompute run ./project --entry main.py -- --epochs 3
    ncompute run job.sh --on desk --cpu 4 --memory "8 GiB" -o results/
    ncompute jobs                                # recent jobs in your groups
    ncompute logs last --follow
    ncompute outputs 3f2a1c -o results/
    ncompute run train.py --after last           # runs once your newest job succeeded
    ncompute pipeline nightly.toml               # several steps, each after the ones it names
    ncompute metrics last                        # what ncompute.metric(...) recorded, per trial

It talks to the Ncompute app on this computer, like ``ncompute.remote``. A job is named by its
ID, the short ID that ``ncompute jobs`` shows, or ``last`` for your group's newest job.

Inside the job your files are in ``/nc/in/project`` and the working directory is ``/nc/out``:
files written there come back with the job (``ncompute outputs``), and ``result.json`` there
is the job's result.
"""

from __future__ import annotations

import argparse
import base64
import fnmatch
import json
import math
import os
import re
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, TextIO

from .client import Agent, AgentError
from .remoting import (CPU_IMAGE, GPU_IMAGE, PRIORITIES, RemoteError, _bytes, _raised, find_group, packages_setting,
                       placement)

__all__ = ["main", "follow", "collect_files", "build_spec", "resolve_job", "save_outputs", "unwrap"]

PYTORCH_CPU_IMAGE = "ncompute/worker-pytorch:2.14.1-cpu"
NODE_IMAGE = "ncompute/worker-node:26"
RUNTIMES: dict[str, tuple[str, tuple[str, ...]]] = {
    "python": (CPU_IMAGE, (".py",)),
    "pytorch": (PYTORCH_CPU_IMAGE, (".py",)),
    "cuda": (GPU_IMAGE, (".py",)),
    "node": (NODE_IMAGE, (".js", ".mjs", ".cjs")),
    "bash": (CPU_IMAGE, (".sh",)),
}
ENTRY_NAMES = ("main.py", "train.py", "run.py", "app.py", "main.mjs", "index.mjs", "index.js", "main.js", "run.sh", "main.sh")
TERMINAL = {"SUCCEEDED", "FAILED", "CANCELLED"}
PROJECT_DIR = "/nc/in/project"
POLL_SECONDS = 1.0

# The same files the app leaves out of a project folder: version control, environments,
# dependencies that cannot run elsewhere, and secrets.
_IGNORED_DIRS = {".git", ".svn", ".hg", ".ssh", ".aws", ".codex", ".venv", "venv", "node_modules", "__pycache__"}
_SECRET_FILE = re.compile(r"\.(?:pem|key|pfx|p12)$", re.IGNORECASE)
_ENV_FILE = re.compile(r"^\.env(?:\.|$)", re.IGNORECASE)
MAX_FILES = 512
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_REQUEST_BYTES = 15 * 1024 * 1024  # the app accepts 16 MiB; leave room for the job settings


class UsageError(Exception):
    """A mistake in what was asked: shown without a traceback."""


# ---------------------------------------------------------------- files and job settings

def _excluded(rel: str, patterns: list[str]) -> bool:
    parts = rel.split("/")
    if any(p.lower() in _IGNORED_DIRS or _ENV_FILE.match(p) for p in parts) or _SECRET_FILE.search(rel):
        return True
    return any(fnmatch.fnmatch(rel, pat) or any(fnmatch.fnmatch(p, pat) for p in parts) for pat in patterns)


def collect_files(target: Path, exclude: list[str] | None = None) -> tuple[dict[str, bytes], int]:
    """The files of a project folder (or one script) by portable path, and how many were left out."""
    patterns = exclude or []
    if target.is_file():
        return {target.name: target.read_bytes()}, 0
    if not target.is_dir():
        raise UsageError(f"{target} is not a file or folder")
    files: dict[str, bytes] = {}
    skipped = 0
    for root, dirs, names in os.walk(target):
        rel_root = Path(root).relative_to(target).as_posix()
        kept = []
        for d in sorted(dirs):
            rel = d if rel_root == "." else f"{rel_root}/{d}"
            if _excluded(rel, patterns) or os.path.islink(os.path.join(root, d)):
                skipped += 1
            else:
                kept.append(d)
        dirs[:] = kept
        for name in sorted(names):
            rel = name if rel_root == "." else f"{rel_root}/{name}"
            path = os.path.join(root, name)
            if _excluded(rel, patterns) or os.path.islink(path) or not os.path.isfile(path):
                skipped += 1
                continue
            if os.path.getsize(path) > MAX_FILE_BYTES:
                raise UsageError(f"{rel} is larger than 8 MiB. Leave it out with --exclude or share it as a dataset.")
            files[rel] = Path(path).read_bytes()
            if len(files) > MAX_FILES:
                raise UsageError(f"{target} has more than {MAX_FILES} files. Leave some out with --exclude.")
    if not files:
        raise UsageError(f"{target} has no files to send")
    return files, skipped


def default_entry(paths: list[str]) -> str:
    """main.py and similar names first, else the only script at the top of the folder."""
    lower = {p.lower(): p for p in paths}
    for name in ENTRY_NAMES:
        if name in lower:
            return lower[name]
    scripts = [p for p in paths if "/" not in p and p.endswith(tuple(e for _, exts in RUNTIMES.values() for e in exts))]
    if len(scripts) == 1:
        return scripts[0]
    found = ", ".join(scripts) or "none"
    raise UsageError(f"Say which script to run with --entry (scripts at the top of the folder: {found})")


def runtime_for(entry: str, runtime: str | None, gpu: bool) -> str:
    if runtime:
        if not entry.endswith(RUNTIMES[runtime][1]):
            raise UsageError(f"{entry} is not a {runtime} script ({', '.join(RUNTIMES[runtime][1])})")
        return runtime
    for name in (("cuda", "python") if gpu else ("python",)) + ("node", "bash"):
        if entry.endswith(RUNTIMES[name][1]):
            return name
    raise UsageError(f"Cannot run {entry}: use a .py, .js, .mjs, .cjs or .sh script")


def packages_for(runtime: str, target: Path, files: dict[str, bytes], *, names: str | None,
                 requirements: str | None, use_folder: bool) -> tuple[dict | None, str]:
    """The job's packages (ADR-0029) and where they came from: --packages, --requirements, or
    the folder's requirements.txt (Python, Bash) or package.json (Node.js)."""
    kind = "node" if runtime == "node" else "python"
    if names and requirements:
        raise UsageError("Use --packages or --requirements, not both")
    if names:
        return packages_setting(kind, names), "--packages"
    if requirements:
        path = Path(requirements)
        if not path.is_file():
            raise UsageError(f"{requirements} is not a file")
        lock = path.with_name("package-lock.json")
        return packages_setting(kind, manifest=path.read_text(encoding="utf-8"),
                                lock=lock.read_text(encoding="utf-8") if kind == "node" and lock.is_file() else None), path.name
    if not use_folder or not target.is_dir():
        return None, ""
    manifest = "package.json" if kind == "node" else "requirements.txt"
    if manifest not in files:
        return None, ""
    if kind == "node":
        deps = json.loads(files[manifest].decode("utf-8") or "{}").get("dependencies") or {}
        if not deps:
            return None, ""
    lock = files.get("package-lock.json") if kind == "node" else None
    return packages_setting(kind, manifest=files[manifest].decode("utf-8"),
                            lock=None if lock is None else lock.decode("utf-8")), manifest


def build_spec(*, name: str, entry: str, runtime: str, args: list[str], cpu: float, memory: int | str,
               gpu: int | str | None, retries: int, env: dict[str, str], placement_: dict,
               estimate_s: int | None, priority: str = "normal", packages: dict | None = None) -> dict:
    """The job settings for a project folder whose files are sent with the job."""
    gpu_bytes = None if gpu is None else _bytes(gpu)
    if runtime == "cuda" and gpu_bytes is None:
        gpu_bytes = 512 * 1024**2
    if gpu_bytes is not None and runtime != "cuda":
        raise UsageError("GPU jobs run Python in the PyTorch CUDA environment: leave out --runtime or use --runtime cuda")
    if runtime == "bash":
        # Bash is not an entry-script language: the folder is data, and the command runs the script.
        project = {"snapshot": None, "entry": None}
        command = ["bash", f"{PROJECT_DIR}/{entry}", *args]
    else:
        project = {"snapshot": None, "entry": entry}
        command = list(args)  # the entry script's arguments
    return {
        "name": name,
        "image": RUNTIMES[runtime][0],
        "command": command,
        "env": env,
        "resources": {
            "cpu_millicores": max(100, int(round(cpu * 1000))),
            "memory_bytes": _bytes(memory),
            "storage_bytes": 0,
            "gpu": None if gpu_bytes is None else {"vram_bytes": gpu_bytes},
        },
        "checkpoint": {"adapter": "none", "interval_seconds": None, "replicas": 2},
        "inputs": [],
        "mode": "AUTO",
        "placement": placement_,
        "estimate": {"class": f"cli-{runtime}", "reference_runtime_s": estimate_s, "work_units": None,
                     "long_running": False},
        "max_retries": retries,
        "network": False,
        "partitions": None,
        "inline_files": {},
        "project": project,
        "collect_outputs": True,
        **({} if priority == "normal" else {"priority": priority}),
        **({} if packages is None else {"packages": packages}),
    }


def encode_files(files: dict[str, bytes]) -> tuple[dict[str, str], int]:
    encoded = {path: base64.b64encode(data).decode("ascii") for path, data in files.items()}
    return encoded, sum(len(k) + len(v) for k, v in encoded.items())


def submit_files(agent: Agent, group_id: str, spec: dict, files: dict[str, bytes]) -> dict:
    encoded, size = encode_files(files)
    if size > MAX_REQUEST_BYTES:
        raise UsageError("The files add up to more than about 11 MiB. Leave some out with --exclude, "
                         "or share large data as a dataset in the app.")
    return agent.request("POST", f"/v1/rooms/{group_id}/workspace-jobs",
                         {"spec": spec, "files": encoded, "request_id": str(uuid.uuid4())})


# ---------------------------------------------------------------- watching a job

def new_lines(seen: list[str], tail: list[str]) -> list[str]:
    """Lines of `tail` (the job's latest log lines) after the ones already shown."""
    for k in range(min(len(seen), len(tail)), 0, -1):
        if seen[-k:] == tail[:k]:
            return tail[k:]
    return tail


def show_line(line: str, out: TextIO, err: TextIO) -> None:
    if line.startswith("[stderr] "):
        err.write(line[9:] + "\n")
        return
    if line.startswith("[event] "):
        try:
            event = json.loads(line[8:])
        except ValueError:
            event = {}
        if event.get("event") in ("progress", "result", "checkpoint_ready"):
            return
        if event.get("event") == "log":
            line = str(event.get("message", ""))
    out.write(line + "\n")


def _computer(job: dict) -> str | None:
    """Where the job runs, or ran last (a finished job holds no lease)."""
    runs = job.get("executions") or []
    return job.get("lease_holder_name") or (runs[-1].get("device_name") if runs else None)


# What a computer says while it gets a job's files: "Copying model: 1.2 GB of 3.1 GB (38%)".
_COPYING = re.compile(r"^Copying (.+): (.+) \((\d+)%\)$")


# "memory: requested 8589934592 B > schedulable 4294967296 B", as the group's host says it.
_LACKS = re.compile(r"(cpu|memory|storage|gpu\d+ VRAM): requested (\d+)(m| B) > schedulable (\d+)(?:m| B)")


def _in_words(reason: str) -> str:
    """The same with numbers that people read, and enough digits to see the difference."""
    def say(m: re.Match) -> str:
        what = {"cpu": "processor cores", "memory": "memory", "storage": "disk"}.get(m[1], "graphics memory")
        unit, per = ("", 1000) if m[3] == "m" else (" GiB", 1 << 30)
        asked, free = int(m[2]) / per, int(m[4]) / per
        digits = next((d for d in (1, 2) if f"{asked:.{d}f}" != f"{free:.{d}f}"), 3)
        return f"{what}: asks for {asked:.{digits}f}{unit}, {free:.{digits}f}{unit} free"
    return _LACKS.sub(say, reason)


def describe(job: dict, progress: bool = True) -> str:
    state = job["state"]
    where = _computer(job)
    copying = _COPYING.match(job.get("waiting_reason") or "")
    if state == "RUNNING" and copying:
        what, amount, share = copying.groups()
        return f"Copying {what} to {where or 'the computer'}" + (f": {amount} ({share}%)" if progress else "")
    if state in ("PENDING", "SCHEDULED") and job.get("waiting_reason"):
        why = _in_words(job["waiting_reason"])
        return why if why.startswith("Waiting") else f"Waiting: {why}"
    if state == "RUNNING":
        p = job.get("progress") or {}
        done = f" ({p['fraction']:.0%})" if progress and p.get("fraction") else ""
        return f"Running on {where}{done}" if where else f"Running{done}"
    if state == "FAILED":
        reason = job.get("error") or "failed"
        raised = _raised(job.get("log_tail") or [])
        return f"Failed: {raised} ({reason})" if raised else f"Failed: {reason}"
    return state.capitalize().replace("_", " ") + (f" on {where}" if where and state != "CANCELLED" else "")


def follow(agent: Agent, job_id: str, *, out: TextIO | None = None, err: TextIO | None = None,
           status: TextIO | None = None, poll: float | None = None) -> dict:
    """Show the job's log as it arrives (and its state changes on `status`) until it ends."""
    out, err = out or sys.stdout, err or sys.stderr
    poll = POLL_SECONDS if poll is None else poll
    status = status or err
    seen: list[str] = []
    said = None
    while True:
        job = agent.job(job_id)
        tail = job.get("log_tail") or []
        fresh, seen = new_lines(seen, tail), tail
        done = job["state"] in TERMINAL
        # Progress changes alone are not news: say only when the state or the reason changes.
        line = describe(job, progress=False)
        if not done and line != said:
            status.write(line + "\n")
            status.flush()
            said = line
        for line in fresh:
            show_line(line, out, err)
        out.flush()
        err.flush()
        if done:
            status.write(describe(job) + "\n")
            status.flush()
            return job
        time.sleep(poll)


def unwrap(result: Any) -> Any:
    """A remote function's or notebook cell's ``{"value": ...}``, else the result as written."""
    if isinstance(result, dict) and set(result) == {"value"}:
        return result["value"]
    return result


# ---------------------------------------------------------------- job IDs and outputs

def _groups(agent: Agent, want: str | None) -> list[dict]:
    if want is None:
        return agent.groups()
    return [find_group(agent, want, "--group NAME")]


def _history(agent: Agent, groups: list[dict], limit: int) -> list[dict]:
    items = []
    for g in groups:
        for item in agent.request("GET", f"/v1/rooms/{g['id']}/job-history?limit={limit}"):
            items.append({**item, "group": g["name"]})
    items.sort(key=lambda i: i.get("created_at") or "", reverse=True)
    return items[:limit]


def short_id(job_id: str) -> str:
    """The eight characters shown for a job. Job IDs are ordered by time (UUIDv7), so their first
    characters are the same for every job started in the same minute: the random end tells
    them apart."""
    return job_id.replace("-", "")[-8:]


def resolve_job(agent: Agent, ref: str, group: str | None = None) -> str:
    """A full job ID from an ID, its short form, its first characters, or ``last``."""
    try:
        return str(uuid.UUID(ref))
    except ValueError:
        pass
    recent = _history(agent, _groups(agent, group), 100)
    if ref.lower() in ("last", "latest"):
        if not recent:
            raise UsageError("No jobs yet")
        return recent[0]["id"]
    if len(ref) < 4 or not re.fullmatch(r"[0-9a-fA-F-]+", ref):
        raise UsageError(f"{ref!r} is not a job ID. Use the ID from 'ncompute jobs'.")
    key = ref.lower().replace("-", "")
    found = [i["id"] for i in recent if (h := i["id"].lower().replace("-", "")).startswith(key) or h.endswith(key)]
    if len(found) == 1:
        return found[0]
    if found:
        raise UsageError(f"{ref} matches {len(found)} jobs: give more of the ID")
    raise UsageError(f"No recent job has the ID {ref}")


def _safe_target(root: Path, rel: str) -> Path:
    parts = rel.replace("\\", "/").split("/")
    if not rel or rel.startswith("/") or any(p in ("", ".", "..") or ":" in p for p in parts):
        raise UsageError(f"Refusing the output path {rel!r}")
    target = root.joinpath(*parts)
    if root.resolve() not in target.resolve().parents:
        raise UsageError(f"Refusing the output path {rel!r}")
    return target


def save_outputs(agent: Agent, job_id: str, folder: Path, log: TextIO | None = None) -> list[Path]:
    """Download the files the job left in /nc/out into `folder`."""
    info = agent.request("GET", f"/v1/jobs/{job_id}/files")
    folder.mkdir(parents=True, exist_ok=True)
    saved = []
    for index, item in enumerate(info.get("outputs") or []):
        target = _safe_target(folder, item["path"])
        file = agent.request("GET", f"/v1/jobs/{job_id}/files/output/{index}")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(base64.b64decode(file["data"]))
        saved.append(target)
    if log is not None:
        if info.get("output_warning"):
            log.write(info["output_warning"] + "\n")
        log.write(f"Saved {len(saved)} output file{'s' * (len(saved) != 1)} to {folder}\n")
    return saved


# ---------------------------------------------------------------- commands

def _size(n: int) -> str:
    for unit in ("B", "KiB", "MiB", "GiB"):
        if n < 1024 or unit == "GiB":
            return f"{n:.0f} {unit}" if unit == "B" else f"{n:.1f} {unit}"
        n /= 1024
    return str(n)


def _age(stamp: str | None) -> str:
    if not stamp:
        return ""
    try:
        then = datetime.fromisoformat(stamp.replace("Z", "+00:00"))
    except ValueError:
        return stamp
    s = max(0, int((datetime.now(timezone.utc) - then).total_seconds()))
    for size, unit in ((86400, "d"), (3600, "h"), (60, "m")):
        if s >= size:
            return f"{s // size}{unit} ago"
    return f"{s}s ago"


def _table(rows: list[list[str]], out: TextIO) -> None:
    widths = [max(len(r[i]) for r in rows) for i in range(len(rows[0]))]
    for r in rows:
        out.write("  ".join(c.ljust(w) for c, w in zip(r, widths)).rstrip() + "\n")


def _print_result(value: Any, out: TextIO) -> None:
    if value is not None:
        out.write((value if isinstance(value, str) else json.dumps(value, indent=2)) + "\n")


def cmd_status(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    s = agent.status()
    cp = s.get("control_plane") or {}
    groups = agent.groups() if cp.get("signed_in_as") else []
    out.write(f"Ncompute app {s.get('agent_version')} on {s.get('device_name')}\n")
    out.write(f"Signed in: {'yes' if cp.get('signed_in_as') else 'no'}\n")
    out.write(f"Group host: {'connected' if cp.get('connected') else 'not connected'}\n")
    for g in groups:
        devices = [d for d in g.get("devices", []) if not d.get("revoked")]
        online = sum(1 for d in devices if d.get("online"))
        out.write(f"Group {g['name']}: {online} of {len(devices)} computers online\n")
    return 0


def cmd_computers(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    group = find_group(agent, a.group, "--group NAME")
    rows = [["NAME", "STATUS", "SYSTEM"]]
    for d in sorted(group.get("devices", []), key=lambda d: str(d.get("name", "")).lower()):
        if not d.get("revoked"):
            rows.append([d.get("name", d["id"]), "online" if d.get("online") else "offline",
                         f"{d.get('os', '')} {d.get('arch', '')}".strip()])
    _table(rows, out)
    return 0


def cmd_jobs(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    groups = _groups(agent, a.group)
    items = _history(agent, groups, a.limit)
    if a.json:
        out.write(json.dumps(items, indent=2) + "\n")
        return 0
    if not items:
        out.write("No jobs yet\n")
        return 0
    rows = [["ID", "STATE", "NAME", "COMPUTER", "STARTED"] + (["GROUP"] if len(groups) > 1 else [])]
    for i in items:
        rows.append([short_id(i["id"]), i["state"].lower(), i["name"], i.get("device_name") or "", _age(i.get("created_at"))]
                    + ([i["group"]] if len(groups) > 1 else []))
    _table(rows, out)
    return 0


def cmd_show(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job = agent.job(resolve_job(agent, a.job, a.group))
    if a.json:
        out.write(json.dumps(job, indent=2) + "\n")
        return 0
    p = job.get("progress") or {}
    fields = [
        ("Job", f"{job['name']} ({job['id']})"),
        ("State", describe(job)),
        # Why its last try ended, while it waits for the next one.
        ("Last try", job.get("error") if job["state"] in ("PENDING", "SCHEDULED", "RUNNING") else ""),
        ("Progress", f"{p.get('fraction', 0):.0%}" + (f" - {p['message']}" if p.get("message") else "") if p else ""),
        ("Attempts", f"{job.get('attempts', 0)} of {job.get('max_retries', 0) + 1}"),
        ("Packages", f"{job['environment']['summary']} ({job['environment']['state']})" if job.get("environment") else ""),
        ("After", ", ".join(f"{s['name']} ({s['state'].lower()})" for s in job.get("after_steps") or [])),
        ("Then", ", ".join(f"{s['name']} ({s['state'].lower()})" for s in job.get("next_steps") or [])),
        ("Submitted", _age(job.get("created_at"))),
        ("Finished", _age(job.get("finished_at"))),
    ]
    for label, value in fields:
        if value:
            out.write(f"{label + ':':<11}{value}\n")
    if job["state"] == "SUCCEEDED" and job.get("result") is not None:
        out.write("Result:\n")
        _print_result(unwrap(job["result"]), out)
    return 0


def cmd_logs(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    if a.follow:
        job = follow(agent, job_id, out=out)
        return 0 if job["state"] == "SUCCEEDED" else 1
    for line in agent.job(job_id).get("log_tail") or []:
        show_line(line, out, sys.stderr)
    return 0


def cmd_cancel(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    agent.cancel(job_id)
    out.write(f"Cancelled {short_id(job_id)}\n")
    return 0


def cmd_result(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job = agent.job(resolve_job(agent, a.job, a.group))
    if job["state"] != "SUCCEEDED":
        sys.stderr.write(describe(job) + "\n")
        return 1
    _print_result(unwrap(job.get("result")), out)
    return 0


def _num(v: float) -> str:
    return f"{v:.4g}"


def cmd_metrics(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    data = agent.request("GET", f"/v1/jobs/{job_id}/metrics")
    if a.json:
        out.write(json.dumps(data, indent=2) + "\n")
        return 0
    runs = data.get("runs") or []
    names = sorted({n for r in runs for n in r.get("series", {})})
    if not names:
        out.write("No metrics recorded. Record them in the job with ncompute.metric(loss=..., step=...).\n")
        return 0
    job = agent.job(job_id)
    plan = (job.get("spec") or {}).get("plan") or {}
    label = "TRIAL" if plan.get("kind") == "sweep" else "RUN"
    rows = [[label, "STATE"] + [f"{n} (last, best)" for n in names]]
    for r in runs:
        cells = [r["name"], r["state"].lower()]
        for n in names:
            points = r.get("series", {}).get(n) or []
            if not points:
                cells.append("—")
                continue
            values = [v for _, v in points]
            step, last = points[-1]
            cells.append(f"{_num(last)} @{step}, {_num(min(values))}..{_num(max(values))}")
        rows.append(cells)
    _table(rows, out)
    stopped = [r["name"] for r in runs if r["state"] == "CANCELLED"]
    if stopped and plan.get("stop_early"):
        sys.stderr.write(f"Stopped early: {', '.join(stopped)}\n")
    return 0


def cmd_outputs(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    if a.output:
        save_outputs(agent, job_id, Path(a.output), sys.stderr)
        return 0
    info = agent.request("GET", f"/v1/jobs/{job_id}/files")
    files = info.get("outputs") or []
    if not files:
        out.write("No output files\n")
    else:
        _table([["SIZE", "FILE"]] + [[_size(f["bytes"]), f["path"]] for f in files], out)
    if info.get("output_warning"):
        sys.stderr.write(info["output_warning"] + "\n")
    return 0


def cmd_run(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    target = Path(a.target)
    files, skipped = collect_files(target, a.exclude)
    if target.is_file():
        if a.entry:
            raise UsageError("--entry is for folders: name the script itself instead")
        entry = target.name
    else:
        entry = a.entry.replace("\\", "/") if a.entry else default_entry(sorted(files))
        if entry not in files:
            raise UsageError(f"{entry} is not in {target}")
    runtime = runtime_for(entry, a.runtime, a.gpu is not None)
    env = {}
    for item in a.env:
        key, sep, value = item.partition("=")
        if not sep or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
            raise UsageError(f"--env takes NAME=VALUE, not {item!r}")
        env[key] = value
    packages, source = packages_for(runtime, target, files, names=a.packages, requirements=a.requirements,
                                    use_folder=not a.no_packages)
    group = find_group(agent, a.group, "--group NAME")
    spec = build_spec(
        name=a.name or (target.resolve().name if target.is_dir() else target.stem), entry=entry,
        runtime=runtime, args=a.args, cpu=a.cpu, memory=a.memory, gpu=a.gpu, retries=a.retries, env=env,
        placement_=placement(group, a.on or None), estimate_s=a.estimate, priority=a.priority, packages=packages,
    )
    if a.after:
        spec["after"] = list(dict.fromkeys(resolve_job(agent, ref, a.group) for ref in a.after))
    if a.serve is not None:
        if not 1024 <= a.serve <= 65535:
            raise UsageError("--serve takes a port from 1024 to 65535 (the program listens on 127.0.0.1)")
        spec["service"] = {"port": a.serve, "share": a.share}
        spec["estimate"]["long_running"] = True
    job = submit_files(agent, group["id"], spec, files)
    note = f", {skipped} left out" if skipped else ""
    sys.stderr.write(f"Started {short_id(job['id'])} in {group['name']} ({len(files)} file{'s' * (len(files) != 1)}{note})\n")
    if job.get("environment"):
        state = "ready" if job["environment"].get("state") == "ready" else "installed once for the group first"
        sys.stderr.write(f"Packages from {source}: {job['environment']['summary']} ({state})\n")
    if a.detach:
        out.write(job["id"] + "\n")
        return 0
    if a.serve is not None:
        job = wait_ready(agent, job["id"], status=sys.stderr)
        open_service(agent, job, port=0, browser=False, out=out)
        sys.stderr.write(f"Serving. Stop it with 'ncompute stop {short_id(job['id'])}' (its files are kept).\n")
        return 0
    try:
        job = follow(agent, job["id"], out=out)
    except KeyboardInterrupt:
        sys.stderr.write(f"\nStopped watching; the job keeps running. "
                         f"See it with 'ncompute logs {short_id(job['id'])} -f', stop it with 'ncompute cancel {short_id(job['id'])}'.\n")
        return 130
    if job["state"] != "SUCCEEDED":
        return 1
    _print_result(unwrap(job.get("result")), out)
    if a.output:
        save_outputs(agent, job["id"], Path(a.output), sys.stderr)
    return 0


# ---------------------------------------------------------------- services

NOTEBOOK_PACKAGES = "jupyterlab==4.6.7"
MODEL_PACKAGES = "transformers==5.27.1"
DEFAULT_MODEL = "Qwen/Qwen2.5-0.5B-Instruct"
MODEL_PORT = 8000
NOTEBOOK_PORT = 8888
MODEL_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,95}/[A-Za-z0-9][A-Za-z0-9._-]{0,95}$")
SERVICE_WAIT_S = 3600.0


def _script(name: str) -> str:
    """A launcher shipped with this package, sent with the job as its main.py."""
    return Path(__file__).with_name(name).read_text(encoding="utf-8")


def service_spec(*, name: str, image: str, program: str, args: list[str], port: int, share: str, cpu: float,
                 memory: int | str, gpu: int | str | None, placement_: dict, env: dict[str, str] | None = None,
                 packages: dict | None = None, objects: list[dict] | None = None, outputs: bool = True,
                 modules: dict[str, str] | None = None) -> dict:
    """A job that serves `port` until it is stopped (`ncompute stop`)."""
    return {
        "name": name,
        "image": image,
        "command": ["/nc/in/main.py", *args],
        "env": env or {},
        "resources": {
            "cpu_millicores": max(100, int(round(cpu * 1000))),
            "memory_bytes": _bytes(memory),
            "storage_bytes": 0,
            "gpu": None if gpu is None else {"vram_bytes": _bytes(gpu)},
        },
        "checkpoint": {"adapter": "none", "interval_seconds": None, "replicas": 2},
        "inputs": [],
        "mode": "AUTO",
        "placement": placement_,
        "estimate": {"class": "service", "reference_runtime_s": None, "work_units": None, "long_running": True},
        "max_retries": 2,
        "network": False,
        "partitions": None,
        "inline_files": {"main.py": program, **(modules or {})},
        "objects": objects or [],
        "collect_outputs": outputs,
        "service": {"port": port, "share": share},
        **({} if packages is None else {"packages": packages}),
    }


def service_url(job: dict, forward: dict) -> str:
    """The address to open: a notebook's carries its token."""
    url = forward["url"]
    token = ((job.get("spec") or {}).get("env") or {}).get("NC_NOTEBOOK_TOKEN")
    return f"{url}lab?token={token}" if token else url


def wait_ready(agent: Agent, job_id: str, *, status: TextIO, poll: float | None = None,
               timeout: float = SERVICE_WAIT_S, waiting_on: str | None = None) -> dict:
    """Wait until the service accepts connections; say what it waits for meanwhile. With
    `waiting_on`, an earlier job (a model download) is described while it runs."""
    poll = POLL_SECONDS * 2 if poll is None else poll
    said = None
    deadline = time.monotonic() + timeout
    while True:
        job = agent.job(job_id)
        if job["state"] in TERMINAL:
            raise UsageError(f"The service ended before it was ready: {describe(job)}")
        if job.get("stopping"):
            raise UsageError("The service is stopping.")
        line = None
        if waiting_on and job["state"] == "PENDING":
            first = agent.job(waiting_on)
            if first["state"] in ("FAILED", "CANCELLED"):
                raise UsageError(f"{first['name']}: {describe(first)}")
            if first["state"] not in TERMINAL:
                p = first.get("progress") or {}
                msg = f" {p.get('message')}" if p.get("message") else ""
                line = f"{first['name']}: {describe(first, progress=False)}{msg}"
        if line is None and job["state"] == "RUNNING":
            st = agent.service(job_id)
            if st.get("ready"):
                return job
            where = job.get("lease_holder_name") or "its computer"
            line = f"Starting on {where}…"
        if line is None:
            line = describe(job, progress=False)
        if line != said:
            status.write(line + "\n")
            status.flush()
            said = line
        if time.monotonic() > deadline:
            raise UsageError("The service is still not ready. Check it with 'ncompute logs " + short_id(job_id) + "'.")
        time.sleep(poll)


def open_service(agent: Agent, job: dict, *, port: int, browser: bool, out: TextIO, quiet: bool = False) -> str:
    try:
        forward = agent.open_service(job["id"], port)
    except AgentError as e:
        if port and e.status == 400 and "listen" in str(e):
            sys.stderr.write(f"Port {port} is taken on this computer; using another one.\n")
            forward = agent.open_service(job["id"], 0)
        else:
            raise
    url = service_url(job, forward)
    if not quiet:
        out.write(url + "\n")
        out.flush()
    if browser:
        import webbrowser

        webbrowser.open(url)
    return url


def cmd_open(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    job = agent.job(job_id)
    if not (job.get("spec") or {}).get("service"):
        raise UsageError("That job does not serve a port: only services can be opened.")
    if not a.no_wait:
        job = wait_ready(agent, job_id, status=sys.stderr)
    open_service(agent, job, port=a.port, browser=not a.no_browser, out=out)
    return 0


def cmd_stop(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job_id = resolve_job(agent, a.job, a.group)
    job = agent.stop(job_id)
    if job["state"] == "CANCELLED":
        out.write(f"Cancelled {short_id(job_id)} (it had not started)\n")
        return 0
    out.write(f"Stopping {short_id(job_id)}; its files are kept\n")
    if not a.output:
        return 0
    job = follow(agent, job_id, out=open(os.devnull, "w"), status=sys.stderr)
    if job["state"] != "SUCCEEDED":
        return 1
    save_outputs(agent, job_id, Path(a.output), sys.stderr)
    return 0


def _runtime_image(runtime: str, gpu: str | None) -> tuple[str, str | None]:
    if gpu is not None or runtime == "cuda":
        return GPU_IMAGE, gpu or "512 MiB"
    return RUNTIMES[runtime][0], None


def cmd_notebook(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    import secrets

    group = find_group(agent, a.group, "--group NAME")
    image, gpu = _runtime_image(a.runtime, a.gpu)
    extra = [p for p in re.split(r"[\s,]+", a.packages or "") if p]
    packages = packages_setting("python", [NOTEBOOK_PACKAGES, *extra])
    spec = service_spec(
        name=a.name or "Notebook", image=image, program=_script("_serve_notebook.py"), args=[str(NOTEBOOK_PORT)],
        port=NOTEBOOK_PORT, share="me", cpu=a.cpu, memory=a.memory, gpu=gpu,
        placement_=placement(group, a.on or None), env={"NC_NOTEBOOK_TOKEN": secrets.token_hex(24)},
        packages=packages,
    )
    job = agent.submit(group["id"], spec)
    sys.stderr.write(f"Started notebook {short_id(job['id'])} in {group['name']}. Notebooks are saved in its folder; "
                     f"'ncompute stop {short_id(job['id'])} -o FOLDER' stops it and saves them here.\n")
    if a.detach:
        out.write(job["id"] + "\n")
        return 0
    job = wait_ready(agent, job["id"], status=sys.stderr)
    open_service(agent, job, port=a.port, browser=not a.no_browser, out=out)
    return 0


def _parameters(model: str, size_bytes: int | None) -> float:
    m = re.search(r"(?:^|[^a-z0-9.])(?:(\d+)x)?(\d+(?:\.\d+)?)([bm])(?![a-z0-9])", model.rsplit("/", 1)[-1], re.I)
    if m:
        return int(m[1] or 1) * float(m[2]) * (1e9 if m[3].lower() == "b" else 1e6)
    return size_bytes / 2 if size_bytes else 0.6e9


def model_needs(model: str, gpu: bool, size_bytes: int | None = None) -> tuple[int, int | None]:
    """The memory and graphics memory a model server needs, in bytes (the same sums as the app and
    the VS Code extension).

    A processor computes with 4 bytes per parameter, a graphics card with 2; the rest is PyTorch
    itself and room for the conversation. The number of parameters is read from the name ("1.5B",
    "8x7B"); `size_bytes`, the downloaded files (2 bytes per parameter), stands in when it is not
    there.
    """
    parameters = _parameters(model, size_bytes)
    gib = 1024**3
    quarter = 256 * 1024**2

    def halves(n: float) -> int:
        return math.ceil(n / gib * 2) * gib // 2

    if not gpu:
        return halves(parameters * 4 * 1.1 + gib), None
    return halves(parameters * 2 + 2 * gib), math.ceil((parameters * 2 * 1.1 + 0.6 * gib) / quarter) * quarter


def _earlier_download(agent: Agent, group: dict, model: str, revision: str | None = None) -> tuple[str, int | None] | None:
    """A model download of the group that succeeded and whose files are still held, and their size;
    with `revision`, of that version of the model."""
    try:
        listed = agent.request("GET", f"/v1/rooms/{group['id']}/models").get("copies") or []
    except AgentError:  # a group host from before the list of models
        listed = []
    for c in listed:
        if c["model"] == model and c.get("computers") and (not revision or (c.get("revision") or revision) == revision):
            return c["download"], c.get("size_bytes")
    # The list names the newest copy of a model only: an earlier version is found in the history.
    for job in _history(agent, [group], 100):
        if job.get("name") != f"Model download: {model}" or job.get("state") != "SUCCEEDED":
            continue
        full = agent.job(job["id"])
        if revision and (full.get("result") or {}).get("revision", revision) != revision:
            continue
        for o in full.get("objects") or []:
            if o.get("name") == "model" and o.get("holders"):
                return job["id"], o.get("size_bytes")
    return None


def model_specs(model: str, *, cpu: float, memory: int | str, gpu: int | str | None, share: str,
                placement_: dict, objects: list[dict], name: str | None = None, bits: int = 16) -> tuple[dict, dict]:
    """The download job and the serving job of a shared model; with `name`, of a taught one: its
    `objects` are the model and what was added to it, and it may be held in 4 `bits`."""
    image = GPU_IMAGE if gpu is not None else PYTORCH_CPU_IMAGE
    serve = service_spec(
        name=f"Model: {name or model}", image=image, program=_script("_serve_model.py"),
        args=["--model", "/nc/in/objects/model", "--name", name or model, "--port", str(MODEL_PORT),
              "--threads", str(max(1, int(cpu))), *(["--adapter", "/nc/in/objects/adapter"] if name else []),
              *(["--bits", "4"] if name and bits == 4 else [])],
        modules={"_lora.py": _script("_lora.py")} if name else None,
        port=MODEL_PORT, share=share, cpu=cpu, memory=memory, gpu=gpu, placement_=placement_,
        packages=packages_setting("python", [MODEL_PACKAGES]), objects=objects, outputs=False,
    )
    return download_spec(model), serve


def download_spec(model: str, revision: str | None = None) -> dict:
    """The job that fetches a model for the group."""
    download = {
        **service_spec(name=f"Model download: {model}", image=CPU_IMAGE, program=_script("_fetch_model.py"),
                       args=[model, *([revision] if revision else [])], port=MODEL_PORT, share="me", cpu=1,
                       memory="512 MiB", gpu=None,
                       placement_={"prefer_device": None, "avoid_devices": [], "pin_device": None}, outputs=False),
        "network": True,
        "estimate": {"class": "model-download", "reference_runtime_s": 600, "work_units": None,
                     "long_running": False},
    }
    del download["service"]
    return download


def _taught(agent: Agent, group: dict) -> list[dict]:
    """The models members taught (or are teaching), newest first."""
    found = agent.request("GET", f"/v1/rooms/{group['id']}/models").get("taught")
    if found is None:
        raise UsageError("The group host runs an older Ncompute that does not keep taught models. Update it first.")
    return found


def cmd_model(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    model = a.model
    group = find_group(agent, a.group, "--group NAME")
    objects, name, revision, bits = [], None, None, 16
    if not MODEL_ID.match(model):
        taught = next((t for t in _taught(agent, group) if t["name"].lower() == model.lower() and t["state"] == "SUCCEEDED"), None) \
            if TAUGHT_NAME.fullmatch(model) else None
        if taught is None:
            raise UsageError(f"{model!r} is not a Hugging Face model name like {DEFAULT_MODEL}, nor a model your group taught")
        name, model = taught["name"], taught["base"]
        revision = (taught.get("result") or {}).get("revision")
        objects = [{"scope": taught["job"], "name": "adapter"}]
    where = placement(group, a.on or None)
    earlier = None if a.download else _earlier_download(agent, group, model, revision)
    waiting_on = None
    memory, vram = model_needs(model, a.gpu is not None, earlier[1] if earlier else None)
    resources = {"cpu": a.cpu, "memory": a.memory or memory, "gpu": vram if a.gpu == "auto" else a.gpu}
    if name and a.gpu is not None:  # it answers where it was taught, also in as little graphics memory
        small = teach_needs(model, True, 0, earlier[1] if earlier else None)
        if a.gpu == "auto" and small[1] <= _shared_vram(group, where) < vram:
            resources["gpu"] = small[1]
        resources["memory"] = a.memory or small[0]
        bits = 4 if _bytes(resources["gpu"]) < vram else 16
    if earlier:
        _, serve = model_specs(model, **resources, share=a.share, placement_=where, name=name, bits=bits,
                               objects=[{"scope": earlier[0], "name": "model"}, *objects])
        job = agent.submit(group["id"], serve)
        sys.stderr.write(f"Starting {name or model} from the group's copy ({short_id(job['id'])})\n")
    else:
        _, serve = model_specs(model, **resources, share=a.share, placement_=where, objects=objects, name=name, bits=bits)
        body = {"name": f"model {name or model}"[:80], "request_id": str(uuid.uuid4()), "steps": [
            {"key": "download", "spec": download_spec(model, revision), "after": [], "objects": []},
            {"key": "serve", "spec": serve, "after": [], "objects": [{"step": "download", "name": "model"}]},
        ]}
        pipeline = agent.request("POST", f"/v1/rooms/{group['id']}/pipelines", body)
        steps = {s["key"]: s["job"] for s in pipeline["steps"]}
        job, waiting_on = steps["serve"], steps["download"]["id"]
        sys.stderr.write(f"Downloading {model} once for the group (it needs a computer that allows network "
                         f"access), then starting it ({short_id(job['id'])})\n")
    if a.detach:
        out.write(job["id"] + "\n")
        return 0
    job = wait_ready(agent, job["id"], status=sys.stderr, waiting_on=waiting_on)
    url = open_service(agent, job, port=a.port, browser=False, out=out, quiet=True)
    out.write(f"{name or model} is ready.\n"
              f"  OpenAI-compatible API: {url}v1   (model \"{name or model}\", any API key)\n"
              f"  Everyone in {group['name']} can use it: 'ncompute open {short_id(job['id'])}' on their computer.\n"
              f"  Stop it with 'ncompute stop {short_id(job['id'])}'.\n")
    return 0


# ---------------------------------------------------------------- teaching a model

TEAM_PORT = 8790  # other computers help a training over it (_team.py)
TAUGHT_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9 ._-]{0,39}")
EXAMPLE_FILES = (".jsonl", ".json", ".csv", ".tsv", ".txt", ".md")


def _shared_vram(group: dict, where: dict) -> int:
    """The most graphics memory one online computer of the group shares, of those a job may use."""
    allowed = {*(where.get("only_devices") or []), *filter(None, [where.get("pin_device")])}
    return max((g["vram_bytes"]["contributed"] for d in group["devices"]
                if d.get("online") and (not allowed or d["id"] in allowed)
                for g in (d.get("capacity") or {}).get("gpus", []) if g.get("shared")), default=0)


def teach_needs(model: str, gpu: bool, shared: int = 0, size_bytes: int | None = None) -> tuple[int, int | None]:
    """The memory and graphics memory to teach a model, in bytes (the same sums as the app).

    On a card: what the model takes in 4 bits with its add-on at least (measured with 0.5B, 1.5B
    and 3B on an RTX 3050), and up to what it can use to go faster, of what is `shared`.
    """
    parameters = _parameters(model, size_bytes)
    gib, quarter = 1024**3, 256 * 1024**2
    if not gpu:
        return math.ceil((parameters * 4 * 1.2 + 2.5 * gib) / gib * 2) * gib // 2, None
    least = math.ceil((parameters * 0.95 + 460 * 1024**2) / quarter) * quarter
    best = math.ceil((parameters * 2.1 + 3 * gib) / quarter) * quarter
    return 3 * gib, max(least, min(best, shared // quarter * quarter))


def teach_request(name: str, model: str, files: dict[str, bytes], *, effort: str, cpu: float, memory: int | str,
                  gpu: int | str | None, placement_: dict, earlier: str | None, seed: int = 0) -> dict:
    """Teaching as a pipeline: the model's download if the group has no copy, then the training."""
    vram = None if gpu is None else _bytes(gpu)
    spec = {
        **service_spec(
            name=f"Teach: {name}", image=GPU_IMAGE if vram else PYTORCH_CPU_IMAGE,
            program=_script("_finetune_model.py"),
            modules={"_lora.py": _script("_lora.py"), "_team.py": _script("_team.py")},
            args=["--base", model, "--name", name, "--effort", effort, "--threads", str(max(1, int(cpu))),
                  *(["--seed", str(seed)] if seed else []), *(["--vram", str(vram // 2**20)] if vram else []), "--team", str(TEAM_PORT)],
            port=MODEL_PORT, share="me", cpu=cpu, memory=memory, gpu=vram, placement_=placement_,
            packages=packages_setting("python", [MODEL_PACKAGES]),
            objects=[{"scope": earlier, "name": "model"}] if earlier else []),
        "project": {"snapshot": None, "entry": None},
        "team": {"port": TEAM_PORT},
        "checkpoint": {"adapter": "pytorch", "interval_seconds": 120, "replicas": 2},
        "estimate": {"class": "teach-model", "reference_runtime_s": None, "work_units": None, "long_running": True},
    }
    del spec["service"]
    encoded, size = encode_files(files)
    if size > MAX_REQUEST_BYTES:
        raise UsageError("The examples add up to more than about 11 MiB. Use fewer of them.")
    teach = {"key": "teach", "spec": spec, "after": [], "files": encoded,
             "objects": [] if earlier else [{"step": "download", "name": "model"}]}
    first = [] if earlier else [{"key": "download", "spec": download_spec(model), "after": [], "objects": []}]
    return {"name": f"teach {name}", "request_id": str(uuid.uuid4()), "steps": [*first, teach]}


def helper_spec(training: dict, placement_: dict | None = None, vram: int | None = None) -> dict:
    """The job that has another computer work with a training (docs/adr/0037): the same program, model
    and examples, in at most `vram` bytes of graphics memory. `training`: its job, as the group host
    shows it."""
    spec = training["spec"]
    if not spec.get("team"):
        raise UsageError("Only a training can be helped, by 'ncompute teach' or the app's Train page, with a group "
                         "host on this version of Ncompute or a newer one")
    if spec["team"].get("helps"):
        raise UsageError("This job helps a training itself: name the training")
    gpu = spec["resources"]["gpu"]
    if gpu and vram:
        gpu = {**gpu, "vram_bytes": min(vram, gpu["vram_bytes"])}
    return {**{k: v for k, v in spec.items() if k != "after"},
            "resources": {**spec["resources"], "gpu": gpu},
            "env": {k: v for k, v in spec["env"].items() if not k.startswith("NC_")},
            "name": spec["name"].replace("Teach: ", "Help: ", 1),
            "command": [*spec["command"], "--helps", *(["--vram", str(gpu["vram_bytes"] // 2**20)] if gpu else [])],
            "team": {"port": spec["team"]["port"], "helps": training["id"]},
            "checkpoint": {"adapter": "none", "interval_seconds": None, "replicas": 2},
            "placement": placement_ or spec["placement"],
            "estimate": {**spec["estimate"], "class": "teach-helper"}, "collect_outputs": False}


def _able(group: dict, where: dict, memory: int, vram: int | None) -> list[dict]:
    """The online computers that share enough for this, of those a job may use; the largest graphics
    card first."""
    allowed = {*(where.get("only_devices") or []), *filter(None, [where.get("pin_device")])}

    def card(d: dict) -> int:
        return max((g["vram_bytes"]["contributed"] for g in (d.get("capacity") or {}).get("gpus", []) if g.get("shared")), default=0)

    able = [d for d in group["devices"] if d.get("online") and (not allowed or d["id"] in allowed)
            and ((d.get("capacity") or {}).get("memory_bytes") or {}).get("contributed", 0) >= memory
            and (vram is None or card(d) >= vram)]
    return sorted(able, key=card, reverse=True)


def cmd_assist(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    training = agent.job(resolve_job(agent, a.job, a.group))
    group = find_group(agent, training["room_id"])
    where = placement(group, a.on or None)
    # What it needs at least, and up to what these computers share.
    command = training["spec"]["command"]
    base = command[command.index("--base") + 1] if "--base" in command else ""
    vram = teach_needs(base, True, _shared_vram(group, where))[1]
    job = agent.submit(group["id"], helper_spec(training, where, vram))
    sys.stderr.write(f"Another computer works on {training['name'].removeprefix('Teach: ')!r} as soon as one is free\n")
    out.write(job["id"] + "\n")
    return 0


def cmd_teach(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    from ._finetune_model import examples_of

    if not MODEL_ID.match(a.model):
        raise UsageError(f"{a.model!r} is not a Hugging Face model name like {DEFAULT_MODEL}")
    if not TAUGHT_NAME.fullmatch(a.name):
        raise UsageError("The name is 1-40 letters, digits, spaces and . _ -")
    target = Path(a.examples)
    files, _ = collect_files(target)
    files = {p: d for p, d in files.items() if p.lower().endswith(EXAMPLE_FILES)}
    if not files:
        raise UsageError(f"{target} has no examples: use {', '.join(EXAMPLE_FILES)}")
    count, problems = 0, []
    for path, data in files.items():
        found, wrong = examples_of(path, data.decode("utf-8-sig", errors="replace"))
        count += len(found)
        problems += wrong
    if not count:
        raise UsageError("No examples found. Give questions with answers (JSONL, JSON, CSV, or a text with Q: and A: "
                         "lines), or plain text." + (f" {problems[0]}." if problems else ""))
    for line in problems[:5]:
        sys.stderr.write(f"Left out: {line}\n")
    group = find_group(agent, a.group, "--group NAME")
    if any(t["name"].lower() == a.name.lower() and t["state"] not in ("FAILED", "CANCELLED") for t in _taught(agent, group)):
        raise UsageError(f"The group has a model called {a.name!r} already: choose another name")
    where = placement(group, a.on or None)
    shared = _shared_vram(group, where)
    earlier = _earlier_download(agent, group, a.model)
    size = earlier[1] if earlier else None
    memory, vram = teach_needs(a.model, not a.no_gpu, shared, size)
    helpers = 0
    if a.computers != 1:
        # All take the same amount, so that each can be the one that trains.
        memory, least = teach_needs(a.model, not a.no_gpu, 0, size)
        able = _able(group, where, _bytes(a.memory or memory), least)[:a.computers]
        if len(able) < max(2, a.computers or 2):
            raise UsageError(f"{len(able) or 'No'} online computer{'' if len(able) == 1 else 's'} of {group['name']} "
                             f"share{'s' if len(able) == 1 else ''} enough for this: {a.memory or memory / 1024**3:g} GiB memory"
                             + (f" and {least / 1024**3:g} GiB graphics memory" if least else ""))
        where = placement(group, [d["id"] for d in able])
        if least:
            vram = teach_needs(a.model, True, min(_shared_vram({"devices": [d]}, {}) for d in able), size)[1]
        helpers = len(able) - 1
    request = teach_request(a.name, a.model, files, effort=a.effort, cpu=a.cpu, memory=a.memory or memory,
                            gpu=None if a.no_gpu else a.gpu or vram, placement_=where, earlier=earlier and earlier[0], seed=a.seed)
    steps = {s["key"]: s["job"] for s in
             agent.request("POST", f"/v1/rooms/{group['id']}/pipelines", request)["steps"]}
    job = steps["teach"]
    for _ in range(helpers):
        agent.submit(group["id"], helper_spec(job))
    sys.stderr.write(f"Teaching {a.model} from {count} examples in {group['name']}"
                     f"{f' on {helpers + 1} computers' if helpers else ''} ({short_id(job['id'])})\n")
    if a.detach:
        out.write(job["id"] + "\n")
        return 0
    try:
        job = follow(agent, job["id"], out=out)
    except KeyboardInterrupt:
        sys.stderr.write(f"\nStopped watching; the training goes on. Stop it with 'ncompute cancel {short_id(job['id'])}'.\n")
        return 130
    if job["state"] != "SUCCEEDED":
        return 1
    for q in (job.get("result") or {}).get("answers", []):
        out.write(f"\n  {q['ask']}\n    before: {' '.join(q['before'].split())[:200]}\n    now:    {' '.join(q['after'].split())[:200]}\n")
    r = job.get("result") or {}
    if r.get("kept_aside") and r.get("right_after") is not None:
        out.write(f"\nOf {r['kept_aside']} examples it never practised, it answers {r.get('exact') or 0} word for word like yours, "
                  f"and gets {r['right_after']:.0%} of the words right (before: {r['right_before']:.0%}).\n")
    out.write(f"\n{a.name} is ready. Start it with 'ncompute model \"{a.name}\"{'' if a.no_gpu else ' --gpu'}', "
              "or chat with it in the app.\n")
    return 0


def _how_many(value: str) -> int | None:
    """A number of computers, or all that can."""
    if value.lower() == "all":
        return None
    if not value.isdigit() or not 1 <= int(value) <= 8:
        raise argparse.ArgumentTypeError("a number from 1 to 8, or all")
    return int(value)


# ---------------------------------------------------------------- pipelines

STEP_KEYS = {"name", "run", "entry", "runtime", "cpu", "memory", "gpu", "args", "env", "retries", "priority",
             "packages", "requirements", "no_packages", "on", "exclude", "after", "inputs", "estimate"}
STEP_NAME = re.compile(r"[a-z0-9_-]{1,40}")


def load_pipeline(path: Path) -> dict:
    """A pipeline file: TOML (Python 3.11 or newer) or JSON."""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as e:
        raise UsageError(f"Cannot read {path}: {e.strerror or e}") from None
    if path.suffix.lower() == ".json":
        try:
            data = json.loads(text)
        except ValueError as e:
            raise UsageError(f"{path.name} is not valid JSON: {e}") from None
    else:
        try:
            import tomllib
        except ModuleNotFoundError:
            raise UsageError("Reading TOML needs Python 3.11 or newer: write the pipeline as JSON instead") from None
        try:
            data = tomllib.loads(text)
        except tomllib.TOMLDecodeError as e:
            raise UsageError(f"{path.name} is not valid TOML: {e}") from None
    if not isinstance(data, dict):
        raise UsageError(f"{path.name} must describe a pipeline (a name and its steps)")
    return data


def pipeline_request(agent: Agent, group: dict, path: Path, data: dict) -> dict:
    """The pipeline's steps as jobs, with their files, for the app."""
    name = str(data.get("name") or path.stem)
    raw = data.get("step", data.get("steps"))
    if not isinstance(raw, list) or not raw:
        raise UsageError(f"{path.name} has no steps: add a [[step]] table for each")
    steps, total = [], 0
    for n, st in enumerate(raw, 1):
        if not isinstance(st, dict):
            raise UsageError(f"Step {n} must be a table of settings")
        unknown = sorted(set(st) - STEP_KEYS)
        if unknown:
            raise UsageError(f"Step {n} has unknown settings: {', '.join(unknown)}")
        key = str(st.get("name", ""))
        if not STEP_NAME.fullmatch(key):
            raise UsageError(f"Step {n} needs a name of 1-40 lowercase letters, digits, _ or -")
        if not st.get("run"):
            raise UsageError(f"Step {key} needs run = \"script.py\" (or a folder)")
        target = (path.parent / str(st["run"])).resolve()
        if not target.exists():
            raise UsageError(f"Step {key}: {st['run']} does not exist next to {path.name}")
        files, _ = collect_files(target, list(st.get("exclude", [])))
        if target.is_file():
            entry = target.name
        else:
            entry = str(st["entry"]).replace("\\", "/") if st.get("entry") else default_entry(sorted(files))
            if entry not in files:
                raise UsageError(f"Step {key}: {entry} is not in {st['run']}")
        gpu = st.get("gpu")
        gpu = "512 MiB" if gpu is True else (None if gpu in (None, False) else str(gpu))
        runtime = runtime_for(entry, st.get("runtime"), gpu is not None)
        packages, _ = packages_for(runtime, target, files, names=st.get("packages"), requirements=st.get("requirements"),
                                   use_folder=not st.get("no_packages", False))
        on = st.get("on")
        spec = build_spec(
            name=f"{name}: {key}", entry=entry, runtime=runtime, args=[str(x) for x in st.get("args", [])],
            cpu=float(st.get("cpu", 1.0)), memory=st.get("memory", "1 GiB"), gpu=gpu,
            retries=int(st.get("retries", 2)), env={str(k): str(v) for k, v in (st.get("env") or {}).items()},
            placement_=placement(group, [on] if isinstance(on, str) else on), estimate_s=st.get("estimate"),
            priority=str(st.get("priority", "normal")), packages=packages,
        )
        objects = []
        for ref in st.get("inputs", []):
            step, sep, obj = str(ref).partition("/")
            if not sep or not step or not obj:
                raise UsageError(f"Step {key}: inputs are \"step/object\", not {ref!r}")
            objects.append({"step": step, "name": obj})
        encoded, size = encode_files(files)
        total += size
        steps.append({"key": key, "spec": spec, "after": [str(x) for x in st.get("after", [])],
                      "objects": objects, "files": encoded})
    if total > MAX_REQUEST_BYTES:
        raise UsageError("The steps' files add up to more than about 11 MiB. Leave some out with exclude = [...], "
                         "or share large data as a dataset in the app.")
    return {"name": name, "steps": steps, "request_id": str(uuid.uuid4())}


def follow_pipeline(agent: Agent, steps: list[dict], out: TextIO, poll: float | None = None) -> list[dict]:
    """Say when a step's state changes until every step has ended; the steps' jobs at the end."""
    poll = POLL_SECONDS if poll is None else poll
    width = max(len(s["key"]) for s in steps)
    said: dict[str, str] = {}
    while True:
        jobs = []
        for st in steps:
            job = agent.job(st["job"]["id"])
            jobs.append(job)
            line = describe(job, progress=False)
            if said.get(st["key"]) != line:
                said[st["key"]] = line
                sys.stderr.write(f"{st['key']:<{width}}  {line}\n")
                sys.stderr.flush()
        if all(j["state"] in TERMINAL for j in jobs):
            return jobs
        time.sleep(poll)


def cmd_pipeline(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    path = Path(a.file)
    data = load_pipeline(path)
    group = find_group(agent, a.group, "--group NAME")
    request = pipeline_request(agent, group, path, data)
    p = agent.request("POST", f"/v1/rooms/{group['id']}/pipelines", request)
    steps = p["steps"]
    sys.stderr.write(f"Started pipeline {p['name']} in {group['name']}: "
                     f"{', '.join(s['key'] for s in steps)}\n")
    if a.detach:
        for st in steps:
            out.write(f"{st['key']}\t{st['job']['id']}\n")
        return 0
    try:
        jobs = follow_pipeline(agent, steps, out)
    except KeyboardInterrupt:
        sys.stderr.write("\nStopped watching; the pipeline keeps running. See it with 'ncompute jobs'.\n")
        return 130
    ok = all(j["state"] == "SUCCEEDED" for j in jobs)
    last = jobs[-1]
    if ok and last.get("result") is not None:
        _print_result(unwrap(last["result"]), out)
    return 0 if ok else 1


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="ncompute", description="Run work on your Ncompute group's computers.")
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--group", "-g", help="group name or id (needed when you are in several groups)")
    sub = p.add_subparsers(dest="command", required=True, metavar="COMMAND")

    def job_cmd(name: str, help: str) -> argparse.ArgumentParser:
        c = sub.add_parser(name, help=help, description=help, parents=[common])
        c.add_argument("job", help="job ID, its short ID from 'ncompute jobs', or 'last'")
        return c

    sub.add_parser("status", help="is the app running, and your groups")
    sub.add_parser("computers", help="the computers of your group", parents=[common])
    run = sub.add_parser(
        "run", help="run a script or project folder", parents=[common],
        description="Run a script, or a folder with an entry script, on a computer of your group. "
                    "Arguments for the script go after --.",
        epilog='example: ncompute run ./project --entry train.py --cpu 4 --memory "8 GiB" -- --epochs 3',
    )
    run.add_argument("target", help="a .py, .js, .mjs, .cjs or .sh script, or a folder")
    run.add_argument("--entry", help="the script to run, in a folder (default: main.py, index.js, run.sh…)")
    run.add_argument("--runtime", choices=sorted(RUNTIMES), help="default: from the script (cuda with --gpu)")
    run.add_argument("--cpu", type=float, default=1.0, help="CPU cores to reserve (default 1)")
    run.add_argument("--memory", default="1 GiB", help='memory to reserve, like "4 GiB" (default 1 GiB)')
    run.add_argument("--gpu", nargs="?", const="512 MiB", metavar="MEMORY",
                     help="needs a GPU with this much memory (default 512 MiB); runs PyTorch CUDA")
    run.add_argument("--on", action="append", metavar="COMPUTER", help="run only on this computer (repeat for several)")
    run.add_argument("--name", help="job name (default: the script or folder name)")
    run.add_argument("--env", action="append", default=[], metavar="NAME=VALUE", help="environment variable")
    run.add_argument("--exclude", action="append", default=[], metavar="PATTERN", help="leave matching files out")
    run.add_argument("--retries", type=int, default=2, help="runs again if its computer goes away (default 2)")
    run.add_argument("--priority", choices=PRIORITIES, default="normal",
                     help="low gives way to other work; high (owners and admins) goes first")
    run.add_argument("--packages", metavar="LIST",
                     help='packages to install, like "pandas numpy==2.1.3" or "ms@2.1.3" (default: requirements.txt '
                          'in the folder, or package.json for Node.js)')
    run.add_argument("--requirements", metavar="FILE", help="a requirements.txt (or package.json for Node.js) to install")
    run.add_argument("--no-packages", action="store_true", help="do not install the folder's requirements.txt or package.json")
    run.add_argument("--estimate", type=int, metavar="SECONDS", help="rough runtime, to help placement")
    run.add_argument("--detach", "-d", action="store_true", help="print the job ID and return at once")
    run.add_argument("--output", "-o", metavar="FOLDER", help="save the job's output files here when it succeeds")
    run.add_argument("--after", action="append", default=[], metavar="JOB",
                     help="run only after this job succeeded (an ID, a short ID, or 'last'; repeat for "
                          "several). Its result is in /nc/in/after/<job ID>.json")
    run.add_argument("--serve", type=int, metavar="PORT",
                     help="the script serves this port (on 127.0.0.1) until stopped: print a local address for it")
    run.add_argument("--share", choices=("me", "group"), default="me",
                     help="with --serve: who may connect (default: only your computers)")
    run.set_defaults(args=[])
    pipe = sub.add_parser(
        "pipeline", help="run a pipeline: steps that run after each other", parents=[common],
        description="Run the steps of a pipeline file (TOML or JSON). Each step runs once the steps it names in "
                    "'after' succeeded, and gets their results in /nc/in/after/. If a step fails, the steps after "
                    "it do not run.",
        epilog='example step: [[step]]  name = "train"  run = "train.py"  after = ["prep"]  inputs = ["prep/data"]',
    )
    pipe.add_argument("file", help="the pipeline file, like nightly.toml")
    pipe.add_argument("--detach", "-d", action="store_true", help="print each step's job ID and return at once")
    jobs = sub.add_parser("jobs", help="recent jobs", parents=[common])
    jobs.add_argument("--limit", "-n", type=int, default=20)
    jobs.add_argument("--json", action="store_true")
    show = job_cmd("show", "a job's state, progress and result")
    show.add_argument("--json", action="store_true")
    logs = job_cmd("logs", "a job's latest log lines")
    logs.add_argument("--follow", "-f", action="store_true", help="keep showing new lines until the job ends")
    job_cmd("cancel", "stop a job")
    job_cmd("result", "print a job's result")
    metrics = job_cmd("metrics", "what a job (or each trial of a sweep) recorded with ncompute.metric")
    metrics.add_argument("--json", action="store_true", help="every point, as JSON")
    opener = job_cmd("open", "open a service (a notebook, a model, a web app) on this computer")
    opener.add_argument("--port", type=int, default=0, help="the local port to use (default: any free one)")
    opener.add_argument("--no-browser", action="store_true", help="only print the address")
    opener.add_argument("--no-wait", action="store_true", help="do not wait until the service is ready")
    stop = job_cmd("stop", "stop a service and keep its files")
    stop.add_argument("--output", "-o", metavar="FOLDER", help="wait until it stopped and save its files here")
    nb = sub.add_parser("notebook", help="start JupyterLab on a computer of your group", parents=[common],
                        description="Start JupyterLab on a computer of your group and open it here. It runs until "
                                    "you stop it ('ncompute stop'); notebooks are kept as the job's files.")
    nb.add_argument("--runtime", choices=("python", "pytorch", "cuda"), default="python",
                    help="the environment (default python; cuda with --gpu)")
    nb.add_argument("--gpu", nargs="?", const="512 MiB", metavar="MEMORY", help="needs a GPU with this much memory")
    nb.add_argument("--cpu", type=float, default=2.0, help="CPU cores to reserve (default 2)")
    nb.add_argument("--memory", default="4 GiB", help='memory to reserve (default "4 GiB")')
    nb.add_argument("--packages", metavar="LIST", help='more packages, like "pandas matplotlib"')
    nb.add_argument("--on", action="append", metavar="COMPUTER", help="run only on this computer")
    nb.add_argument("--name", help="job name (default: Notebook)")
    nb.add_argument("--port", type=int, default=0, help="the local port to use (default: any free one)")
    nb.add_argument("--no-browser", action="store_true", help="only print the address")
    nb.add_argument("--detach", "-d", action="store_true", help="print the job ID and return at once")
    md = sub.add_parser("model", help="share an AI model with your group (OpenAI-compatible API)", parents=[common],
                        description="Run a Hugging Face chat model on a computer of your group and serve it with an "
                                    "OpenAI-compatible API. It is downloaded once (by a computer that allows network "
                                    "access) and kept by the group's computers.")
    md.add_argument("model", nargs="?", default=DEFAULT_MODEL,
                    help=f"Hugging Face model (default {DEFAULT_MODEL}), or the name of a model your group taught")
    md.add_argument("--gpu", nargs="?", const="auto", metavar="MEMORY",
                    help="run on a GPU; with this much memory, or as much as the model needs")
    md.add_argument("--cpu", type=float, default=2.0, help="CPU cores to reserve (default 2)")
    md.add_argument("--memory", help='memory to reserve, like "8 GiB" (default: what the model needs)')
    md.add_argument("--on", action="append", metavar="COMPUTER", help="run only on this computer")
    md.add_argument("--share", choices=("group", "me"), default="group", help="who may use it (default: the group)")
    md.add_argument("--port", type=int, default=MODEL_PORT, help=f"the local port to use (default {MODEL_PORT})")
    md.add_argument("--download", action="store_true", help="download it again even if the group has it")
    md.add_argument("--detach", "-d", action="store_true", help="print the job ID and return at once")
    tc = sub.add_parser("teach", help="teach a ready AI model from your own examples", parents=[common],
                        description="Teach a chat model from your own examples (fine-tuning, LoRA): questions with the "
                                    "answers you want, or plain text. The result is a small add-on that the group keeps; "
                                    "start it with 'ncompute model NAME'.",
                        epilog='a line of examples.jsonl: {"question": "When are you open?", "answer": "From 8 to 5."}')
    tc.add_argument("examples", help="a .jsonl, .json, .csv, .tsv, .txt or .md file, or a folder of them")
    tc.add_argument("--name", required=True, help="what to call the taught model")
    tc.add_argument("--model", default=DEFAULT_MODEL, help=f"the model to start from (default {DEFAULT_MODEL})")
    tc.add_argument("--effort", choices=("quick", "normal", "thorough"), default="normal", help="how long to practise")
    tc.add_argument("--seed", type=int, default=0, metavar="N",
                    help="the same examples teach the same; another number gives another try (default 0)")
    tc.add_argument("--gpu", metavar="MEMORY", help="graphics memory to reserve (default: what helps, of what is shared)")
    tc.add_argument("--no-gpu", action="store_true", help="train on the processor (many times slower)")
    tc.add_argument("--cpu", type=float, default=2.0, help="CPU cores to reserve (default 2)")
    tc.add_argument("--memory", help='memory to reserve, like "4 GiB" (default: what it needs)')
    tc.add_argument("--on", action="append", metavar="COMPUTER", help="run only on this computer (repeat it for several)")
    tc.add_argument("--computers", type=_how_many, default=1, metavar="N",
                    help="how many computers train at once, or all (default 1; more save time with long examples or a larger model)")
    tc.add_argument("--detach", "-d", action="store_true", help="print the job ID and return at once")
    assist = job_cmd("assist", "have one more computer work on a training that runs")
    assist.add_argument("--on", action="append", metavar="COMPUTER", help="only this computer")
    outputs = job_cmd("outputs", "list or save a job's output files")
    outputs.add_argument("--output", "-o", metavar="FOLDER", help="save them here")
    return p


COMMANDS = {
    "status": cmd_status, "computers": cmd_computers, "run": cmd_run, "jobs": cmd_jobs, "show": cmd_show,
    "logs": cmd_logs, "cancel": cmd_cancel, "result": cmd_result, "outputs": cmd_outputs,
    "pipeline": cmd_pipeline, "metrics": cmd_metrics, "open": cmd_open, "stop": cmd_stop,
    "notebook": cmd_notebook, "model": cmd_model, "teach": cmd_teach, "assist": cmd_assist,
}


def main(argv: list[str] | None = None, *, agent: Agent | None = None, out: TextIO | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    script_args: list[str] = []
    if "--" in argv:  # everything after -- belongs to the script, even if it looks like an option
        at = argv.index("--")
        argv, script_args = argv[:at], argv[at + 1:]
    a = parser().parse_args(argv)
    if script_args:
        if a.command != "run":
            parser().error("arguments after -- are for 'ncompute run'")
        a.args = script_args
    if out is None:
        out = sys.stdout
        for stream in (sys.stdout, sys.stderr):  # a job's log may hold text the console cannot show
            if hasattr(stream, "reconfigure"):
                stream.reconfigure(errors="replace")
    try:
        return COMMANDS[a.command](agent or Agent(), a, out)
    except (UsageError, RemoteError, AgentError, ValueError) as e:
        sys.stderr.write(f"ncompute: {e}\n")
        return 2


if __name__ == "__main__":
    sys.exit(main())
