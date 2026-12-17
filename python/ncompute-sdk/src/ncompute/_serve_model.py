"""An OpenAI-compatible server for a Hugging Face chat model (`ncompute model`).

Runs as a service job: loads the model from ``/nc/in/objects/model`` (fetched by
``_fetch_model.py``), then listens on 127.0.0.1. Members reach it through their own
computer's Ncompute app, which forwards a local port to it, so tools that speak the OpenAI
API work with ``base_url=http://127.0.0.1:<port>/v1``.

Endpoints: ``GET /v1/models``, ``POST /v1/chat/completions`` and ``POST /v1/completions``
(both with ``stream``), ``GET /health``. One request generates at a time; others wait their
turn, in the order they came. A streamed request that waits is told its place with comment
lines (``: waiting 2``, ignored by every client that does not look for them), and a client
that goes away, while waiting or while its answer is generated, gives its turn to the next.
Needs ``torch`` (the PyTorch environments) and ``transformers`` (installed as packages).

With ``--adapter`` it answers as a taught model: the model and what ``_finetune_model.py`` added
to it (``_lora.py`` comes along with this file then).

    python _serve_model.py --model DIR --name OWNER/MODEL --port 8000 [--threads N] [--adapter DIR [--bits 4]]
"""

from __future__ import annotations

import argparse
import json
import os
import re
import select
import signal
import socket
import sys
import threading
import time
import urllib.parse
import uuid
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MAX_BODY = 4 * 1024 * 1024
DEFAULT_MAX_TOKENS = 512


def _text(content) -> str:
    """OpenAI message content: a string, or a list of parts of which text is used."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "".join(p.get("text", "") for p in content if isinstance(p, dict) and p.get("type") == "text")
    return ""


def _stops(value) -> list[str]:
    if isinstance(value, str):
        return [value] if value else []
    if isinstance(value, list):
        return [s for s in value if isinstance(s, str) and s][:4]
    return []


def _number(value, kind=(int, float)) -> bool:
    """A JSON number of that kind (true and false are not numbers)."""
    return isinstance(value, kind) and not isinstance(value, bool)


class BadRequest(Exception):
    pass


def _local(host) -> bool:
    """Whether a name is this computer's own. Containers on it call it host.docker.internal."""
    host = (host or "").lower().rstrip(".")
    return (host in ("localhost", "::1", "host.docker.internal") or host.endswith(".localhost")
            or re.fullmatch(r"127(\.\d{1,3}){3}", host) is not None)


def from_a_website(host, origin) -> bool:
    """A website open in the browser can send requests to 127.0.0.1 too, and would get answers
    by giving its own name that address. Its name shows in `Host` or `Origin`; programs
    and pages served by this computer have neither."""
    try:
        if host and not _local(urllib.parse.urlsplit(f"//{host}").hostname):
            return True
        if not origin:
            return False
        page = urllib.parse.urlsplit(origin)
        return origin == "null" or (page.scheme in ("http", "https") and not _local(page.hostname))
    except ValueError:
        return True


class Turns:
    """One at a time, in the order they came."""

    def __init__(self):
        self._cond = threading.Condition()
        self._line: list[object] = []

    @contextmanager
    def turn(self, waiting=None, every: float = 2.0):
        """Wait for this turn and hold it. `waiting(n)` is called with the number of requests
        ahead, at once and then every few seconds; what it raises ends the wait."""
        me = object()
        with self._cond:
            self._line.append(me)
        try:
            while True:
                with self._cond:
                    ahead = self._line.index(me)
                if ahead == 0:
                    break
                if waiting is not None:
                    waiting(ahead)
                with self._cond:
                    self._cond.wait_for(lambda: self._line.index(me) != ahead, timeout=every)
            yield
        finally:
            with self._cond:
                self._line.remove(me)
                self._cond.notify_all()


