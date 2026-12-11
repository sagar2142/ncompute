"""Pipelines: calls and scripts that run after each other, against a fake local agent that
runs each job for real (and, like the group host, never runs a step after a failed one)."""

import json

import pytest
from fake_agent import FakeAgent

import ncompute
from ncompute import cli
from ncompute.client import Agent
from ncompute.remoting import RemoteError


def prepare(n):
    return list(range(n))


def total(values, scale=1):
    return sum(values) * scale


def combine(a, b):
    return {"a": a, "b": b}


def broken(values):
    raise RuntimeError("cannot train on " + str(len(values)) + " rows")


@pytest.fixture
def agent(tmp_path):
    a = FakeAgent(tmp_path / "agent", [{"id": "g1", "name": "Lab", "devices": []}])
    yield a
    a.close()


@pytest.fixture(autouse=True)
def fast(monkeypatch):
    monkeypatch.setattr(cli, "POLL_SECONDS", 0)


def test_a_submitted_call_as_an_argument_runs_first_and_passes_its_value(agent):
    a = Agent(agent.endpoint)
    prep = ncompute.remote(prepare, agent=a)
    add = ncompute.remote(total, agent=a)
    data = prep.submit(5)
    assert add(data, scale=2) == 20
    _, spec = agent.specs[1]
    assert spec["after"] == [data.id]
    call = json.loads(spec["inline_files"]["args.json"])
    assert call == {"args": [{"__ncompute_job__": data.id}], "kwargs": {"scale": 2}}


def test_values_nest_and_after_orders_without_passing_a_value(agent):
    a = Agent(agent.endpoint)
    prep = ncompute.remote(prepare, agent=a)
    both = ncompute.remote(combine, agent=a)
    x, y = prep.submit(2), prep.submit(3)
    assert both(x, {"rows": [y]}) == {"a": [0, 1], "b": {"rows": [[0, 1, 2]]}}
    assert agent.specs[-1][1]["after"] == [x.id, y.id]
    gate = prep.submit(1)
    assert both.after(gate)(1, 2) == {"a": 1, "b": 2}
    assert agent.specs[-1][1]["after"] == [gate.id]
    with pytest.raises(TypeError):
        both.after("not a job")


def test_a_call_after_a_failed_one_fails_without_running(agent):
    a = Agent(agent.endpoint)
    prep = ncompute.remote(prepare, agent=a)
    train = ncompute.remote(broken, agent=a)
    add = ncompute.remote(total, agent=a)
    model = train.submit(prep.submit(3))
    with pytest.raises(RemoteError, match="Did not run"):
        add(model)


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def run(agent, *argv):
    return cli.main(list(argv), agent=Agent(agent.endpoint))


def test_the_command_runs_a_pipeline_file_in_order(agent, tmp_path, capsys):
    write(tmp_path / "p" / "prep.py", "import ncompute\nncompute.result({'rows': 4})\n")
    write(tmp_path / "p" / "train" / "main.py", "\n".join([
        "import json, os, ncompute",
        "rows = json.load(open(os.environ['NC_AFTER_PREP']))['rows']",
        "ncompute.result({'trained_on': rows})",
    ]))
    write(tmp_path / "p" / "eval.py", "\n".join([
        "import json, os, ncompute",
        "ncompute.result({'score': json.load(open(os.environ['NC_AFTER_TRAIN']))['trained_on'] / 8})",
    ]))
    pipe = write(tmp_path / "p" / "nightly.json", json.dumps({"name": "nightly", "step": [
        {"name": "eval", "run": "eval.py", "after": ["train"]},
        {"name": "prep", "run": "prep.py"},
        {"name": "train", "run": "train", "after": ["prep"], "cpu": 2, "memory": "2 GiB"},
    ]}))
    assert run(agent, "pipeline", str(pipe)) == 0
    out, err = capsys.readouterr()
    assert json.loads(out) == {"score": 0.5}
    assert "Started pipeline nightly in Lab: prep, train, eval" in err
    kind, body = agent.requests[0]
    assert kind == "pipelines" and body["request_id"]
    assert [s["key"] for s in body["steps"]] == ["eval", "prep", "train"], "sent as written; the host orders them"
    train = next(s for s in body["steps"] if s["key"] == "train")
    assert train["after"] == ["prep"]
    assert train["spec"]["name"] == "nightly: train"
    assert train["spec"]["resources"]["cpu_millicores"] == 2000
    assert set(train["files"]) == {"main.py"}


def test_a_failed_step_stops_the_steps_after_it(agent, tmp_path, capsys):
    write(tmp_path / "p" / "prep.py", "raise SystemExit(3)\n")
    write(tmp_path / "p" / "train.py", "print('never')\n")
    pipe = write(tmp_path / "p" / "p.json", json.dumps({"step": [
        {"name": "prep", "run": "prep.py"}, {"name": "train", "run": "train.py", "after": ["prep"]},
    ]}))
    assert run(agent, "pipeline", str(pipe)) == 1
    _, err = capsys.readouterr()
    assert "Did not run: “p: prep”, which it runs after, failed." in err


@pytest.mark.parametrize("steps, message", [
    ([], "has no steps"),
    ([{"name": "a"}], "needs run"),
    ([{"name": "Bad Name", "run": "a.py"}], "needs a name"),
    ([{"name": "a", "run": "a.py", "colour": "red"}], "unknown settings: colour"),
    ([{"name": "a", "run": "missing.py"}], "does not exist"),
    ([{"name": "a", "run": "a.py", "inputs": ["nostep"]}], "step/object"),
])
def test_pipeline_files_are_checked_before_anything_runs(agent, tmp_path, capsys, steps, message):
    write(tmp_path / "p" / "a.py", "print(1)\n")
    pipe = write(tmp_path / "p" / "p.json", json.dumps({"step": steps}))
    assert run(agent, "pipeline", str(pipe)) == 2
    assert message in capsys.readouterr().err
    assert agent.requests == []


def test_run_after_a_job_by_its_short_id(agent, tmp_path, capsys):
    first = write(tmp_path / "w" / "first.py", "import ncompute\nncompute.result(7)\n")
    second = write(tmp_path / "w" / "second.py", "\n".join([
        "import glob, json, ncompute",
        "(path,) = glob.glob('/nc/in/after/*.json'.replace('/nc/in', __import__('os').environ['NC_IN_DIR']))",
        "ncompute.result(json.load(open(path)) * 6)",
    ]))
    assert run(agent, "run", str(first), "-d") == 0
    first_id = capsys.readouterr().out.strip()
    assert run(agent, "run", str(second), "--after", first_id[:8]) == 0
    assert capsys.readouterr().out.strip() == "42"
    assert agent.specs[-1][1]["after"] == [first_id]
