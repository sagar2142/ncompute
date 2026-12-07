"""The ``ncompute`` command: run scripts and project folders on your group's computers.

    ncompute run train.py                        # runs on a computer of your group, shows its log
    ncompute run ./project --entry main.py -- --epochs 3
    ncompute run job.sh --on desk --cpu 4 --memory "8 GiB" -o results/
    ncompute jobs                                # recent jobs in your groups
    ncompute logs last --follow
    ncompute outputs 3f2a1c -o results/

It talks to the Ncompute app on this computer, like ``ncompute.remote``. A job ID can be
shortened to its first characters, or ``last`` for your group's newest job.

Inside the job your files are in ``/nc/in/project`` and the working directory is ``/nc/out``:
files written there come back with the job (``ncompute outputs``), and ``result.json`` there
is the job's result.
"""

from __future__ import annotations

import argparse
import base64
import fnmatch
import json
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

PYTORCH_CPU_IMAGE = "ncompute/worker-pytorch:2.5-cpu"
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


def submit_files(agent: Agent, group_id: str, spec: dict, files: dict[str, bytes]) -> dict:
    encoded = {path: base64.b64encode(data).decode("ascii") for path, data in files.items()}
    size = sum(len(k) + len(v) for k, v in encoded.items())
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


def describe(job: dict, progress: bool = True) -> str:
    state = job["state"]
    where = _computer(job)
    if state in ("PENDING", "SCHEDULED") and job.get("waiting_reason"):
        return f"Waiting: {job['waiting_reason']}"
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
        key = (job["state"], job.get("waiting_reason"), job.get("lease_holder_name"))
        if not done and key != said:
            status.write(describe(job, progress=False) + "\n")
            status.flush()
            said = key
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


def resolve_job(agent: Agent, ref: str, group: str | None = None) -> str:
    """A full job ID from an ID, its first characters, or ``last``."""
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
        raise UsageError(f"{ref!r} is not a job ID. Use the ID from 'ncompute jobs' (its first characters are enough).")
    found = [i["id"] for i in recent if i["id"].lower().startswith(ref.lower())]
    if len(found) == 1:
        return found[0]
    if found:
        raise UsageError(f"{ref} matches {len(found)} jobs: give more of the ID")
    raise UsageError(f"No recent job starts with {ref}")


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
        rows.append([i["id"][:8], i["state"].lower(), i["name"], i.get("device_name") or "", _age(i.get("created_at"))]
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
        ("Progress", f"{p.get('fraction', 0):.0%}" + (f" - {p['message']}" if p.get("message") else "") if p else ""),
        ("Attempts", f"{job.get('attempts', 0)} of {job.get('max_retries', 0) + 1}"),
        ("Packages", f"{job['environment']['summary']} ({job['environment']['state']})" if job.get("environment") else ""),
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
    out.write(f"Cancelled {job_id[:8]}\n")
    return 0


def cmd_result(agent: Agent, a: argparse.Namespace, out: TextIO) -> int:
    job = agent.job(resolve_job(agent, a.job, a.group))
    if job["state"] != "SUCCEEDED":
        sys.stderr.write(describe(job) + "\n")
        return 1
    _print_result(unwrap(job.get("result")), out)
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
    job = submit_files(agent, group["id"], spec, files)
    note = f", {skipped} left out" if skipped else ""
    sys.stderr.write(f"Started {job['id'][:8]} in {group['name']} ({len(files)} file{'s' * (len(files) != 1)}{note})\n")
    if job.get("environment"):
        state = "ready" if job["environment"].get("state") == "ready" else "installed once for the group first"
        sys.stderr.write(f"Packages from {source}: {job['environment']['summary']} ({state})\n")
    if a.detach:
        out.write(job["id"] + "\n")
        return 0
    try:
        job = follow(agent, job["id"], out=out)
    except KeyboardInterrupt:
        sys.stderr.write(f"\nStopped watching; the job keeps running. "
                         f"See it with 'ncompute logs {job['id'][:8]} -f', stop it with 'ncompute cancel {job['id'][:8]}'.\n")
        return 130
    if job["state"] != "SUCCEEDED":
        return 1
    _print_result(unwrap(job.get("result")), out)
    if a.output:
        save_outputs(agent, job["id"], Path(a.output), sys.stderr)
    return 0


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="ncompute", description="Run work on your Ncompute group's computers.")
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--group", "-g", help="group name or id (needed when you are in several groups)")
    sub = p.add_subparsers(dest="command", required=True, metavar="COMMAND")

    def job_cmd(name: str, help: str) -> argparse.ArgumentParser:
        c = sub.add_parser(name, help=help, description=help, parents=[common])
        c.add_argument("job", help="job ID, its first characters, or 'last'")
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
    run.set_defaults(args=[])
    jobs = sub.add_parser("jobs", help="recent jobs", parents=[common])
    jobs.add_argument("--limit", "-n", type=int, default=20)
    jobs.add_argument("--json", action="store_true")
    show = job_cmd("show", "a job's state, progress and result")
    show.add_argument("--json", action="store_true")
    logs = job_cmd("logs", "a job's latest log lines")
    logs.add_argument("--follow", "-f", action="store_true", help="keep showing new lines until the job ends")
    job_cmd("cancel", "stop a job")
    job_cmd("result", "print a job's result")
    outputs = job_cmd("outputs", "list or save a job's output files")
    outputs.add_argument("--output", "-o", metavar="FOLDER", help="save them here")
    return p


COMMANDS = {
    "status": cmd_status, "computers": cmd_computers, "run": cmd_run, "jobs": cmd_jobs, "show": cmd_show,
    "logs": cmd_logs, "cancel": cmd_cancel, "result": cmd_result, "outputs": cmd_outputs,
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
