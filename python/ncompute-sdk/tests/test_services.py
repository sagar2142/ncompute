"""Service jobs from the command line: run --serve, open, stop, notebook and model.

The fake agent runs a service as a real process on this computer's loopback and forwards a
local port to it, so these tests talk HTTP through the forward like a user would.
"""

import errno
import hashlib
import http.client
import io
import json
import os
import socket
import sys
import threading
import time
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


def test_the_notebook_replaces_a_home_it_cannot_write(tmp_path, monkeypatch):
    # In the sandbox HOME is /nonexistent (the image's /etc/passwd) on a read-only root:
    # creating it fails, which crashed every notebook start.
    from ncompute import _serve_notebook as nb

    blocker = tmp_path / "a-file"
    blocker.write_text("not a directory")
    kept = tmp_path / "chosen-runtime"
    monkeypatch.setenv("HOME", str(blocker / "nonexistent"))
    monkeypatch.setenv("JUPYTER_RUNTIME_DIR", str(kept))
    monkeypatch.delenv("IPYTHONDIR", raising=False)
    dirs = {
        "HOME": str(tmp_path / "home"),
        "JUPYTER_RUNTIME_DIR": str(tmp_path / "runtime"),
        "IPYTHONDIR": str(tmp_path / "ipython"),
    }
    nb.prepare_dirs(dirs)
    assert os.environ["HOME"] == dirs["HOME"] and os.path.isdir(dirs["HOME"])
    assert os.environ["JUPYTER_RUNTIME_DIR"] == str(kept) and kept.is_dir()
    assert os.environ["IPYTHONDIR"] == dirs["IPYTHONDIR"] and os.path.isdir(dirs["IPYTHONDIR"])


def test_the_notebook_finds_jupyter_files_of_a_target_install(tmp_path, monkeypatch):
    # pip --target puts the files that switch server extensions on (terminals) under
    # etc/jupyter; without JUPYTER_CONFIG_PATH the terminal API answered 404.
    from ncompute import _serve_notebook as nb

    (tmp_path / "share" / "jupyter" / "lab").mkdir(parents=True)
    (tmp_path / "etc" / "jupyter" / "jupyter_server_config.d").mkdir(parents=True)
    monkeypatch.setenv("JUPYTER_CONFIG_PATH", "/already/there")
    monkeypatch.delenv("JUPYTER_PATH", raising=False)
    monkeypatch.delenv("JUPYTERLAB_DIR", raising=False)
    nb.use_env_paths(str(tmp_path))
    assert os.environ["JUPYTER_CONFIG_PATH"] == str(tmp_path / "etc" / "jupyter") + os.pathsep + "/already/there"
    assert os.environ["JUPYTER_PATH"] == str(tmp_path / "share" / "jupyter")
    assert os.environ["JUPYTERLAB_DIR"] == str(tmp_path / "share" / "jupyter" / "lab")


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


def test_the_model_server_gives_a_chat_to_the_model_as_numbers():
    """Newer tokenizers answer with a mapping (not a dict) unless told otherwise."""
    from collections import UserDict

    from ncompute import _serve_model as sm

    class Tok:
        chat_template = "yes"

        def apply_chat_template(self, messages, add_generation_prompt, tokenize, return_dict=True):
            assert add_generation_prompt and tokenize
            self.read = messages
            return UserDict(input_ids=[1, 2], attention_mask=[1, 1]) if return_dict else [1, 2]

    m = object.__new__(sm.Model)
    m.tok = Tok()
    assert m.encode_chat([{"role": "developer", "content": [{"type": "text", "text": "Be kind."}]}]) == [1, 2]
    assert m.tok.read == [{"role": "system", "content": "Be kind."}]


