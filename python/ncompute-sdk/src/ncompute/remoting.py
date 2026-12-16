"""Run a Python function on your group's computers.

    import ncompute

    @ncompute.remote(cpu=2, memory="2 GiB")
    def count_primes(limit):
        import math
        return sum(all(n % d for d in range(2, math.isqrt(n) + 1)) for n in range(2, limit))

    count_primes(200_000)                    # runs on a computer in your group, returns the answer
    job = count_primes.submit(1_000_000)     # returns at once
    job.result()                             # waits for it
    jobs = count_primes.map([10_000, 20_000])  # one job each, all at once

Pipelines: pass a submitted call (a RemoteJob) as an argument, and the new call runs after it,
on whichever computer is free, and gets its return value in its place:

    data = prepare.submit("2026-12")         # returns at once
    model = train.submit(data, epochs=3)     # waits in the group until prepare succeeded
    evaluate(model)                          # runs after train; waits here for its answer

If a call fails or is cancelled, the calls that run after it fail without running.
``train.after(job1, job2).submit(...)`` runs after other calls without taking their values.

How it works: the function's source code, the modules it uses and its arguments go to the
group as a job (through the Ncompute app on this computer). A computer that shares its
capacity runs it in its sandbox and sends back the return value.

Rules:
- Arguments and the return value must be JSON (numbers, strings, lists, dicts, True/False/None).
  Results come from another computer, so they are never unpickled here.
- The function must be self-contained: import what it needs inside it or at the top of your
  file, and pass everything else as arguments. It cannot use variables from an enclosing
  function or other functions of your file.
- Plain prints become the job's log; large outputs belong in files under ``ncompute.OUT_DIR``.
"""

from __future__ import annotations

import builtins
import dis
import inspect
import json
import re
import textwrap
import time
import types
from typing import Any, Callable, Iterable

from .client import Agent, AgentError

__all__ = ["remote", "RemoteFunction", "RemoteJob", "RemoteError", "CPU_IMAGE", "GPU_IMAGE"]

CPU_IMAGE = "ncompute/worker-python:3.12-cpu"
GPU_IMAGE = "ncompute/worker-pytorch:2.14.1-cu130"
MAX_ARGS_BYTES = 256 * 1024
_TERMINAL = {"SUCCEEDED", "FAILED", "CANCELLED"}
_UNITS = {"": 1, "b": 1, "k": 1000, "kb": 1000, "m": 1000**2, "mb": 1000**2, "g": 1000**3, "gb": 1000**3,
          "kib": 1024, "mib": 1024**2, "gib": 1024**3}


class RemoteError(RuntimeError):
    """The remote function failed, was cancelled, or could not be sent."""

    def __init__(self, message: str, job_id: str | None = None, logs: list[str] | None = None):
        super().__init__(message)
        self.job_id = job_id
        self.logs = logs or []


def _bytes(value: int | str) -> int:
    if isinstance(value, int):
        return value
    m = re.fullmatch(r"\s*([\d.]+)\s*([a-zA-Z]*)\s*", str(value))
    unit = m and _UNITS.get(m.group(2).lower())
    if not m or not unit:
        raise ValueError(f"memory must be bytes or like '2 GiB', not {value!r}")
    return int(float(m.group(1)) * unit)


def _source(fn: Callable) -> str:
    """The function's own source, without decorators."""
    try:
        src = textwrap.dedent(inspect.getsource(fn))
    except (OSError, TypeError) as e:
        raise RemoteError(f"Cannot read the source of {fn.__name__}: define it in a .py file or notebook cell") from e
    lines = src.splitlines()
    start = next(i for i, line in enumerate(lines) if re.match(r"(async\s+)?def\s", line))
    if lines[start].startswith("async"):
        raise RemoteError("Remote functions cannot be async")
    return "\n".join(lines[start:]) + "\n"


