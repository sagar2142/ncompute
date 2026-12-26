"""The `ncompute` command against a fake local agent that runs each job for real."""

import base64
import shutil

import pytest
from fake_agent import FakeAgent

from ncompute import cli
from ncompute.cli import UsageError, _safe_target, new_lines
from ncompute.client import Agent

DEVICES = [{"id": "d1", "name": "DESK", "online": True, "os": "windows", "arch": "x86_64"},
           {"id": "d2", "name": "Laptop", "online": False, "os": "linux", "arch": "x86_64"}]
STEPS = [{"state": "PENDING", "waiting_reason": "No computer has 4 free cores right now"},
         {"state": "RUNNING", "on": "DESK", "lines": 1},
         {"state": "RUNNING", "on": "DESK", "lines": 2}]


@pytest.fixture(autouse=True)
def fast(monkeypatch):
    monkeypatch.setattr(cli, "POLL_SECONDS", 0)


@pytest.fixture
def agent(tmp_path):
    a = FakeAgent(tmp_path / "agent", [{"id": "g1", "name": "Lab", "devices": DEVICES}], steps=STEPS)
    yield a
    a.close()


def run(agent, *argv):
    return cli.main(list(argv), agent=Agent(agent.endpoint))


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def test_runs_a_script_with_its_arguments_and_shows_the_log_once(agent, tmp_path, capsys):
    script = write(tmp_path / "work" / "square.py", "\n".join([
        "import sys, ncompute",
        "n = int(sys.argv[1])",
        "print('squaring', n)",
        "print('flag', sys.argv[2])",
        "ncompute.result({'square': n * n})",
    ]))
    assert run(agent, "run", str(script), "--cpu", "4", "--memory", "2 GiB", "--on", "desk", "--", "7", "--fast") == 0
    out, err = capsys.readouterr()
    assert out.splitlines() == ["squaring 7", "flag --fast", "{", '  "square": 49', "}"]
    assert "Waiting: No computer has 4 free cores right now" in err
    assert err.count("Running on DESK") == 1, "progress alone is not repeated"
    assert "Succeeded on DESK" in err

    kind, body = agent.requests[0]
    assert kind == "workspace-jobs" and body["request_id"]
    spec = body["spec"]
    assert spec["name"] == "square"
    assert spec["image"] == "ncompute/worker-python:3.12-cpu"
    assert spec["project"] == {"snapshot": None, "entry": "square.py"}
    assert spec["command"] == ["7", "--fast"]
    assert spec["resources"]["cpu_millicores"] == 4000
    assert spec["resources"]["memory_bytes"] == 2 * 1024**3
    assert spec["placement"]["only_devices"] == ["d1"]
    assert spec["collect_outputs"] is True
    assert base64.b64decode(body["files"]["square.py"]) == script.read_bytes()


def test_a_folder_sends_its_files_but_not_secrets_or_dependencies(agent, tmp_path, capsys):
    project = tmp_path / "proj"
    write(project / "main.py", "from helpers.maths import double\nimport ncompute\nncompute.result(double(21))\n")
    write(project / "helpers" / "__init__.py", "")
    write(project / "helpers" / "maths.py", "def double(x):\n    return 2 * x\n")
    write(project / "data" / "notes.txt", "kept")
    for left_out in (".env", ".env.local", "id.pem", ".git/config", "node_modules/x/index.js",
                     "__pycache__/a.pyc", ".venv/bin/python", "scratch.tmp"):
        write(project / left_out, "secret")
    assert run(agent, "run", str(project), "--exclude", "*.tmp") == 0
    out, err = capsys.readouterr()
    assert out.strip() == "42"
    assert "(4 files, 8 left out)" in err
    body = agent.requests[0][1]
    assert sorted(body["files"]) == ["data/notes.txt", "helpers/__init__.py", "helpers/maths.py", "main.py"]
    assert body["spec"]["name"] == "proj"