class SlowModel:
    """Stands in for torch and transformers: says "w0 w1 ..." until it is stopped."""

    def __init__(self, monkeypatch):
        import contextlib
        import queue
        import types

        from ncompute import _serve_model as sm

        class Streamer:
            def __init__(self, tok, **_):
                self.q = queue.Queue()

            def put(self, text):
                self.q.put(text)

            def end(self):
                self.q.put(None)

            def __iter__(self):
                return iter(self.q.get, None)

        fake = types.SimpleNamespace(StoppingCriteria=object, StoppingCriteriaList=list, TextIteratorStreamer=Streamer)
        monkeypatch.setitem(sys.modules, "transformers", fake)
        self.made = []

        def generate(input_ids, streamer, stopping_criteria, max_new_tokens, **_):
            words = 0
            while words < max_new_tokens and not stopping_criteria[0](None, None):
                streamer.put(f"w{words} ")
                words += 1
                time.sleep(0.01)
            self.made.append(words)
            streamer.end()
            return types.SimpleNamespace(shape=(1, input_ids.shape[1] + words))

        m = object.__new__(sm.Model)
        m.torch = types.SimpleNamespace(
            inference_mode=contextlib.nullcontext, manual_seed=lambda _: None, ones_like=lambda x: x,
            tensor=lambda ids, device: types.SimpleNamespace(shape=(1, len(ids[0]))))
        m.tok = Tokenizer()
        m.model = types.SimpleNamespace(generate=generate)
        m.name, m.device, m.context, m.served, m.turns = "acme/slow", "cpu", 10_000, 0, sm.Turns()
        self.server = sm.ThreadingHTTPServer(("127.0.0.1", 0), sm.handler(m))
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def ask(self, tokens):
        """A streamed chat request on its own connection: the socket, and its lines."""
        body = json.dumps({"messages": [{"role": "user", "content": "hi"}], "stream": True, "max_tokens": tokens,
                           "stream_options": {"include_usage": True}}).encode()
        s = socket.create_connection(self.server.server_address, timeout=20)
        s.sendall(b"POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Length: %d\r\n\r\n" % len(body) + body)
        return s, s.makefile("r", encoding="utf-8")


class Tokenizer:
    pad_token_id, eos_token_id, chat_template = 0, 0, None

    def __call__(self, text, **_):
        return {"input_ids": [1, 2, 3]}


def until(lines, text):
    seen = []
    for line in lines:
        seen.append(line.strip())
        if text in line:
            return seen
    raise AssertionError(f"{text!r} did not come: {seen[-5:]}")


def test_websites_cannot_use_the_model(monkeypatch):
    m = SlowModel(monkeypatch)
    port = m.server.server_address[1]

    def ask(method="POST", **headers):
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
        body = json.dumps({"messages": [{"role": "user", "content": "hi"}], "max_tokens": 1})
        c.request(method, "/v1/chat/completions" if method == "POST" else "/v1/models",
                  body if method == "POST" else None, headers)
        r = c.getresponse()
        r.read()
        c.close()
        return r.status

    for host in (f"127.0.0.1:{port}", f"localhost:{port}", "localhost", "nb.localhost:1", f"[::1]:{port}",
                 "host.docker.internal:8000"):
        assert ask(Host=host) == 200, host
    for origin in ("http://localhost:3000", "http://127.0.0.1:5173", "app://notes", "vscode-webview://x"):
        assert ask(Origin=origin) == 200, origin
    made = len(m.made)
    for host in ("evil.example", f"evil.example:{port}", "127.0.0.1.evil.example", "localhost.evil.example", "[x"):
        assert ask(Host=host) == 403, host
        assert ask("GET", Host=host) == 403, host
    for origin in ("https://evil.example", "http://localhost.evil.example:80", "null", "http://[x"):
        assert ask(Origin=origin) == 403, origin
    assert len(m.made) == made, "refused before anything was generated"


def test_the_model_server_answers_in_turn_and_tells_who_waits(monkeypatch):
    m = SlowModel(monkeypatch)
    _, first = m.ask(60)
    until(first, "w0")
    _, second = m.ask(2)
    until(second, ": waiting 1")
    _, third = m.ask(3)
    until(third, ": waiting 2")
    rest = until(first, "[DONE]")
    assert any('"completion_tokens": 60' in line for line in rest)
    assert not any(line.startswith(": ") for line in rest), "nobody was ahead of the first"
    until(second, "[DONE]")
    until(third, ": waiting 1")  # moved up at once, when the first was done
    until(third, "[DONE]")
    assert m.made == [60, 2, 3], "in the order they came"