def _imports(fn: Callable) -> list[str]:
    """`import` lines for modules the function uses by a global name; errors for anything else."""
    if fn.__closure__:
        names = ", ".join(fn.__code__.co_freevars)
        raise RemoteError(
            f"{fn.__name__} uses variables from an enclosing function ({names}). Pass them as arguments."
        )
    lines, unknown = [], []

    def names(code: types.CodeType) -> set[str]:
        """Global names the code (and code nested in it) reads; attributes are not globals."""
        out = {i.argval for i in dis.get_instructions(code) if i.opname in ("LOAD_GLOBAL", "LOAD_NAME")}
        for const in code.co_consts:
            if isinstance(const, types.CodeType):
                out |= names(const)
        return out

    for name in sorted(names(fn.__code__)):
        if name == fn.__name__ or hasattr(builtins, name) or name not in fn.__globals__:
            continue  # recursion, builtins, and names the function imports or binds itself
        value = fn.__globals__[name]
        if isinstance(value, types.ModuleType):
            module = value.__name__
            lines.append(f"import {module}" if module == name else f"import {module} as {name}")
        else:
            unknown.append(name)
    if unknown:
        raise RemoteError(
            f"{fn.__name__} uses names defined outside it ({', '.join(unknown)}). "
            "Define them inside the function, import them inside it, or pass them as arguments."
        )
    return lines


_JOB_REF = "__ncompute_job__"


def _with_job_refs(value: Any, after: list[str]) -> Any:
    """`value` with each RemoteJob in it replaced by a reference its job resolves to the
    call's return value; their ids are added to `after`."""
    if isinstance(value, RemoteJob):
        if value.id not in after:
            after.append(value.id)
        return {_JOB_REF: value.id}
    if isinstance(value, (list, tuple)):
        return [_with_job_refs(v, after) for v in value]
    if isinstance(value, dict):
        return {k: _with_job_refs(v, after) for k, v in value.items()}
    return value


def build_program(fn: Callable) -> str:
    """The `main.py` the job runs: the function, then a call with `/nc/in/args.json` (earlier
    calls' return values in place of their references)."""
    imports = "\n".join(_imports(fn))
    return f'''# Generated by ncompute.remote for {fn.__module__}.{fn.__qualname__}
from __future__ import annotations  # type hints may name things that exist only on your computer

import json as _nc_json
import os as _nc_os
import sys as _nc_sys
import time as _nc_time
{imports}

{_source(fn)}

def _nc_value(v, inputs):
    if isinstance(v, dict) and set(v) == {{"{_JOB_REF}"}}:
        with open(_nc_os.path.join(inputs, "after", v["{_JOB_REF}"] + ".json"), encoding="utf-8") as f:
            earlier = _nc_json.load(f)
        return earlier["value"] if isinstance(earlier, dict) and "value" in earlier else earlier
    if isinstance(v, list):
        return [_nc_value(x, inputs) for x in v]
    if isinstance(v, dict):
        return {{k: _nc_value(x, inputs) for k, x in v.items()}}
    return v


def _nc_main():
    inputs = _nc_os.environ.get("NC_IN_DIR", "/nc/in")
    with open(_nc_os.path.join(inputs, "args.json"), encoding="utf-8") as f:
        call = _nc_value(_nc_json.load(f), inputs)
    value = {fn.__name__}(*call["args"], **call["kwargs"])
    data = _nc_json.dumps({{"value": value}})
    if len(data.encode()) > 1 << 20:
        raise ValueError("the return value is larger than 1 MiB; write large outputs as files")
    out = _nc_os.environ.get("NC_OUT_DIR", "/nc/out")
    _nc_os.makedirs(out, exist_ok=True)
    path = _nc_os.path.join(out, "result.json")
    with open(path + ".tmp", "w", encoding="utf-8") as f:
        f.write(data)
    _nc_os.replace(path + ".tmp", path)
    line = _nc_json.dumps({{"event": "result", "t": _nc_time.time(), "path": "result.json", "bytes": len(data)}})
    _nc_sys.stdout.write("##NC " + line + "\\n")
    _nc_sys.stdout.flush()


_nc_main()
'''


