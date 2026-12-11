"""Service jobs from the command line: run --serve, open, stop, notebook and model.

The fake agent runs a service as a real process on this computer's loopback and forwards a
local port to it, so these tests talk HTTP through the forward like a user would.
"""

import io
import json
import socket
import sys
import urllib.error
import urllib.request

import pytest
from fake_agent import FakeAgent

from ncompute import cli
from ncompute.client import Agent

SERVER = """
import os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
port = int(sys.argv[1])
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        body = ("hello from " + self.path).encode()
        self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers()
        self.wfile.write(body)
open(os.path.join(os.environ["NC_OUT_DIR"], "notes.txt"), "w").write("kept")
print("listening", flush=True)
HTTPServer(("127.0.0.1", port), H).serve_forever()
"""


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def get(url: str) -> str:
    with urllib.request.urlopen(url, timeout=10) as r:
        return r.read().decode()


@pytest.fixture
def agent(tmp_path, monkeypatch):
    a = FakeAgent(tmp_path / "agent", [{"id": "g1", "name": "Lab", "devices": []}])
    monkeypatch.setenv("NC_AGENT_ENDPOINT", str(a.endpoint))
    monkeypatch.setattr(cli, "POLL_SECONDS", 0.05)
    yield a
    a.close()


def test_run_serve_prints_an_address_that_reaches_the_service_and_stop_keeps_its_files(agent, tmp_path, capsys):
    script = tmp_path / "app.py"
    script.write_text(SERVER, encoding="utf-8")
    port = free_port()
    assert cli.main(["run", str(script), "--serve", str(port), "--", str(port)]) == 0
    url = capsys.readouterr().out.strip().splitlines()[-1]
    assert url.startswith("http://127.0.0.1:") and not url.endswith(f":{port}/"), "a local port of its own"
    assert get(url + "x") == "hello from /x"
    _, spec = agent.specs[-1]
    assert spec["service"] == {"port": port, "share": "me"}

    job_id = next(iter(agent.services))
    out = tmp_path / "saved"
    assert cli.main(["stop", job_id[:8], "-o", str(out)]) == 0
    assert "Stopping" in capsys.readouterr().out
    assert (out / "notes.txt").read_text() == "kept"
    assert agent.jobs[job_id]["state"] == "SUCCEEDED"


def test_serve_needs_an_unprivileged_port(agent, tmp_path, capsys):
    script = tmp_path / "app.py"
    script.write_text(SERVER, encoding="utf-8")
    assert cli.main(["run", str(script), "--serve", "80"]) == 2
    assert "1024 to 65535" in capsys.readouterr().err
    assert not agent.specs


def test_open_gives_the_same_forward_and_refuses_jobs_that_serve_nothing(agent, tmp_path, capsys):
    script = tmp_path / "app.py"
    script.write_text(SERVER, encoding="utf-8")
    port = free_port()
    assert cli.main(["run", str(script), "--serve", str(port), "--detach", "--", str(port)]) == 0
    job_id = capsys.readouterr().out.strip()
    assert cli.main(["open", job_id[:8], "--no-browser"]) == 0
    first = capsys.readouterr().out.strip()
    assert cli.main(["open", job_id[:8], "--no-browser"]) == 0
    assert capsys.readouterr().out.strip() == first
    assert get(first) == "hello from /"

    plain = tmp_path / "plain.py"
    plain.write_text("print(1)", encoding="utf-8")
    assert cli.main(["run", str(plain), "--detach"]) == 0
    other = capsys.readouterr().out.strip()
    assert cli.main(["open", other[:8], "--no-browser"]) == 2
    assert "only services" in capsys.readouterr().err