def test_the_entry_script_of_a_folder_is_chosen_or_named(agent, tmp_path, capsys):
    project = tmp_path / "two"
    write(project / "train.py", "print('training')")
    write(project / "eval.py", "print('evaluating')")
    assert run(agent, "run", str(project)) == 0
    assert agent.specs[-1][1]["project"]["entry"] == "train.py"
    assert run(agent, "run", str(project), "--entry", "eval.py") == 0
    assert "evaluating" in capsys.readouterr().out

    other = tmp_path / "other"
    write(other / "a.py", "")
    write(other / "b.py", "")
    assert run(agent, "run", str(other)) == 2
    assert "Say which script to run with --entry (scripts at the top of the folder: a.py, b.py)" in capsys.readouterr().err
    assert run(agent, "run", str(other), "--entry", "c.py") == 2
    assert "c.py is not in" in capsys.readouterr().err


def test_output_files_come_back(agent, tmp_path, capsys):
    script = write(tmp_path / "plot.py", "\n".join([
        "import os",
        "os.makedirs('charts', exist_ok=True)",
        "open('charts/a.csv', 'w').write('x,y\\n1,2\\n')",
        "open('summary.txt', 'w').write('done')",
    ]))
    saved = tmp_path / "results"
    assert run(agent, "run", str(script), "-o", str(saved)) == 0
    assert (saved / "charts" / "a.csv").read_text() == "x,y\n1,2\n"
    assert (saved / "summary.txt").read_text() == "done"
    assert "Saved 2 output files" in capsys.readouterr().err

    assert run(agent, "outputs", "last") == 0
    listing = capsys.readouterr().out
    assert "charts/a.csv" in listing and "summary.txt" in listing
    again = tmp_path / "again"
    assert run(agent, "outputs", "last", "-o", str(again)) == 0
    assert (again / "summary.txt").read_text() == "done"


@pytest.mark.skipif(not shutil.which("node"), reason="needs Node.js")
def test_node_scripts_run_in_the_node_environment(agent, tmp_path, capsys):
    script = write(tmp_path / "hello.mjs", "\n".join([
        "import { writeFileSync } from 'node:fs';",
        "import { join } from 'node:path';",
        "console.log('hello from node', process.argv[2]);",
        "writeFileSync(join(process.env.NC_OUT_DIR ?? '/nc/out', 'result.json'), JSON.stringify({ ok: true }));",
    ]))
    assert run(agent, "run", str(script), "--", "there") == 0
    out = capsys.readouterr().out
    assert "hello from node there" in out and '"ok": true' in out
    spec = agent.specs[-1][1]
    assert spec["image"] == "ncompute/worker-node:26"
    assert spec["project"]["entry"] == "hello.mjs" and spec["command"] == ["there"]


@pytest.mark.skipif(not shutil.which("bash") or "system32" in (shutil.which("bash") or "").lower(),
                    reason="needs a bash that reads Windows paths (Git Bash) or a Unix bash")
def test_bash_scripts_run_with_bash(agent, tmp_path, capsys):
    script = write(tmp_path / "job.sh", 'echo "args: $*"\n')
    assert run(agent, "run", str(script), "--", "a", "b") == 0
    assert "args: a b" in capsys.readouterr().out
    spec = agent.specs[-1][1]
    assert spec["project"] == {"snapshot": None, "entry": None}
    assert spec["command"] == ["bash", "/nc/in/project/job.sh", "a", "b"]


def test_a_failure_is_reported_with_the_exception(agent, tmp_path, capsys):
    script = write(tmp_path / "bad.py", "print('about to fail')\n1 / 0\n")
    assert run(agent, "run", str(script)) == 1
    out, err = capsys.readouterr()
    assert "about to fail" in out
    assert "ZeroDivisionError: division by zero" in err
    assert "Failed: ZeroDivisionError: division by zero (exit code 1)" in err


def test_detach_prints_the_job_id(agent, tmp_path, capsys):
    script = write(tmp_path / "quick.py", "print('hi')")
    assert run(agent, "run", str(script), "--detach") == 0
    job_id = capsys.readouterr().out.strip()
    assert job_id in agent.jobs and agent.reads.get(job_id) is None


