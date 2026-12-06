"""`ncompute.remote` against a fake local agent that runs each job's program for real."""

import json
import math
import os
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

import ncompute
from ncompute.client import Agent, AgentError
from ncompute.remoting import RemoteError, _bytes, build_program

TOKEN = "t0ken"


def count_primes(limit):
    return sum(all(n % d for d in range(2, math.isqrt(n) + 1)) for n in range(2, limit))


def fails(x):
    raise ValueError(f"bad input {x}")


def nothing():
    print("side effect only")


SCALE = 3


def uses_a_global(x):
    return x * SCALE


def count():
    return 0


def counts_letters(items):
    # `.count` is an attribute, not the module-level function `count`.
    return items.count("a")


class FakeAgent:
    """Answers the local API like the app's agent; a submitted job runs at once in a subprocess."""

    def __init__(self, tmp_path, groups):
        self.tmp = tmp_path
        self.groups = groups
        self.specs = []
        self.jobs = {}
        self.auth = []
        agent = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def reply(self, code, body):
                data = json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                agent.auth.append(self.headers.get("Authorization"))
                if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                    return self.reply(401, {"code": "UNAUTHORIZED", "message": "missing or invalid token"})
                if self.path == "/v1/rooms":
                    return self.reply(200, agent.groups)
                if self.path.startswith("/v1/jobs/"):
                    return self.reply(200, agent.jobs[self.path.rsplit("/", 1)[1]])
                self.reply(404, {"code": "NOT_FOUND", "message": "no"})

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.path.endswith("/jobs"):
                    agent.specs.append((self.path.split("/")[3], body))
                    job = agent.run(body)
                    return self.reply(200, job)
                self.reply(404, {"code": "NOT_FOUND", "message": "no"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.endpoint = tmp_path / "agent.json"
        self.endpoint.write_text(json.dumps({"port": self.server.server_address[1], "token": TOKEN, "pid": 1}))

    def run(self, spec):
        job_id = f"job-{len(self.jobs)}"
        work = self.tmp / job_id
        (work / "in").mkdir(parents=True)
        (work / "out").mkdir()
        for name, text in spec["inline_files"].items():
            (work / "in" / name).write_text(text, encoding="utf-8")
        env = {**os.environ, "NC_IN_DIR": str(work / "in"), "NC_OUT_DIR": str(work / "out")}
        p = subprocess.run([sys.executable, "-I", str(work / "in" / "main.py")], env=env,
                           capture_output=True, text=True, timeout=60)
        result_file = work / "out" / "result.json"
        ok = p.returncode == 0 and result_file.exists()
        self.jobs[job_id] = {
            "id": job_id,
            "state": "SUCCEEDED" if ok else "FAILED",
            "result": json.loads(result_file.read_text()) if ok else None,
            "error": None if ok else f"exit code {p.returncode}",
            "log_tail": (p.stdout + p.stderr).splitlines()[-20:],
        }
        return {"id": job_id, "state": "PENDING"}

    def close(self):
        self.server.shutdown()


@pytest.fixture
def agent(tmp_path):
    a = FakeAgent(tmp_path, [{"id": "g1", "name": "Lab"}])
    yield a
    a.close()


def test_runs_the_function_in_the_group_and_returns_its_value(agent):
    f = ncompute.remote(count_primes, cpu=2, memory="512 MiB", agent=Agent(agent.endpoint))
    assert f(100) == 25 == f.local(100)
    group, spec = agent.specs[0]
    assert group == "g1"
    assert spec["image"] == "ncompute/worker-python:3.12-cpu"
    assert spec["resources"]["cpu_millicores"] == 2000
    assert spec["resources"]["memory_bytes"] == 512 * 1024**2
    assert spec["resources"]["gpu"] is None
    assert json.loads(spec["inline_files"]["args.json"]) == {"args": [100], "kwargs": {}}
    assert "import math" in spec["inline_files"]["main.py"]
    assert set(agent.auth) == {f"Bearer {TOKEN}"}


def test_none_is_a_value_and_map_starts_one_job_each(agent):
    f = ncompute.remote(agent=Agent(agent.endpoint))(nothing)
    assert f() is None
    g = ncompute.remote(count_primes, agent=Agent(agent.endpoint))
    jobs = g.map([10, 20, 30])
    assert [j.result() for j in jobs] == [4, 8, 10]


def test_a_failing_function_raises_with_its_log(agent):
    f = ncompute.remote(fails, agent=Agent(agent.endpoint))
    with pytest.raises(RemoteError) as e:
        f(7)
    assert "failed" in str(e.value)
    assert any("bad input 7" in line for line in e.value.logs)
    # The exception the function raised is in the message, not only in the log.
    assert "ValueError: bad input 7" in str(e.value)


def test_groups_are_chosen_by_name_or_id(tmp_path):
    a = FakeAgent(tmp_path, [{"id": "g1", "name": "Lab"}, {"id": "g2", "name": "Home"}])
    try:
        unnamed = ncompute.remote(count_primes, agent=Agent(a.endpoint))
        with pytest.raises(RemoteError, match="Lab, Home"):
            unnamed(10)
        assert ncompute.remote(count_primes, group="Home", agent=Agent(a.endpoint))(10) == 4
        assert a.specs[-1][0] == "g2"
        with pytest.raises(RemoteError, match="No group named"):
            ncompute.remote(count_primes, group="Work", agent=Agent(a.endpoint))(10)
    finally:
        a.close()


def test_calls_can_be_kept_on_chosen_computers(tmp_path):
    devices = [{"id": "d1", "name": "DESK"}, {"id": "d2", "name": "Laptop"}, {"id": "d3", "name": "Old", "revoked": True}]
    a = FakeAgent(tmp_path, [{"id": "g1", "name": "Lab", "devices": devices}])
    try:
        assert ncompute.remote(count_primes, computers=["desk"], agent=Agent(a.endpoint))(10) == 4
        placement = a.specs[-1][1]["placement"]
        assert placement["only_devices"] == ["d1"] and placement["pin_device"] == "d1"
        assert placement["avoid_devices"] == ["d2"]
        ncompute.remote(count_primes, computers=["DESK", "d2"], agent=Agent(a.endpoint))(10)
        placement = a.specs[-1][1]["placement"]
        assert placement["only_devices"] == ["d1", "d2"] and placement["pin_device"] is None
        assert "only_devices" not in ncompute.remote(count_primes, agent=Agent(a.endpoint))._spec((1,), {})["placement"]
        for wrong in (["Tower"], ["Old"]):
            with pytest.raises(RemoteError, match="No computer named .* Its computers: DESK, Laptop"):
                ncompute.remote(count_primes, computers=wrong, agent=Agent(a.endpoint))(10)
        with pytest.raises(RemoteError, match="at least one computer"):
            ncompute.remote(count_primes, computers=[])
    finally:
        a.close()


def test_only_json_crosses_computers(agent):
    f = ncompute.remote(count_primes, agent=Agent(agent.endpoint))
    with pytest.raises(RemoteError, match="JSON"):
        f({1, 2})
    with pytest.raises(RemoteError, match="256 KiB"):
        f("x" * 300_000)
    assert agent.specs == []


def test_self_containment_is_checked_when_decorating():
    with pytest.raises(RemoteError, match=r"outside it \(SCALE\)"):
        ncompute.remote(uses_a_global)

    def outer():
        factor = 2

        def inner(x):
            return x * factor

        return inner

    with pytest.raises(RemoteError, match="enclosing function"):
        ncompute.remote(outer())
    # Attribute names are not globals.
    assert 'items.count("a")' in build_program(counts_letters)


def test_decorators_are_stripped_from_the_program():
    @ncompute.remote(
        cpu=1,
    )
    def double(x):
        return 2 * x

    program = build_program(double.fn)
    assert "@ncompute" not in program
    assert program.count("def double(x):") == 1


def test_gpu_requests_use_the_cuda_image(agent):
    f = ncompute.remote(count_primes, gpu="2 GiB", agent=Agent(agent.endpoint))
    spec = f._spec((10,), {})
    assert spec["image"] == "ncompute/worker-pytorch:2.14.1-cu130"
    assert spec["resources"]["gpu"] == {"vram_bytes": 2 * 1024**3}


def test_memory_sizes():
    assert _bytes(1024) == 1024
    assert _bytes("2 GiB") == 2 * 1024**3
    assert _bytes("1.5gb") == 1_500_000_000
    with pytest.raises(ValueError):
        _bytes("lots")


def test_a_missing_app_is_reported_plainly(tmp_path):
    with pytest.raises(AgentError, match="not seem to be running") as e:
        Agent(tmp_path / "missing.json")
    assert e.value.code == "NOT_RUNNING"


def test_the_token_never_appears_in_repr(agent):
    assert TOKEN not in repr(Agent(agent.endpoint))


def test_a_wrong_token_is_refused(agent, tmp_path):
    wrong = tmp_path / "wrong.json"
    wrong.write_text(json.dumps({"port": agent.server.server_address[1], "token": "nope", "pid": 1}))
    with pytest.raises(AgentError) as e:
        Agent(wrong).groups()
    assert e.value.status == 401


def test_the_raised_exception_is_found_in_the_log():
    from ncompute.remoting import _raised

    traceback = [
        "[stdout] working",
        "[stderr] Traceback (most recent call last):",
        '[stderr]   File "/nc/in/main.py", line 11, in divide',
        "[stderr]     return a / b",
        "[stderr]            ~~^~~",
        "[stderr] ZeroDivisionError: division by zero",
    ]
    assert _raised(traceback) == "ZeroDivisionError: division by zero"
    assert _raised(["[stderr] Traceback (most recent call last):", "[stderr] KeyboardInterrupt"]) == "KeyboardInterrupt"
    assert _raised(["[stderr] killed"]) is None, "no traceback: nothing to quote"