def test_notebook_starts_jupyterlab_for_you_only_with_a_token(agent, monkeypatch, capsys):
    port = free_port()
    monkeypatch.setattr(cli, "NOTEBOOK_PORT", port)
    monkeypatch.setattr(cli, "_script", lambda name: SERVER if name == "_serve_notebook.py" else pytest.fail(name))
    assert cli.main(["notebook", "--packages", "pandas, matplotlib", "--no-browser"]) == 0
    url = capsys.readouterr().out.strip()
    _, spec = agent.specs[-1]
    token = spec["env"]["NC_NOTEBOOK_TOKEN"]
    assert len(token) == 48
    assert url.endswith(f"/lab?token={token}")
    assert spec["service"] == {"port": port, "share": "me"}
    assert spec["collect_outputs"] is True
    assert spec["packages"]["manifest"].split() == [cli.NOTEBOOK_PACKAGES, "pandas", "matplotlib"]
    assert spec["image"] == cli.CPU_IMAGE
    assert get(url).startswith("hello from /lab?token=")


def test_the_launchers_are_shipped_with_the_package():
    for name in ("_serve_notebook.py", "_serve_model.py", "_fetch_model.py"):
        source = cli._script(name)
        compile(source, name, "exec")
        assert len(source.encode()) < 64 * 1024, "sent with the job as its main.py"


def test_the_model_server_checks_generation_settings():
    from ncompute import _serve_model as sm

    class Tok:
        pad_token_id, eos_token_id = None, 2

    m = object.__new__(sm.Model)
    m.tok, m.context = Tok(), 100
    ids = list(range(10))
    assert m.params(ids, {})["limit"] == 90, "the default is cut to the room the context leaves"
    assert m.params(ids, {"max_tokens": 5, "temperature": 0})["kwargs"]["do_sample"] is False
    assert m.params(ids, {"max_completion_tokens": 3, "max_tokens": 50})["limit"] == 3
    for bad in ({"max_tokens": 0}, {"max_tokens": -1}, {"max_tokens": 1.5}, {"max_tokens": True},
                {"temperature": 3}, {"temperature": True}, {"top_p": 0}, {"seed": -1}, {"seed": "1"},
                {"seed": False}):
        with pytest.raises(sm.BadRequest):
            m.params(ids, bad)
    with pytest.raises(sm.BadRequest):
        m.params(list(range(100)), {})


def test_model_downloads_stay_in_the_model_folder_and_keep_the_token_on_the_hub(monkeypatch):
    from ncompute import _fetch_model as fm

    for good in ("config.json", "tokenizer/vocab.json", "model-00001-of-00002.safetensors"):
        assert fm.safe_name(good), good
    for bad in ("/etc/passwd", "../x", "a/../b", ".git/config", "sub/.hidden", "a//b", "a\\b", "", "a\0b", 7):
        assert not fm.safe_name(bad), bad

    monkeypatch.setenv("HF_TOKEN", "hf_secret")
    seen = {}
    monkeypatch.setattr(fm.urllib.request, "urlopen", lambda req, timeout: seen.setdefault("req", req))
    fm.get("https://huggingface.co/x/y/resolve/main/config.json")
    req = seen["req"]
    assert req.unredirected_hdrs.get("Authorization") == "Bearer hf_secret"
    assert "Authorization" not in req.headers, "a redirect would carry it to another host"


def test_model_downloads_wait_for_the_network_but_not_for_a_missing_model(monkeypatch):
    from ncompute import _fetch_model as fm

    monkeypatch.setattr(fm.time, "sleep", lambda s: None)
    answers = [urllib.error.URLError("Tunnel connection failed: 403 Forbidden"), OSError("timed out"),
               io.BytesIO(b'{"sha": "abc", "siblings": []}')]

    def urlopen(req, timeout):
        a = answers.pop(0)
        if isinstance(a, Exception):
            raise a
        return a

    monkeypatch.setattr(fm.urllib.request, "urlopen", urlopen)
    assert fm.model_info("https://huggingface.co/api/models/x/y") == {"sha": "abc", "siblings": []}
    assert answers == []

    calls = []

    def missing(req, timeout):
        calls.append(req)
        raise urllib.error.HTTPError(req.full_url, 404, "Not Found", None, None)

    monkeypatch.setattr(fm.urllib.request, "urlopen", missing)
    with pytest.raises(SystemExit, match="404"):
        fm.model_info("https://huggingface.co/api/models/x/missing")
    assert len(calls) == 1, "a missing model is not asked for again"

    monkeypatch.setattr(fm.urllib.request, "urlopen", lambda req, timeout: (_ for _ in ()).throw(OSError("down")))
    with pytest.raises(SystemExit, match="could not reach"):
        fm.model_info("https://huggingface.co/api/models/x/y", attempts=3)