class RemoteJob:
    """One call running in the group."""

    def __init__(self, agent: Agent, job: dict):
        self._agent = agent
        self.id: str = job["id"]
        self._last = job

    def __repr__(self) -> str:
        return f"RemoteJob({self.id}, {self._last.get('state')})"

    def status(self) -> str:
        """PENDING, SCHEDULED, RUNNING, …, SUCCEEDED, FAILED or CANCELLED."""
        self._last = self._agent.job(self.id)
        return self._last["state"]

    def done(self) -> bool:
        return self.status() in _TERMINAL

    def cancel(self) -> None:
        self._agent.cancel(self.id)

    def result(self, timeout: float | None = None, poll: float = 1.0) -> Any:
        """Wait for the return value. Raises RemoteError if the job failed or was cancelled."""
        deadline = None if timeout is None else time.monotonic() + timeout
        while (state := self.status()) not in _TERMINAL:
            if deadline is not None and time.monotonic() >= deadline:
                raise TimeoutError(f"job {self.id} is still {state.lower()}")
            time.sleep(poll)
        job = self._last
        logs = job.get("log_tail") or []
        if state == "SUCCEEDED":
            result = job.get("result")
            if not isinstance(result, dict) or "value" not in result:
                raise RemoteError("The job finished without a return value", self.id, logs)
            return result["value"]
        reason = job.get("error") or state.lower()
        raised = _raised(logs)
        if raised:
            reason = f"{raised} ({reason})"
        raise RemoteError(f"The remote call {state.lower()}: {reason}", self.id, logs)


_EXCEPTION = re.compile(r"[A-Za-z_][\w.]*(Error|Exception|Exit|Interrupt|Warning)(: .*)?|[A-Za-z_][\w.]*: .*")


def _raised(logs: list[str]) -> str | None:
    """The exception the function raised ("ZeroDivisionError: division by zero"): the last
    line of the last Python traceback in the job's log, if the log shows one."""
    lines = [line.removeprefix("[stderr] ").removeprefix("[stdout] ") for line in logs]
    start = max((i for i, line in enumerate(lines) if line.startswith("Traceback (most recent call last)")), default=None)
    if start is None:
        return None
    for line in reversed(lines[start + 1:]):
        if line and not line[0].isspace() and _EXCEPTION.fullmatch(line):
            return line[:300]
    return None


PRIORITIES = ("low", "normal", "high")


def check_priority(priority: str) -> str:
    if priority not in PRIORITIES:
        raise ValueError(f"priority must be low, normal or high, not {priority!r}")
    return priority


def split_packages(text: str | Iterable[str]) -> list[str]:
    """Package names from "pandas numpy==2.1.3" or "ms@2.1.3,dayjs" (or a list of them)."""
    items = [text] if isinstance(text, str) else list(text)
    return [p for item in items for p in re.split(r"[\s,]+", item.strip()) if p]


def packages_setting(kind: str, names: Iterable[str] | None = None, *, manifest: str | None = None,
                     lock: str | None = None) -> dict:
    """The job's ``packages`` setting (installed once for the group, ADR-0029).

    kind      "python" (requirements, as in requirements.txt) or "node" (package.json)
    names     package names with optional versions: "pandas", "numpy==2.1.3" (Python) or
              "ms@2.1.3", "@scope/pkg@^1" (Node.js)
    manifest  instead of names: the text of requirements.txt or package.json
    lock      Node.js: the text of package-lock.json
    """
    if kind not in ("python", "node"):
        raise ValueError(f"packages are for python or node, not {kind!r}")
    if manifest is None:
        wanted = split_packages(names or [])
        if not wanted:
            raise RemoteError("List at least one package")
        for name in wanted:
            if name.startswith("-") or "://" in name or name.startswith((".", "/", "~")):
                raise RemoteError(f"{name!r}: only package names and versions from "
                                  f"{'PyPI' if kind == 'python' else 'the npm registry'} are allowed")
        if kind == "python":
            manifest = "\n".join(wanted) + "\n"
        else:
            deps = {}
            for name in wanted:
                at = name.find("@", 1)  # a scoped name starts with @
                pkg, version = (name, "latest") if at < 0 else (name[:at], name[at + 1:] or "latest")
                deps[pkg] = version
            manifest = json.dumps({"private": True, "dependencies": deps}, indent=2) + "\n"
    setting = {"kind": kind, "manifest": manifest.replace("\r\n", "\n")}
    if lock is not None:
        setting["lock"] = lock.replace("\r\n", "\n")
    return setting


def find_group(agent: Agent, want: str | None, hint: str = "@ncompute.remote(group=...)") -> dict:
    """Your only group, or the one named (by name or id)."""
    groups = agent.groups()
    if want is None:
        if len(groups) == 1:
            return groups[0]
        names = ", ".join(g["name"] for g in groups) or "none"
        raise RemoteError(f"Say which group to use: {hint}. Your groups: {names}")
    for g in groups:
        if want in (g["id"], g["name"]):
            return g
    raise RemoteError(f"No group named {want!r}. Your groups: {', '.join(g['name'] for g in groups)}")