def test_jobs_logs_show_result_and_cancel(agent, tmp_path, capsys):
    script = write(tmp_path / "answer.py", "import ncompute\nprint('thinking')\nncompute.result(42)\n")
    assert run(agent, "run", str(script), "-d") == 0
    job_id = capsys.readouterr().out.strip()

    assert run(agent, "jobs") == 0
    table = capsys.readouterr().out.splitlines()
    assert table[0].split() == ["ID", "STATE", "NAME", "COMPUTER", "STARTED"]
    assert table[1].split()[:4] == [cli.short_id(job_id), "succeeded", "answer", "DESK"]

    assert run(agent, "logs", job_id[:6], "--follow") == 0
    assert capsys.readouterr().out.splitlines() == ["thinking"]
    assert run(agent, "result", "last") == 0
    assert capsys.readouterr().out.strip() == "42"
    assert run(agent, "show", job_id) == 0
    shown = capsys.readouterr().out
    assert "State:" in shown and "Succeeded on DESK" in shown and "42" in shown
    assert run(agent, "cancel", job_id[:8]) == 0
    assert agent.cancelled == [job_id]
    assert run(agent, "result", job_id) == 1


def test_job_ids_must_be_clear(agent, tmp_path, capsys):
    agent.history["g1"] = [{"id": "abcd1111-0000-0000-0000-000000000000", "name": "a", "state": "SUCCEEDED"},
                           {"id": "abcd2222-0000-0000-0000-000000000000", "name": "b", "state": "SUCCEEDED"}]
    assert run(agent, "result", "abcd") == 2
    assert "abcd matches 2 jobs" in capsys.readouterr().err
    assert run(agent, "result", "ffff") == 2
    assert "No recent job has the ID ffff" in capsys.readouterr().err
    assert run(agent, "result", "../../v1/status") == 2
    assert "is not a job ID" in capsys.readouterr().err


def test_short_ids_tell_apart_jobs_started_in_the_same_minute(agent, capsys):
    # Job IDs are UUIDv7: two jobs started together share their first characters.
    a, b = "01a2609c-6f1e-7a10-8c3d-5b2e9f0a1c44", "01a2609c-7a02-7c55-9e01-d4c3b2a19f87"
    agent.history["g1"] = [{"id": a, "name": "Notebook", "state": "SUCCEEDED", "result": {"n": 1}},
                           {"id": b, "name": "Install Python packages: jupyterlab", "state": "SUCCEEDED"}]
    assert (cli.short_id(a), cli.short_id(b)) == ("9f0a1c44", "b2a19f87")
    assert cli.resolve_job(Agent(agent.endpoint), cli.short_id(a)) == a
    assert cli.resolve_job(Agent(agent.endpoint), "a1c44") == a, "the end of the ID is enough"
    assert cli.resolve_job(Agent(agent.endpoint), "01a2609c-6f1e") == a, "so is enough of its start"
    assert run(agent, "result", "01a2609c") == 2
    assert "matches 2 jobs" in capsys.readouterr().err


def test_status_and_computers(agent, capsys):
    assert run(agent, "status") == 0
    out = capsys.readouterr().out
    assert "Signed in: yes" in out and "Group Lab: 1 of 2 computers online" in out
    assert run(agent, "computers") == 0
    rows = capsys.readouterr().out.splitlines()
    assert rows[1].split() == ["DESK", "online", "windows", "x86_64"]
    assert rows[2].split()[:2] == ["Laptop", "offline"]


def test_mistakes_are_explained_without_a_traceback(agent, tmp_path, capsys):
    script = write(tmp_path / "x.py", "")
    cases = [
        (["run", str(tmp_path / "missing.py")], "is not a file or folder"),
        (["run", str(write(tmp_path / "notes.txt", "hi"))], "use a .py, .js, .mjs, .cjs or .sh script"),
        (["run", str(script), "--runtime", "node"], "x.py is not a node script"),
        (["run", str(script), "--env", "1BAD=x"], "--env takes NAME=VALUE"),
        (["run", str(script), "--on", "Tower"], "No computer named 'Tower' in Lab. Its computers: DESK, Laptop"),
        (["run", str(script), "--memory", "lots"], "memory must be bytes"),
        (["run", str(script), "--group", "Work"], "No group named 'Work'"),
        (["run", str(script), "--gpu", "--runtime", "python"], "GPU jobs run Python in the PyTorch CUDA environment"),
    ]
    for argv, message in cases:
        assert run(agent, *argv) == 2, argv
        assert message in capsys.readouterr().err
    assert agent.specs == []


def test_gpu_jobs_use_the_cuda_environment(agent, tmp_path):
    script = write(tmp_path / "gpu.py", "print('gpu')")
    assert run(agent, "run", str(script), "--gpu", "4 GiB", "-d") == 0
    spec = agent.specs[-1][1]
    assert spec["image"] == "ncompute/worker-pytorch:2.14.1-cu130"
    assert spec["resources"]["gpu"] == {"vram_bytes": 4 * 1024**3}