def test_a_client_that_goes_away_gives_its_turn_to_the_next(monkeypatch):
    m = SlowModel(monkeypatch)
    # Like the agent's relay when Stop is pressed: the sending side closes, writes still succeed.
    first, lines = m.ask(5000)
    until(lines, "w0")
    waits, waiting = m.ask(5000)
    until(waiting, ": waiting 1")
    waits.shutdown(socket.SHUT_WR)
    _, last = m.ask(2)
    until(last, ": waiting 2")
    first.shutdown(socket.SHUT_WR)
    until(last, "[DONE]")
    assert len(m.made) == 2 and m.made[0] < 2000 and m.made[1] == 2, "the second never started"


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


def test_model_downloads_report_progress_inside_a_large_file(monkeypatch, tmp_path):
    from ncompute import _fetch_model as fm

    MiB = 2**20
    files = {"config.json": b"{}", "model.safetensors": b"w" * (8 * MiB)}
    info = {"sha": "abc", "siblings": [{"rfilename": n, "size": len(b)} for n, b in files.items()]}

    class Answer(io.BytesIO):
        status = 200

    monkeypatch.setattr(fm, "OUT", str(tmp_path))
    monkeypatch.setattr(fm, "model_info", lambda url: info)
    monkeypatch.setattr(fm, "get", lambda url, timeout=60, start=0: Answer(files[url.rsplit("/", 1)[1]]))
    clock = iter(range(0, 10_000))  # one second passes between looks at the clock
    monkeypatch.setattr(fm.time, "monotonic", lambda: next(clock))
    said = []
    monkeypatch.setattr(fm.ncompute, "progress", lambda f, step=None, message=None: said.append((round(f, 2), message)))
    monkeypatch.setattr(fm.ncompute, "result", lambda v: None)
    assert fm.main(["x/y"]) == 0
    inside = [f for f, m in said if m.startswith("model.safetensors") and f < 1]
    assert len(inside) >= 3 and inside == sorted(inside), said
    assert said[-1] == (1.0, "model.safetensors (8 of 8 MiB)")
    assert (tmp_path / "model.safetensors").stat().st_size == 8 * MiB


def test_a_models_own_programs_are_not_downloaded(monkeypatch, tmp_path):
    from ncompute import _fetch_model as fm

    names = ["config.json", "modeling_evil.py", "sub/x.PY", "run.sh", "lib.so", "weights.bin", "m.safetensors", "py.txt"]
    info = {"sha": "abc", "siblings": [{"rfilename": n, "size": 2} for n in names]}

    class Answer(io.BytesIO):
        status = 200

    monkeypatch.setattr(fm, "OUT", str(tmp_path))
    monkeypatch.setattr(fm, "model_info", lambda url: info)
    monkeypatch.setattr(fm, "get", lambda url, timeout=60, start=0: Answer(b"{}"))
    monkeypatch.setattr(fm.ncompute, "progress", lambda *a, **k: None)
    monkeypatch.setattr(fm.ncompute, "result", lambda v: None)
    assert fm.main(["x/y"]) == 0
    assert sorted(p.name for p in tmp_path.rglob("*")) == ["config.json", "m.safetensors", "ncompute-model.json", "py.txt"]


class Hub:
    """Answers downloads of one file: each entry is an error to raise, or how many bytes to send
    (from where the download asks to continue) before the connection ends."""

    def __init__(self, monkeypatch, body: bytes, answers):
        from ncompute import _fetch_model as fm

        self.body, self.answers, self.starts, self.waits = body, iter(answers), [], []
        monkeypatch.setattr(fm, "get", self.get)
        monkeypatch.setattr(fm.time, "sleep", self.waits.append)

    def get(self, url, timeout=60, start=0):
        self.starts.append(start)
        a = next(self.answers)
        if isinstance(a, Exception):
            raise a
        r = io.BytesIO(self.body[start:start + a])
        r.status = 206 if start else 200
        return r


def http_error(code: int) -> urllib.error.HTTPError:
    return urllib.error.HTTPError("https://huggingface.co/f", code, "Bad Gateway", None, None)