def placement(group: dict, computers: Iterable[str] | None) -> dict:
    """Any computer, or only the named ones (by name, case-insensitive, or id)."""
    if computers is None:
        return {"prefer_device": None, "avoid_devices": [], "pin_device": None}
    members = [d for d in group.get("devices", []) if not d.get("revoked")]
    chosen: list[str] = []
    for want in computers:
        same = [d for d in members if want == d["id"] or want.casefold() == str(d.get("name", "")).casefold()]
        match = [d["id"] for d in same]
        if not match:
            names = ", ".join(d.get("name", d["id"]) for d in members) or "none"
            raise RemoteError(f"No computer named {want!r} in {group['name']}. Its computers: {names}")
        if len(match) > 1:
            # Never guess: the computers can belong to different people.
            ids = ", ".join(f"{d['id']} ({'online' if d.get('online') else 'offline'})" for d in same)
            raise RemoteError(f"More than one computer named {want!r} in {group['name']}. "
                              f"Use the id of the one you mean: {ids}")
        if match[0] not in chosen:
            chosen.append(match[0])
    if not chosen:
        raise RemoteError("Name at least one computer, or leave computers out to use any of them")
    # One chosen computer is also pinned and the others avoided, so a group host older than
    # this SDK (which ignores only_devices) keeps the job on the chosen computers as well.
    return {
        "prefer_device": None,
        "only_devices": chosen,
        "pin_device": chosen[0] if len(chosen) == 1 else None,
        "avoid_devices": [d["id"] for d in members if d["id"] not in chosen],
    }


class RemoteFunction:
    def __init__(self, fn: Callable, *, group: str | None, cpu: float, memory: int | str, gpu: bool | int | str,
                 image: str | None, retries: int, runtime_s: int | None, agent: Agent | None,
                 computers: Iterable[str] | None = None, priority: str = "normal",
                 packages: Iterable[str] | str | None = None):
        self.fn = fn
        self.__name__ = fn.__name__
        self.__doc__ = fn.__doc__
        self._program = build_program(fn)  # fail early, at decoration time
        self._group = group
        self._agent = agent
        gpu_bytes = None if gpu is False or gpu is None else (512 * 1024**2 if gpu is True else _bytes(gpu))
        self._resources = {
            "cpu_millicores": max(100, int(round(cpu * 1000))),
            "memory_bytes": _bytes(memory),
            "storage_bytes": 0,
            "gpu": None if gpu_bytes is None else {"vram_bytes": gpu_bytes},
        }
        self._image = image or (GPU_IMAGE if gpu_bytes else CPU_IMAGE)
        self._retries = retries
        self._runtime_s = runtime_s
        self._priority = check_priority(priority)
        self._packages = None if packages is None else packages_setting("python", packages)
        if isinstance(computers, str):
            computers = [computers]
        self._computers = None if computers is None else list(computers)
        if self._computers is not None and not self._computers:
            raise RemoteError("Name at least one computer, or leave computers out to use any of them")

    def __repr__(self) -> str:
        return f"<remote function {self.fn.__module__}.{self.fn.__qualname__}>"

    def local(self, *args: Any, **kwargs: Any) -> Any:
        """Run the original function here, for testing."""
        return self.fn(*args, **kwargs)

    def _agent_or_default(self) -> Agent:
        if self._agent is None:
            self._agent = Agent()
        return self._agent

    def _find_group(self, agent: Agent) -> dict:
        return find_group(agent, self._group)

    def _placement(self, group: dict) -> dict:
        return placement(group, self._computers)

    def _spec(self, args: tuple, kwargs: dict, group: dict | None = None,
              after: Iterable["RemoteJob"] = ()) -> dict:
        ids = [j.id for j in after]
        args, kwargs = _with_job_refs(list(args), ids), _with_job_refs(kwargs, ids)
        try:
            call = json.dumps({"args": args, "kwargs": kwargs})
        except (TypeError, ValueError) as e:
            raise RemoteError(f"Arguments must be JSON (numbers, strings, lists, dicts, booleans, None): {e}") from None
        if len(call.encode()) > MAX_ARGS_BYTES:
            raise RemoteError("Arguments are larger than 256 KiB; share large data as a dataset instead")
        return {
            "name": self.fn.__name__,
            "image": self._image,
            "command": [],
            "env": {},
            "resources": self._resources,
            "checkpoint": {"adapter": "none", "interval_seconds": None, "replicas": 2},
            "inputs": [],
            "mode": "AUTO",
            "placement": self._placement(group or {"name": "the group", "devices": []}),
            "estimate": {"class": "python-remote", "reference_runtime_s": self._runtime_s,
                         "work_units": None, "long_running": False},
            "max_retries": self._retries,
            "network": False,
            "partitions": None,
            "inline_files": {"main.py": self._program, "args.json": call},
            **({} if self._priority == "normal" else {"priority": self._priority}),
            **({} if self._packages is None else {"packages": self._packages}),
            **({"after": ids} if ids else {}),
        }

    def after(self, *jobs: RemoteJob) -> "_After":
        """Run the next call only after these calls succeeded (without taking their values)."""
        for j in jobs:
            if not isinstance(j, RemoteJob):
                raise TypeError(f"after() takes submitted calls (RemoteJob), not {type(j).__name__}")
        return _After(self, jobs)

    def submit(self, *args: Any, **kwargs: Any) -> RemoteJob:
        """Start the call in the group and return at once. A RemoteJob among the arguments
        makes it run after that call, with its return value in its place."""
        return self._submit(args, kwargs, ())

    def _submit(self, args: tuple, kwargs: dict, after: Iterable[RemoteJob]) -> RemoteJob:
        agent = self._agent_or_default()
        group = self._find_group(agent)
        spec = self._spec(args, kwargs, group, after)
        try:
            job = agent.submit(group["id"], spec)
        except AgentError as e:
            raise RemoteError(f"Could not submit {self.fn.__name__}: {e}") from None
        return RemoteJob(agent, job)

    def map(self, items: Iterable[Any]) -> list[RemoteJob]:
        """One job per item (a tuple is spread as positional arguments)."""
        return [self.submit(*(i if isinstance(i, tuple) else (i,))) for i in items]

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        """Run in the group and wait for the return value."""
        return self.submit(*args, **kwargs).result()