def test_a_missing_app_is_reported_plainly(tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("NC_AGENT_ENDPOINT", str(tmp_path / "none.json"))
    assert cli.main(["jobs"]) == 2
    assert "does not seem to be running" in capsys.readouterr().err


def test_large_files_are_refused_before_sending(agent, tmp_path, capsys):
    big = tmp_path / "big"
    write(big / "main.py", "")
    (big / "weights.bin").write_bytes(b"\0" * (8 * 1024 * 1024 + 1))
    assert run(agent, "run", str(big)) == 2
    assert "weights.bin is larger than 8 MiB" in capsys.readouterr().err


def test_log_lines_are_shown_once_as_the_tail_moves():
    assert new_lines([], ["a", "b"]) == ["a", "b"]
    assert new_lines(["a", "b"], ["a", "b", "c"]) == ["c"]
    assert new_lines(["a", "b", "c"], ["b", "c", "d", "e"]) == ["d", "e"]
    assert new_lines(["a", "b"], ["a", "b"]) == []
    assert new_lines(["x"], ["y"]) == ["y"]


def test_output_paths_stay_in_the_chosen_folder(tmp_path):
    assert _safe_target(tmp_path, "a/b.txt") == tmp_path / "a" / "b.txt"
    for bad in ("../x", "a/../../x", "/etc/passwd", "C:/x", "a//b", ""):
        with pytest.raises(UsageError):
            _safe_target(tmp_path, bad)


def test_the_module_runs_as_a_command(tmp_path):
    import subprocess
    import sys

    p = subprocess.run([sys.executable, "-m", "ncompute", "--help"], capture_output=True, text=True)
    assert p.returncode == 0 and "run" in p.stdout and "outputs" in p.stdout


def test_priority_is_sent_when_not_normal(agent, tmp_path):
    script = write(tmp_path / "p.py", "print(1)")
    assert run(agent, "run", str(script), "-d") == 0
    assert "priority" not in agent.specs[-1][1]
    assert run(agent, "run", str(script), "--priority", "low", "-d") == 0
    assert agent.specs[-1][1]["priority"] == "low"


def test_packages_come_from_the_folder_or_the_command_line(agent, tmp_path):
    project = tmp_path / "proj"
    write(project / "main.py", "print('hi')")
    write(project / "requirements.txt", "# tables\ntabulate==0.9.0\n")
    assert run(agent, "run", str(project), "-d") == 0
    assert agent.specs[-1][1]["packages"] == {"kind": "python", "manifest": "# tables\ntabulate==0.9.0\n"}
    assert run(agent, "run", str(project), "--no-packages", "-d") == 0
    assert "packages" not in agent.specs[-1][1]
    assert run(agent, "run", str(project), "--packages", "pandas, numpy==2.1.3", "-d") == 0
    assert agent.specs[-1][1]["packages"] == {"kind": "python", "manifest": "pandas\nnumpy==2.1.3\n"}

    node = tmp_path / "web"
    write(node / "index.mjs", "console.log(1)")
    write(node / "package.json", '{"name": "web", "dependencies": {"ms": "2.1.3"}}')
    write(node / "package-lock.json", '{"lockfileVersion": 3}')
    assert run(agent, "run", str(node), "-d") == 0
    sent = agent.specs[-1][1]["packages"]
    assert sent["kind"] == "node" and '"ms": "2.1.3"' in sent["manifest"] and sent["lock"] == '{"lockfileVersion": 3}'

    script = write(tmp_path / "one.mjs", "console.log(1)")
    assert run(agent, "run", str(script), "--packages", "ms@2.1.3 @scope/pkg", "-d") == 0
    deps = __import__("json").loads(agent.specs[-1][1]["packages"]["manifest"])["dependencies"]
    assert deps == {"ms": "2.1.3", "@scope/pkg": "latest"}

    reqs = write(tmp_path / "reqs.txt", "idna==3.10\n")
    assert run(agent, "run", str(tmp_path / "proj" / "main.py"), "--requirements", str(reqs), "-d") == 0
    assert agent.specs[-1][1]["packages"]["manifest"] == "idna==3.10\n"


def test_package_mistakes_are_reported_before_sending(agent, tmp_path, capsys):
    script = write(tmp_path / "p.py", "print(1)")
    count = len(agent.specs)
    assert run(agent, "run", str(script), "--packages", "a", "--requirements", str(script)) == 2
    assert "not both" in capsys.readouterr().err
    assert run(agent, "run", str(script), "--packages=-r other.txt") == 2
    assert run(agent, "run", str(script), "--requirements", str(tmp_path / "missing.txt")) == 2
    assert len(agent.specs) == count


def test_metrics_show_the_last_value_and_range_per_run(agent, tmp_path, capsys):
    script = write(tmp_path / "w" / "learn.py", "\n".join([
        "import ncompute",
        "for epoch in range(3):",
        "    ncompute.metric(loss=1.0 / (epoch + 1), step=epoch)",
        "ncompute.metric({'val/acc': 0.9})",
    ]))
    assert run(agent, "run", str(script), "-d") == 0
    job_id = capsys.readouterr().out.strip()
    assert run(agent, "metrics", job_id[:8]) == 0
    out = capsys.readouterr().out
    assert "loss (last, best)" in out and "val/acc (last, best)" in out
    assert "0.3333 @2, 0.3333..1" in out
    assert "0.9 @3, 0.9..0.9" in out, "a metric without a step is the step after the previous one"


def test_the_state_line_says_that_files_are_being_copied():
    job = {"state": "RUNNING", "lease_holder_name": "DESK", "waiting_reason": "Copying model: 1.2 GB of 3.1 GB (38%)"}
    assert cli.describe(job) == "Copying model to DESK: 1.2 GB of 3.1 GB (38%)"
    assert cli.describe(job, progress=False) == "Copying model to DESK"
    assert cli.describe({**job, "waiting_reason": None}) == "Running on DESK"


def test_waiting_reason_has_numbers_people_read():
    why = ("no eligible device among 2: desk (gpu0 VRAM: requested 6442450944 B > schedulable 6439305216 B); "
           "laptop (offline; cpu: requested 6000m > schedulable 400m; memory: requested 8589934592 B > schedulable 0 B)")
    assert cli.describe({"state": "PENDING", "waiting_reason": why}) == (
        "Waiting: no eligible device among 2: desk (graphics memory: asks for 6.000 GiB, 5.997 GiB free); "
        "laptop (offline; processor cores: asks for 6.0, 0.4 free; memory: asks for 8.0 GiB, 0.0 GiB free)")


# ---------------------------------------------------------------- teaching a model

FETCH = """import os, sys, ncompute
d = os.path.join(os.environ["NC_OUT_DIR"], "objects", "model"); os.makedirs(d)
open(os.path.join(d, "weights"), "w").write("w")
ncompute.result({"revision": (sys.argv + ["aaa"])[2]})
"""
TEACH = """import json, os, sys, ncompute
here = os.environ["NC_IN_DIR"]
assert os.path.exists(os.path.join(here, "objects", "model", "weights")) and os.path.exists(os.path.join(here, "_lora.py"))
d = os.path.join(os.environ["NC_OUT_DIR"], "objects", "adapter"); os.makedirs(d)
open(os.path.join(d, "adapter"), "w").write(" ".join(os.listdir(os.path.join(here, "project"))))
ncompute.result({"revision": "aaa", "answers": [{"ask": "Open?", "wanted": "8 to 5", "before": "I do not know.", "after": "From 8 to 5."}]})
"""


@pytest.fixture
def stand_ins(monkeypatch):
    """Programs that leave what the real ones leave, without a model."""
    real = cli._script
    programs = {"_fetch_model.py": FETCH, "_finetune_model.py": TEACH, "_serve_model.py": "import time; time.sleep(60)"}
    monkeypatch.setattr(cli, "_script", lambda name: programs.get(name) or real(name))


def test_teaches_a_model_from_examples_and_starts_it(agent, tmp_path, capsys, stand_ins):
    examples = write(tmp_path / "faq.txt", "Q: Open?\nA: 8 to 5\n\nQ: Dogs?\nA: Yes\n")
    assert run(agent, "teach", str(examples), "--name", "Shop helper", "--no-gpu") == 0
    out, err = capsys.readouterr()
    assert "Teaching Qwen/Qwen2.5-0.5B-Instruct from 2 examples in Lab" in err
    assert "before: I do not know." in out and "now:    From 8 to 5." in out
    assert "ncompute model \"Shop helper\"" in out
    (_, fetch), (_, teach) = agent.specs
    assert fetch["network"] is True and not teach.get("network")
    assert teach["name"] == "Teach: Shop helper" and "--seed" not in teach["command"]
    assert teach["resources"]["memory_bytes"] == 5 * 1024**3 and teach["resources"]["gpu"] is None
    assert teach["checkpoint"] == {"adapter": "pytorch", "interval_seconds": 120, "replicas": 2}
    job = next(i for i, j in agent.jobs.items() if j["name"] == "Teach: Shop helper")
    agent.taught["g1"] = [{"name": "Shop helper", "base": "Qwen/Qwen2.5-0.5B-Instruct", "job": job, "state": "SUCCEEDED",
                           "result": agent.jobs[job]["result"]}]

    with pytest.raises(UsageError, match="already"):
        cli.cmd_teach(Agent(agent.endpoint), cli.parser().parse_args(["teach", str(examples), "--name", "shop helper"]), None)
    assert run(agent, "model", "shop helper", "--detach") == 0
    _, serve = agent.specs[-1]
    assert serve["name"] == "Model: Shop helper"
    assert [o["name"] for o in serve["objects"]] == ["model", "adapter"] and serve["objects"][1]["scope"] == job
    assert serve["command"][-2:] == ["--adapter", "/nc/in/objects/adapter"] and "_lora.py" in serve["inline_files"]

    # On a card that shares less than the whole model takes: in 4 bits, as it was taught.
    gpu = {"shared": True, "vram_bytes": {"contributed": 1280 * 2**20}}
    agent.groups[0] = {**agent.groups[0], "devices": [{**DEVICES[0], "capacity": {"gpus": [gpu]}}]}
    assert run(agent, "model", "Shop helper", "--gpu", "--detach") == 0
    serve = agent.specs[-1][1]
    assert serve["command"][-2:] == ["--bits", "4"]
    assert serve["resources"]["gpu"] == {"vram_bytes": 1024 * 2**20} and serve["resources"]["memory_bytes"] == 3 * 1024**3
    gpu["vram_bytes"]["contributed"] = 4 * 1024**3
    assert run(agent, "model", "Shop helper", "--gpu", "--detach") == 0
    assert "--bits" not in agent.specs[-1][1]["command"]

    # The group has another version of the model by now: what was taught needs its own.
    agent.steps = []
    agent.taught["g1"][0]["result"]["revision"] = "bbb"
    assert run(agent, "model", "Shop helper", "--detach") == 0
    assert agent.specs[-2][1]["command"] == ["/nc/in/main.py", "Qwen/Qwen2.5-0.5B-Instruct", "bbb"]


def test_a_copy_is_found_however_long_ago_it_was_downloaded(agent, stand_ins, tmp_path):
    """Found on a busy group: the download was not among its last 100 jobs, and 3 GB came again."""
    copy = {"model": cli.DEFAULT_MODEL, "download": "old", "revision": "aaa", "size_bytes": 10**9, "computers": ["DESK"]}
    agent.copies["g1"] = [{**copy, "model": "a/other"}, copy]
    (tmp_path / "agent" / "old" / "out" / "objects" / "model").mkdir(parents=True)
    assert run(agent, "model", "--detach") == 0
    assert agent.specs[-1][1]["objects"] == [{"scope": "old", "name": "model"}]
    assert len(agent.specs) == 1, "nothing is downloaded"
    agent.copies["g1"] = [{**copy, "computers": []}]  # nobody who has it is in the group now
    assert run(agent, "model", "--detach") == 0
    assert agent.specs[-2][1]["name"].startswith("Model download: ")


def computer(name, memory, *cards):
    gib = 1024**3
    return {"id": f"d-{name}", "name": name, "online": True, "capacity": {
        "memory_bytes": {"contributed": memory * gib},
        "gpus": [{"shared": True, "vram_bytes": {"contributed": int(c * gib)}} for c in cards]}}


def test_teaches_on_several_computers_at_once(agent, tmp_path, capsys, monkeypatch, stand_ins):
    helper_id = "0" * 8 + "-0000-4000-8000-" + "0" * 12
    monkeypatch.setattr(agent, "run", lambda group, spec, files, job_id=None: agent.jobs.setdefault(job_id or helper_id, {
        "id": job_id or helper_id, "room_id": group, "name": spec["name"], "spec": spec, "state": "PENDING", "log_tail": []}))
    group = next(g for g in agent.groups if g["id"] == "g1")
    monkeypatch.setitem(group, "devices", [computer("A", 8, 2), computer("B", 8, 6), computer("C", 8), computer("D", 2, 8),
                                           {**computer("E", 8, 8), "online": False}])
    examples = write(tmp_path / "faq.txt", "Q: Open?\nA: 8 to 5\n\nQ: Dogs?\nA: Yes\n")
    assert run(agent, "teach", str(examples), "--name", "Shop", "--computers", "all", "--seed", "3", "--detach") == 0
    assert "on 2 computers" in capsys.readouterr().err
    _, (_, teach), (_, helper) = agent.specs
    # What the smaller card has room for, on either of the two.
    assert teach["resources"]["gpu"] == helper["resources"]["gpu"] == {"vram_bytes": 2 * 1024**3}
    assert sorted(teach["placement"]["only_devices"]) == ["d-A", "d-B"] == sorted(helper["placement"]["only_devices"])
    training = next(i for i, j in agent.jobs.items() if j["name"] == "Teach: Shop")
    assert teach["command"][teach["command"].index("--seed") + 1] == "3"
    assert teach["team"] == {"port": 8790} and helper["team"] == {"port": 8790, "helps": training}
    assert helper["name"] == "Help: Shop" and helper["command"] == [*teach["command"], "--helps", "--vram", "2048"]
    assert "_team.py" in helper["inline_files"] and "after" not in helper and "NC_STEP" not in helper["env"]
    assert helper["objects"] == teach["objects"] and helper["packages"] == teach["packages"]
    assert helper["checkpoint"]["adapter"] == "none"

    assert run(agent, "assist", training, "--on", "B") == 0
    assert agent.specs[-1][1]["placement"]["only_devices"] == ["d-B"]
    for d in group["devices"]:
        d["capacity"]["gpus"] = computer("x", 1, 1.2)["capacity"]["gpus"]
    assert run(agent, "assist", training) == 0  # less is shared now: it takes less
    assert agent.specs[-1][1]["command"][-2:] == ["--vram", "1024"]
    assert agent.specs[-1][1]["resources"]["gpu"] == {"vram_bytes": 1024**3}
    monkeypatch.setitem(group, "devices", [computer("A", 8, 2), computer("B", 8, 6)])
    for argv, problem in ((["teach", str(examples), "--name", "x", "--computers", "3"], "2 online computers of Lab share enough"),
                          (["teach", str(examples), "--name", "x", "--computers", "2", "--on", "A"], "1 online computer of Lab shares enough"),
                          (["assist", helper_id], "name the training")):
        assert run(agent, *argv) == 2
        assert problem in capsys.readouterr().err
    with pytest.raises(UsageError, match="Only a training"):
        cli.helper_spec({"spec": {"name": "x"}})


def test_teaching_explains_what_is_missing(agent, tmp_path, capsys):
    empty = write(tmp_path / "empty.csv", "name,price,stock\nsoap,3,4\n")
    photo = write(tmp_path / "photo.png", "x")
    for argv, problem in (([str(empty), "--name", "x"], "No examples found"), ([str(photo), "--name", "x"], "has no examples"),
                          ([str(empty), "--name", "a/b"], "The name is"), ([str(empty), "--name", "x", "--model", "gpt"], "not a Hugging Face")):
        assert run(agent, "teach", *argv) == 2
        assert problem in capsys.readouterr().err
    assert run(agent, "model", "Nobody taught this", "--detach") == 2
    assert "nor a model your group taught" in capsys.readouterr().err
    assert not agent.specs


def test_graphics_memory_to_teach_with():
    gib = 1024**3
    assert cli.teach_needs("Qwen/Qwen2.5-0.5B-Instruct", True, 2 * gib) == (3 * gib, 2 * gib)
    assert cli.teach_needs("Qwen/Qwen2.5-0.5B-Instruct", True, 0)[1] == gib
    assert cli.teach_needs("Qwen/Qwen2.5-0.5B-Instruct", False) == (5 * gib, None)
