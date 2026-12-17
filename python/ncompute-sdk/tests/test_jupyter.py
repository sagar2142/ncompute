"""`%%ncompute` notebook cells against a fake local agent that runs each job for real."""

import io

import pytest
from fake_agent import FakeAgent

from ncompute import cli
from ncompute.cli import UsageError
from ncompute.client import Agent
from ncompute.jupyter import CellJob, load_ipython_extension, run_cell, split
from ncompute.remoting import RemoteError

DEVICES = [{"id": "d1", "name": "DESK"}, {"id": "d2", "name": "Laptop"}]


@pytest.fixture(autouse=True)
def fast(monkeypatch):
    monkeypatch.setattr(cli, "POLL_SECONDS", 0)


@pytest.fixture
def agent(tmp_path):
    a = FakeAgent(tmp_path / "agent", [{"id": "g1", "name": "Lab", "devices": DEVICES}],
                  steps=[{"state": "RUNNING", "on": "DESK", "lines": 1}])
    yield a
    a.close()


def cell(agent, line, source, namespace=None):
    out, err = io.StringIO(), io.StringIO()
    value = run_cell(line, source, {} if namespace is None else namespace, agent=Agent(agent.endpoint), out=out, err=err)
    return value, out.getvalue(), err.getvalue()


def test_the_last_line_is_the_cells_value_and_prints_stream(agent):
    value, out, _ = cell(agent, "--cpu 2", "import math\nprint('working')\nprint('still')\nmath.factorial(10)\n")
    assert value == 3628800
    assert out.splitlines() == ["Started job " + cli.short_id(next(iter(agent.jobs))) + " in Lab", "Running on DESK",
                                "working", "still", "Succeeded on DESK"]
    spec = agent.specs[0][1]
    assert spec["image"] == "ncompute/worker-python:3.12-cpu"
    assert spec["resources"]["cpu_millicores"] == 2000
    assert set(spec["inline_files"]) == {"main.py", "cell.py", "vars.json"}
    assert spec["collect_outputs"] is False


def test_variables_go_in_and_the_value_comes_out(agent):
    namespace = {"limit": 30, "words": ["a", "bb"], "ignored": object()}
    value, *_ = cell(agent, "--in limit words --out answer",
                     "primes = [n for n in range(2, limit) if all(n % d for d in range(2, n))]\n"
                     "{'primes': len(primes), 'longest': max(words, key=len)}", namespace)
    assert value is None, "--out stores the value instead of showing it"
    assert namespace["answer"] == {"primes": 10, "longest": "bb"}


def test_a_cell_without_a_value_or_with_its_own_result(agent):
    assert cell(agent, "", "x = 1\n")[0] is None
    assert cell(agent, "", "import ncompute\nncompute.result({'score': 0.9})\n")[0] == {"score": 0.9}
    assert cell(agent, "", "for i in range(2):\n    print(i)\n")[1].count("Succeeded") == 1


def test_an_exception_in_the_cell_is_raised_here_with_its_line(agent):
    with pytest.raises(RemoteError) as e:
        cell(agent, "", "a = 1\nb = 0\na / b\n")
    assert "ZeroDivisionError: division by zero" in str(e.value)
    assert any('File "<cell>", line 3' in line for line in e.value.logs)
    assert any("a / b" in line for line in e.value.logs), "the traceback quotes the cell's line"


def test_no_wait_returns_the_job(agent):
    job, out, _ = cell(agent, "--no-wait", "6 * 7")
    assert isinstance(job, CellJob) and out == ""
    assert job.result(poll=0) == 42


def test_output_files_can_be_saved(agent, tmp_path):
    folder = tmp_path / "saved"
    value, out, _ = cell(agent, f'--outputs "{folder}"', "open('table.csv', 'w').write('a,b')\n'ok'")
    assert value == "ok"
    assert (folder / "table.csv").read_text() == "a,b"
    assert agent.specs[0][1]["collect_outputs"] is True


def test_computers_groups_and_gpus(agent):
    cell(agent, '--on desk --memory "2 GiB" --gpu --name tiny', "1")
    spec = agent.specs[-1][1]
    assert spec["placement"]["only_devices"] == ["d1"]
    assert spec["resources"]["memory_bytes"] == 2 * 1024**3
    assert spec["image"] == "ncompute/worker-pytorch:2.14.1-cu130"
    assert spec["resources"]["gpu"] == {"vram_bytes": 512 * 1024**2}
    assert spec["name"] == "tiny"
    cell(agent, "--runtime pytorch", "1")
    assert agent.specs[-1][1]["image"] == "ncompute/worker-pytorch:2.14.1-cpu"


def test_mistakes_are_reported_before_anything_is_sent(agent):
    cases = [
        ("", "%time x = 1", "The cell must be plain Python"),
        ("--in missing", "1", "There is no variable named missing"),
        ("--in thing", "1", "must be JSON"),
        ("--out 1x", "1", "--out takes a variable name"),
        ("--bogus", "1", "unrecognized arguments: --bogus"),
        ("--gpu --runtime python", "1", "GPU cells run in the PyTorch CUDA environment"),
    ]
    for line, source, message in cases:
        with pytest.raises(UsageError, match=message):
            cell(agent, line, source, {"thing": {1, 2}})
    with pytest.raises(RemoteError, match="No computer named 'Tower'"):
        cell(agent, "--on Tower", "1")
    assert agent.specs == []


def test_magic_lines_split_like_a_shell_but_keep_windows_paths():
    assert split(r'--outputs C:\Users\me\out --memory "4 GiB"') == ["--outputs", r"C:\Users\me\out", "--memory", "4 GiB"]
    assert split("--in a b") == ["--in", "a", "b"]


def test_the_extension_registers_a_line_and_cell_magic(agent, monkeypatch, capsys):
    class Shell:
        user_ns = {"n": 5}
        magics = {}

        def register_magic_function(self, fn, kind, name):
            self.magics[name] = (fn, kind)

    shell = Shell()
    load_ipython_extension(shell)
    magic, kind = shell.magics["ncompute"]
    assert kind == "line_cell"
    monkeypatch.setenv("NC_AGENT_ENDPOINT", str(agent.endpoint))
    assert magic("--in n --out squared", "n * n") is None
    assert shell.user_ns["squared"] == 25
    assert magic("jobs") is None
    assert "Lab" not in capsys.readouterr().err
    assert magic("--in nothing", "1") is None, "mistakes are printed, not raised as tracebacks"
    assert "There is no variable named nothing" in capsys.readouterr().err


def test_cells_can_run_at_low_priority(agent):
    cell(agent, "--priority low", "1")
    assert agent.specs[-1][1]["priority"] == "low"
    with pytest.raises(UsageError, match="invalid choice"):
        cell(agent, "--priority urgent", "1")


def test_cells_can_list_packages(agent, tmp_path):
    cell(agent, '--packages "pandas numpy==2.1.3"', "1")
    assert agent.specs[-1][1]["packages"] == {"kind": "python", "manifest": "pandas\nnumpy==2.1.3\n"}
    reqs = tmp_path / "requirements.txt"
    reqs.write_text("idna==3.10\n", encoding="utf-8")
    cell(agent, f'--requirements "{reqs}"', "1")
    assert agent.specs[-1][1]["packages"]["manifest"] == "idna==3.10\n"
    with pytest.raises(UsageError, match="not both"):
        cell(agent, f'--packages pandas --requirements "{reqs}"', "1")