class _After:
    """A remote function bound to run after some calls: ``f.after(a, b).submit(x)``."""

    def __init__(self, fn: RemoteFunction, jobs: Iterable[RemoteJob]):
        self._fn = fn
        self._jobs = tuple(jobs)

    def submit(self, *args: Any, **kwargs: Any) -> RemoteJob:
        return self._fn._submit(args, kwargs, self._jobs)

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        return self.submit(*args, **kwargs).result()


def remote(fn: Callable | None = None, *, group: str | None = None, cpu: float = 1.0,
           memory: int | str = "1 GiB", gpu: bool | int | str = False, image: str | None = None,
           retries: int = 2, runtime_s: int | None = None, computers: Iterable[str] | None = None,
           priority: str = "normal", packages: Iterable[str] | str | None = None, agent: Agent | None = None):
    """Decorator: run the function on your group's computers. See the module docs for the rules.

    group      group name or id (needed when you are in several groups)
    cpu        CPU cores to reserve (1.0 = one core)
    memory     memory to reserve: bytes or a string like "2 GiB"
    gpu        True (512 MiB of GPU memory) or an amount like "4 GiB"; uses the PyTorch CUDA image
    image      a job environment from the group's list (default: Python 3.12 CPU)
    retries    times to run again after the computer running it goes away
    runtime_s  rough runtime on a typical computer, to help placement
    computers  run only on these computers of the group (names or ids); default: any of them.
               If none of them can take a call, it waits instead of running elsewhere.
    priority   "low" (spare capacity; gives way to other work), "normal", or "high" (group
               owners and admins only): which waiting calls run first when computers are busy
    packages   PyPI packages the function imports, like ["pandas", "scikit-learn==1.5.2"]:
               installed once for the group (by a computer whose owner allows package
               installs) and shared with the computers that run it
    """

    def wrap(f: Callable) -> RemoteFunction:
        return RemoteFunction(f, group=group, cpu=cpu, memory=memory, gpu=gpu, image=image,
                              retries=retries, runtime_s=runtime_s, agent=agent, computers=computers,
                              priority=priority, packages=packages)

    return wrap(fn) if fn is not None else wrap