class Model:
    def __init__(self, path: str, name: str, threads: int, adapter: str | None = None, bits: int = 16):
        os.environ["HF_HUB_OFFLINE"] = "1"  # the model is here; nothing is asked or told outside
        import torch
        from transformers import AutoModelForCausalLM, AutoTokenizer

        self.torch = torch
        self.name = name
        if threads > 0:
            torch.set_num_threads(threads)
        self.device = "cuda" if torch.cuda.is_available() else "cpu"
        dtype = torch.float16 if self.device == "cuda" else torch.float32
        t = time.time()
        self.tok = AutoTokenizer.from_pretrained(path)
        if adapter:
            import _lora

            self.model = _lora.load(path, self.device, dtype, bits if self.device == "cuda" else 16)
            print(f"{_lora.apply(self.model, adapter)} layers changed by what it was taught", flush=True)
        else:
            self.model = AutoModelForCausalLM.from_pretrained(path, dtype=dtype).to(self.device).eval()
        self.context = int(getattr(self.model.config, "max_position_embeddings", 0) or 4096)
        self.turns = Turns()
        self.served = 0
        print(f"loaded {name} on {self.device} in {time.time() - t:.1f}s "
              f"(context {self.context} tokens, {torch.get_num_threads()} threads)", flush=True)

    def encode_chat(self, messages) -> list[int]:
        if not isinstance(messages, list) or not messages:
            raise BadRequest("messages must be a non-empty list")
        clean = []
        for m in messages:
            if not isinstance(m, dict) or m.get("role") not in ("system", "user", "assistant", "developer", "tool"):
                raise BadRequest("each message needs a role of system, user or assistant")
            role = "system" if m["role"] == "developer" else m["role"]
            clean.append({"role": role, "content": _text(m.get("content"))})
        if self.tok.chat_template:
            return list(self.tok.apply_chat_template(clean, add_generation_prompt=True, tokenize=True, return_dict=False))
        prompt = "".join(f"{m['role']}: {m['content']}\n" for m in clean) + "assistant: "
        return self.encode_text(prompt)

    def encode_text(self, prompt) -> list[int]:
        if isinstance(prompt, list):
            prompt = "".join(p for p in prompt if isinstance(p, str))
        if not isinstance(prompt, str):
            raise BadRequest("prompt must be a string")
        return self.tok(prompt, add_special_tokens=True)["input_ids"]

    def params(self, ids: list[int], body: dict) -> dict:
        """The generation settings of a request (checked before anything is sent back)."""
        limit = body.get("max_completion_tokens")
        if limit is None:
            limit = body.get("max_tokens")
        if limit is None:
            limit = DEFAULT_MAX_TOKENS
        if not _number(limit, int) or limit < 1:
            raise BadRequest("max_tokens must be a positive integer")
        room = self.context - len(ids)
        if room < 1:
            raise BadRequest(f"the prompt has {len(ids)} tokens; this model reads at most {self.context}")
        limit = min(limit, room, 8192)
        temperature = 1.0 if body.get("temperature") is None else body["temperature"]
        top_p = 1.0 if body.get("top_p") is None else body["top_p"]
        if not _number(temperature) or not 0 <= temperature <= 2:
            raise BadRequest("temperature must be between 0 and 2")
        if not _number(top_p) or not 0 < top_p <= 1:
            raise BadRequest("top_p must be in (0, 1]")
        stops = _stops(body.get("stop"))
        seed = body.get("seed")
        if seed is not None and (not _number(seed, int) or not 0 <= seed < 2**63):
            raise BadRequest("seed must be a non-negative integer")
        kwargs = dict(max_new_tokens=limit, pad_token_id=self.tok.pad_token_id or self.tok.eos_token_id)
        if temperature > 0:
            kwargs.update(do_sample=True, temperature=float(temperature), top_p=float(top_p))
        else:
            kwargs.update(do_sample=False)
        if stops:
            kwargs.update(stop_strings=stops, tokenizer=self.tok)
        return {"kwargs": kwargs, "limit": limit, "stops": stops, "seed": seed}

    def generate(self, ids: list[int], params: dict, waiting=None, gone=lambda: False):
        """Yields text pieces; returns (finish_reason, completion tokens) via StopIteration.
        A client that goes away (`gone`, or a failed write) stops the generation."""
        from transformers import StoppingCriteria, StoppingCriteriaList, TextIteratorStreamer

        torch = self.torch
        kwargs, limit, stops, seed = params["kwargs"], params["limit"], params["stops"], params["seed"]
        streamer = TextIteratorStreamer(self.tok, skip_prompt=True, skip_special_tokens=True)
        cancelled = threading.Event()

        class Cancelled(StoppingCriteria):
            def __call__(self, input_ids, scores, **_):
                return cancelled.is_set()

        out: dict = {}

        def run():
            try:
                with torch.inference_mode():
                    if seed is not None:
                        torch.manual_seed(seed)
                    input_ids = torch.tensor([ids], device=self.device)
                    seq = self.model.generate(input_ids=input_ids, attention_mask=torch.ones_like(input_ids),
                                              streamer=streamer, stopping_criteria=StoppingCriteriaList([Cancelled()]),
                                              **kwargs)
                    out["tokens"] = int(seq.shape[1] - len(ids))
            except Exception as e:  # reported to the client
                out["error"] = e
                streamer.end()

        with self.turns.turn(waiting):
            if gone():
                raise ConnectionResetError("the client went away")
            started = time.time()
            worker = threading.Thread(target=run, daemon=True)
            worker.start()
            text = ""
            try:
                for piece in streamer:
                    text += piece
                    cut = min((text.find(s) for s in stops if s in text), default=-1)
                    if cut >= 0:
                        yield piece[: max(0, len(piece) - (len(text) - cut))]
                        break
                    yield piece
                    if gone():
                        raise ConnectionResetError("the client went away")
            finally:
                cancelled.set()  # a stop string was reached, or the client went away
                worker.join()
                if gone():
                    print(f"a client went away after {len(text)} characters of its answer", flush=True)
            if "error" in out:
                raise out["error"]
            tokens = out.get("tokens", 0)
            seconds = max(time.time() - started, 1e-6)
            self.served += 1
            try:
                import ncompute

                ncompute.metric(tokens_per_second=tokens / seconds, completion_tokens=tokens,
                                prompt_tokens=len(ids), step=self.served)
            except Exception:
                pass
            print(f"request {self.served}: {len(ids)} prompt + {tokens} completion tokens, "
                  f"{tokens / seconds:.1f} tokens/s", flush=True)
            stopped = any(s in text for s in stops)
            return ("stop" if stopped or tokens < limit else "length"), tokens