def test_a_download_waits_out_a_server_that_is_out_of_order(monkeypatch, tmp_path):
    from ncompute import _fetch_model as fm

    body = os.urandom(1000)
    sha = hashlib.sha256(body).hexdigest()
    dest = str(tmp_path / "model.safetensors")
    # 2026-12-16: 99% was here, then the hub answered 502 for five minutes.
    hub = Hub(monkeypatch, body, [990, *[http_error(502)] * 10, http.client.IncompleteRead(b""), 10])
    assert fm.fetch("https://huggingface.co/f", dest, 1000, sha) == 1000
    assert open(dest, "rb").read() == body
    assert hub.starts == [0] + [990] * 12, "continued, not started over"
    assert 300 < sum(hub.waits) and max(hub.waits) <= 60

    # Losing the connection again and again is fine as long as something arrives each time.
    hub = Hub(monkeypatch, body, [40] * 25)
    assert fm.fetch("https://huggingface.co/f", dest, 1000, sha) == 1000

    # It does end, with the reason.
    hub = Hub(monkeypatch, body, [http_error(502)] * 100)
    with pytest.raises(SystemExit, match="502"):
        fm.fetch("https://huggingface.co/f", dest, 1000, sha)
    assert len(hub.starts) == fm.TRIES and 500 < sum(hub.waits) < 900


def test_a_download_that_cannot_work_ends_at_once(monkeypatch, tmp_path):
    from ncompute import _fetch_model as fm

    body = os.urandom(1000)
    dest = str(tmp_path / "model.safetensors")
    for error in (http_error(404), http_error(403), OSError(errno.ENOSPC, "No space left on device")):
        hub = Hub(monkeypatch, body, [100, error])
        with pytest.raises(SystemExit, match="could not download"):
            fm.fetch("https://huggingface.co/f", dest, 1000, None)
        assert hub.starts == [0, 100]
        os.remove(dest + ".part")

    # Wrong content, or more than announced, is fetched anew but not for ever.
    for size, sha in ((1000, "0" * 64), (900, None)):
        hub = Hub(monkeypatch, body, [1000] * 100)
        with pytest.raises(SystemExit, match="checksum mismatch|got 1000 bytes"):
            fm.fetch("https://huggingface.co/f", dest, size, sha)
        assert hub.starts == [0, 0, 0]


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


def test_a_model_gets_the_memory_it_needs():
    gib = 1024**3
    assert cli.model_needs("Qwen/Qwen2.5-0.5B-Instruct", False) == (7 * gib // 2, None)
    memory, vram = cli.model_needs("Qwen/Qwen2.5-1.5B-Instruct", True)
    assert memory < 6 * gib and 3.1e9 < vram < 4 * gib, "the card must hold all of its files"
    assert cli.model_needs("Qwen/Qwen2.5-1.5B-Instruct", False)[0] > 7 * gib
    assert cli.model_needs("acme/unnamed", False, 3_000_000_000) == cli.model_needs("acme/x-1.5B", False)
    assert cli.model_needs("acme/unnamed", False) == cli.model_needs("acme/x-600M", False)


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
    assert serve["resources"]["memory_bytes"] == cli.model_needs("acme/tiny-chat", False)[0]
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

    # Memory and graphics memory as asked; `--gpu` alone takes what the model needs.
    assert cli.main(["model", "acme/chat-1.5B", "--detach", "--gpu"]) == 0
    serve = agent.requests[-1][1]["steps"][1]["spec"]
    assert serve["image"] == cli.GPU_IMAGE
    assert serve["resources"]["gpu"]["vram_bytes"] == cli.model_needs("acme/chat-1.5B", True)[1]
    assert cli.main(["model", "acme/chat-1.5B", "--download", "--detach", "--gpu", "6 GiB", "--memory", "3 GiB"]) == 0
    resources = agent.requests[-1][1]["steps"][1]["spec"]["resources"]
    assert (resources["gpu"]["vram_bytes"], resources["memory_bytes"]) == (6 * 1024**3, 3 * 1024**3)
    capsys.readouterr()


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
