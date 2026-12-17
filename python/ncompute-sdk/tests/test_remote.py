"""`ncompute.remote` against a fake local agent that runs each job's program for real."""

import json
import math
import socket

import pytest
from fake_agent import TOKEN, FakeAgent

import ncompute
from ncompute.client import Agent, AgentError
from ncompute.remoting import RemoteError, _bytes, build_program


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


def test_the_token_never_goes_to_a_proxy(agent, monkeypatch):
    """With a proxy set for the web, requests to the app on this computer went there instead."""
    with socket.create_server(("127.0.0.1", 0)) as proxy:
        for name in ("http_proxy", "HTTP_PROXY", "all_proxy"):
            monkeypatch.setenv(name, f"http://127.0.0.1:{proxy.getsockname()[1]}")
        for name in ("no_proxy", "NO_PROXY"):
            monkeypatch.delenv(name, raising=False)
        assert Agent(agent.endpoint, timeout=5).groups()[0]["id"] == "g1"
        proxy.settimeout(0.2)
        with pytest.raises(TimeoutError):
            proxy.accept()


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


def test_two_computers_with_one_name_are_told_apart_by_id(tmp_path):
    devices = [{"id": "d1", "name": "DESK", "online": False}, {"id": "d2", "name": "desk", "online": True}]
    a = FakeAgent(tmp_path, [{"id": "g1", "name": "Lab", "devices": devices}])
    try:
        with pytest.raises(RemoteError) as e:
            ncompute.remote(count_primes, computers=["DESK"], agent=Agent(a.endpoint))(10)
        assert "More than one computer named 'DESK'" in str(e.value)
        assert "Use the id of the one you mean: d1 (offline), d2 (online)" in str(e.value)
        assert ncompute.remote(count_primes, computers=["d2"], agent=Agent(a.endpoint))(10) == 4
        assert a.specs[-1][1]["placement"]["only_devices"] == ["d2"]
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


def test_priority_goes_with_the_call(agent):
    assert "priority" not in ncompute.remote(count_primes, agent=Agent(agent.endpoint))._spec((1,), {})
    low = ncompute.remote(count_primes, priority="low", agent=Agent(agent.endpoint))
    assert low._spec((1,), {})["priority"] == "low"
    with pytest.raises(ValueError, match="low, normal or high"):
        ncompute.remote(count_primes, priority="urgent")


def test_packages_go_with_the_call(agent):
    from ncompute.remoting import packages_setting, split_packages

    assert "packages" not in ncompute.remote(count_primes, agent=Agent(agent.endpoint))._spec((1,), {})
    fn = ncompute.remote(count_primes, packages=["pandas", "numpy==2.1.3"], agent=Agent(agent.endpoint))
    assert fn._spec((1,), {})["packages"] == {"kind": "python", "manifest": "pandas\nnumpy==2.1.3\n"}
    assert ncompute.remote(count_primes, packages="pandas numpy")._packages["manifest"] == "pandas\nnumpy\n"
    assert split_packages("ms@2.1.3,dayjs  x") == ["ms@2.1.3", "dayjs", "x"]
    node = packages_setting("node", ["ms@2.1.3", "@scope/pkg@^1", "dayjs"], lock='{"lockfileVersion": 3}')
    assert json.loads(node["manifest"])["dependencies"] == {"ms": "2.1.3", "@scope/pkg": "^1", "dayjs": "latest"}
    assert node["lock"] == '{"lockfileVersion": 3}'
    for bad in (["-r", "x.txt"], ["git+https://github.com/a/b"], ["./local"], []):
        with pytest.raises(RemoteError):
            ncompute.remote(count_primes, packages=bad)
    with pytest.raises(ValueError):
        packages_setting("ruby", ["rails"])