FETCH = """
import os, sys
d = "/nc/out/objects/model".replace("/nc/out", os.environ["NC_OUT_DIR"])
os.makedirs(d)
open(os.path.join(d, "config.json"), "w").write('{"model": "%s"}' % sys.argv[1])
"""

MODEL = """
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
config = json.load(open(os.path.join(args["--model"], "config.json")))
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        body = json.dumps({"data": [{"id": args["--name"]}], "config": config}).encode()
        self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers()
        self.wfile.write(body)
HTTPServer(("127.0.0.1", int(args["--port"])), H).serve_forever()
"""


def test_model_downloads_once_for_the_group_then_serves_an_openai_api(agent, monkeypatch, capsys):
    port = free_port()
    monkeypatch.setattr(cli, "MODEL_PORT", port)
    monkeypatch.setattr(cli, "_script", lambda name: {"_fetch_model.py": FETCH, "_serve_model.py": MODEL}[name])
    assert cli.main(["model", "acme/tiny-chat", "--port", "0"]) == 0
    out = capsys.readouterr().out
    assert "acme/tiny-chat is ready." in out
    api = out.split("OpenAI-compatible API: ")[1].split()[0]
    assert api.endswith("/v1")
    models = json.loads(get(api + "/models"))
    assert models["data"] == [{"id": "acme/tiny-chat"}]
    assert models["config"] == {"model": "acme/tiny-chat"}, "the downloaded files are its input"

    kind, body = agent.requests[-1]
    assert kind == "pipelines"
    download, serve = (st["spec"] for st in body["steps"])
    assert download["network"] is True and "service" not in download
    assert download["command"] == ["/nc/in/main.py", "acme/tiny-chat"]
    assert serve["service"] == {"port": port, "share": "group"}
    assert serve["packages"]["manifest"].strip() == cli.MODEL_PACKAGES
    assert serve["image"] == cli.PYTORCH_CPU_IMAGE
    assert body["steps"][1]["objects"] == [{"step": "download", "name": "model"}]

    # The second time, the group's copy is used: nothing is downloaded.
    requests = len(agent.requests)
    assert cli.main(["model", "acme/tiny-chat", "--port", "0", "--detach"]) == 0
    capsys.readouterr()
    assert len(agent.requests) == requests + 1
    kind, spec = agent.requests[-1]
    assert kind == "jobs"
    first_download = next(j for j in agent.jobs.values() if j["name"] == "Model download: acme/tiny-chat")
    assert spec["objects"] == [{"scope": first_download["id"], "name": "model"}]


def test_model_names_are_checked(agent, capsys):
    assert cli.main(["model", "../etc"]) == 2
    assert "not a Hugging Face model name" in capsys.readouterr().err


def test_agent_methods_speak_the_service_api(agent, tmp_path):
    script = tmp_path / "app.py"
    script.write_text(SERVER, encoding="utf-8")
    port = free_port()
    assert cli.main(["run", str(script), "--serve", str(port), "--detach", "--", str(port)]) == 0
    job_id = next(iter(agent.services))
    a = Agent(agent.endpoint)
    fwd = a.open_service(job_id)
    st = a.service(job_id)
    assert st["forward"]["port"] == fwd["port"]
    a.stop(job_id)
    assert agent.stopped == [job_id]


if sys.platform == "win32":
    # Windows keeps a closed listening port briefly: nothing to work around in the tests.
    pass