def handler(model: Model):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        server_version = "ncompute-model/1"
        # A client that stops sending, or stops reading what is generated, is let go (and its
        # generation stopped) instead of holding the model.
        timeout = 120

        def log_message(self, fmt, *args):  # requests are summarized by generate()
            pass

        def _json(self, status: int, value) -> None:
            data = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _error(self, status: int, message: str, kind: str = "invalid_request_error") -> None:
            self._json(status, {"error": {"message": message, "type": kind, "param": None, "code": None}})

        def _gone(self) -> bool:
            """Whether the client closed its side. A program that forwards the connection (the
            Ncompute agent's relay) passes that on, while writes to it still succeed."""
            try:
                readable, _, _ = select.select([self.connection], [], [], 0)
                return bool(readable) and self.connection.recv(1, socket.MSG_PEEK) == b""
            except (OSError, ValueError):
                return True

        def _refused(self) -> bool:
            if not from_a_website(self.headers.get("Host"), self.headers.get("Origin")):
                return False
            self.close_connection = True  # its body is not read
            self._error(403, "websites may not use this model: call it at http://127.0.0.1 or http://localhost",
                        "permission_error")
            return True

        def do_GET(self):
            if self._refused():
                return
            path = self.path.split("?")[0].rstrip("/")
            if path in ("/health", ""):
                self._json(200, {"status": "ok", "model": model.name})
            elif path == "/v1/models":
                self._json(200, {"object": "list", "data": [
                    {"id": model.name, "object": "model", "created": 0, "owned_by": "ncompute"}]})
            elif path == f"/v1/models/{model.name}":
                self._json(200, {"id": model.name, "object": "model", "created": 0, "owned_by": "ncompute"})
            else:
                self._error(404, f"no route {path}")

        def do_POST(self):
            if self._refused():
                return
            path = self.path.split("?")[0].rstrip("/")
            if path not in ("/v1/chat/completions", "/v1/completions"):
                self._error(404, f"no route {path}")
                return
            try:
                length = int(self.headers.get("Content-Length") or 0)
            except ValueError:
                length = -1
            if not 0 < length <= MAX_BODY:
                self._error(413 if length > MAX_BODY else 400, "send a JSON body of at most 4 MiB")
                return
            try:
                body = json.loads(self.rfile.read(length))
                if not isinstance(body, dict):
                    raise ValueError
            except ValueError:
                self._error(400, "the body is not a JSON object")
                return
            chat = path.endswith("chat/completions")
            self.streaming = False
            try:
                ids = model.encode_chat(body.get("messages")) if chat else model.encode_text(body.get("prompt", ""))
                if body.get("n", 1) != 1:
                    raise BadRequest("n must be 1")
                params = model.params(ids, body)
                if body.get("stream"):
                    self._stream(model.generate(ids, params, self._waiting, self._gone), chat, len(ids), body)
                else:
                    self._whole(model.generate(ids, params, None, self._gone), chat, len(ids))
            except BadRequest as e:
                self._error(400, str(e))
            except (BrokenPipeError, ConnectionResetError, TimeoutError):
                self.close_connection = True  # the client went away; its generation stopped
            except Exception as e:
                print(f"generation failed: {e!r}", file=sys.stderr, flush=True)
                if self.streaming:  # the response has begun: end the stream instead
                    self.close_connection = True
                else:
                    self._error(500, f"generation failed: {e}", "server_error")

        def _waiting(self, ahead: int) -> None:
            """Tell a streamed request that others are answered first."""
            if self._gone():
                raise ConnectionResetError("the client went away")
            self.wfile.write(f": waiting {ahead}\n\n".encode())
            self.wfile.flush()

        def _run(self, gen):
            pieces = []
            try:
                while True:
                    pieces.append(next(gen))
            except StopIteration as stop:
                finish, tokens = stop.value
            return "".join(pieces), finish, tokens

        def _whole(self, gen, chat: bool, prompt_tokens: int) -> None:
            text, finish, tokens = self._run(gen)
            usage = {"prompt_tokens": prompt_tokens, "completion_tokens": tokens,
                     "total_tokens": prompt_tokens + tokens}
            created = int(time.time())
            if chat:
                self._json(200, {"id": f"chatcmpl-{uuid.uuid4().hex}", "object": "chat.completion",
                                 "created": created, "model": model.name, "usage": usage,
                                 "choices": [{"index": 0, "finish_reason": finish, "logprobs": None,
                                              "message": {"role": "assistant", "content": text}}]})
            else:
                self._json(200, {"id": f"cmpl-{uuid.uuid4().hex}", "object": "text_completion",
                                 "created": created, "model": model.name, "usage": usage,
                                 "choices": [{"index": 0, "text": text, "finish_reason": finish, "logprobs": None}]})

        def _stream(self, gen, chat: bool, prompt_tokens: int, body: dict) -> None:
            ident = f"chatcmpl-{uuid.uuid4().hex}" if chat else f"cmpl-{uuid.uuid4().hex}"
            created = int(time.time())
            kind = "chat.completion.chunk" if chat else "text_completion"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            self.streaming = True

            def send(choice: dict, usage=None) -> None:
                chunk = {"id": ident, "object": kind, "created": created, "model": model.name, "choices": [choice]}
                if usage is not None:
                    chunk["usage"] = usage
                self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
                self.wfile.flush()

            if chat:
                send({"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None})
            try:
                while True:
                    piece = next(gen)
                    if piece:
                        send({"index": 0, "delta": {"content": piece}, "finish_reason": None} if chat
                             else {"index": 0, "text": piece, "finish_reason": None})
            except StopIteration as stop:
                finish, tokens = stop.value
            usage = None
            if (body.get("stream_options") or {}).get("include_usage"):
                usage = {"prompt_tokens": prompt_tokens, "completion_tokens": tokens,
                         "total_tokens": prompt_tokens + tokens}
            send({"index": 0, "delta": {}, "finish_reason": finish} if chat
                 else {"index": 0, "text": "", "finish_reason": finish}, usage)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()

    return Handler


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(prog="_serve_model.py")
    p.add_argument("--model", default="/nc/in/objects/model", help="the model's folder")
    p.add_argument("--name", required=True, help="the model's name in the API, like Qwen/Qwen2.5-0.5B-Instruct")
    p.add_argument("--port", type=int, default=8000)
    p.add_argument("--threads", type=int, default=0, help="CPU threads (0: PyTorch's default)")
    p.add_argument("--adapter", help="the folder with what the model was taught")
    p.add_argument("--bits", type=int, choices=(4, 16), default=16,
                   help="with --adapter, on a graphics card: 4 takes about a third of the memory and answers more slowly")
    a = p.parse_args(argv)
    model = Model(a.model, a.name, a.threads, a.adapter, a.bits)
    server = ThreadingHTTPServer(("127.0.0.1", a.port), handler(model))
    server.daemon_threads = True
    # Asked to stop (the service is stopped): finish the request in progress, then exit.
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=server.shutdown, daemon=True).start())
    print(f"serving {a.name} on port {a.port} (OpenAI-compatible API under /v1)", flush=True)
    server.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
