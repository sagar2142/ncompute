"""A stand-in for the Ncompute app's local agent API that runs each submitted job for real.

A job runs at once in a subprocess, the way a worker's sandbox would: inline files and project
files are written under the job's ``in`` folder, the command is resolved like the agent and the
in-sandbox supervisor do, and ``/nc/in`` / ``/nc/out`` in arguments point at the job's folders.
Later reads of the job then walk through `steps` (e.g. waiting, then running) before showing
how it ended, so callers that watch a job see it change.
"""

import base64
import json
import os
import shutil
import subprocess
import sys
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

import ncompute

TOKEN = "t0ken"
SDK = os.path.dirname(os.path.dirname(os.path.abspath(ncompute.__file__)))


class FakeAgent:
    def __init__(self, tmp_path, groups, steps=()):
        self.tmp = tmp_path
        tmp_path.mkdir(parents=True, exist_ok=True)
        self.groups = groups
        self.steps = list(steps)
        self.specs = []
        self.requests = []
        self.jobs = {}
        self.reads = {}
        self.outputs = {}
        self.cancelled = []
        self.history = {}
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

            def authorized(self):
                agent.auth.append(self.headers.get("Authorization"))
                if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                    self.reply(401, {"code": "UNAUTHORIZED", "message": "missing or invalid token"})
                    return False
                return True

            def do_GET(self):
                if not self.authorized():
                    return
                url = urlparse(self.path)
                parts = url.path.strip("/").split("/")
                if url.path == "/v1/status":
                    return self.reply(200, {"agent_version": "0.5.0", "device_name": "LAPTOP",
                                            "control_plane": {"signed_in_as": "me@example.com", "connected": True}})
                if url.path == "/v1/rooms":
                    return self.reply(200, agent.groups)
                if parts[:2] == ["v1", "rooms"] and parts[3:] == ["job-history"]:
                    return self.reply(200, agent.history.get(parts[2], []))
                if parts[:2] == ["v1", "jobs"] and parts[2] in agent.jobs:
                    job_id = parts[2]
                    if len(parts) == 3:
                        return self.reply(200, agent.view(job_id))
                    files = agent.outputs.get(job_id, {})
                    if parts[3:] == ["files"]:
                        return self.reply(200, {"project": [], "inline": [], "output_warning": None,
                                                "outputs": [{"path": p, "bytes": len(d)} for p, d in files.items()]})
                    if parts[3:5] == ["files", "output"]:
                        path, data = list(files.items())[int(parts[5])]
                        return self.reply(200, {"path": path, "data": base64.b64encode(data).decode()})
                self.reply(404, {"code": "NOT_FOUND", "message": "no"})

            def do_POST(self):
                if not self.authorized():
                    return
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                parts = self.path.strip("/").split("/")
                if parts[:2] == ["v1", "rooms"] and parts[3:] in (["jobs"], ["workspace-jobs"]):
                    agent.requests.append((parts[3], body))
                    spec = body["spec"] if parts[3] == "workspace-jobs" else body
                    agent.specs.append((parts[2], spec))
                    return self.reply(200, agent.run(parts[2], spec, body.get("files", {})))
                if parts[:2] == ["v1", "jobs"] and parts[3:] == ["cancel"]:
                    agent.cancelled.append(parts[2])
                    agent.jobs[parts[2]]["state"] = "CANCELLED"
                    return self.reply(200, {})
                self.reply(404, {"code": "NOT_FOUND", "message": "no"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.endpoint = tmp_path / "agent.json"
        self.endpoint.write_text(json.dumps({"port": self.server.server_address[1], "token": TOKEN, "pid": 1}))

    def view(self, job_id):
        """The job as the n-th read sees it: the next of `steps`, then the finished job."""
        n = self.reads[job_id] = self.reads.get(job_id, 0) + 1
        job = self.jobs[job_id]
        if n <= len(self.steps) and job["state"] != "CANCELLED":
            step = self.steps[n - 1]
            lines = job["log_tail"][: step.get("lines", 0)]
            return {**job, "state": step["state"], "waiting_reason": step.get("waiting_reason"),
                    "lease_holder_name": step.get("on"), "log_tail": lines, "result": None, "error": None}
        return job

    def run(self, group_id, spec, files):
        job_id = str(uuid.uuid4())
        work = self.tmp / job_id[:8]
        (work / "in").mkdir(parents=True)
        (work / "out").mkdir()
        for name, data in files.items():
            target = work / "in" / "project" / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(base64.b64decode(data))
        for name, text in spec["inline_files"].items():
            (work / "in" / name).write_text(text, encoding="utf-8")
        args = list(spec["command"])
        entry = (spec.get("project") or {}).get("entry")
        if entry:
            args.insert(0, f"/nc/in/project/{entry}")
        elif not args:
            args = ["/nc/in/main.py"]
        args = [a.replace("/nc/in", str(work / "in")).replace("/nc/out", str(work / "out")) for a in args]
        if args[0].endswith(".py"):
            args = [sys.executable, "-u", *args]
        elif args[0].endswith((".js", ".mjs", ".cjs")):
            args = [shutil.which("node") or "node", *args]
        elif args[0] == "bash":
            args[0] = shutil.which("bash") or "bash"
        # The worker images have the SDK installed; the agent adds a project's folder to the path.
        path = [str(work / "in" / "project")] if spec.get("project") else []
        env = {**os.environ, **spec.get("env", {}), "NC_IN_DIR": str(work / "in"), "NC_OUT_DIR": str(work / "out"),
               "PYTHONIOENCODING": "utf-8", "PYTHONPATH": os.pathsep.join([*path, SDK])}
        p = subprocess.run(args, env=env, cwd=work / "out", capture_output=True, text=True, encoding="utf-8",
                           timeout=60)
        result_file = work / "out" / "result.json"
        ok = p.returncode == 0
        lines = p.stdout.splitlines() + [f"[stderr] {line}" for line in p.stderr.splitlines()]
        self.jobs[job_id] = {
            "id": job_id,
            "name": spec["name"],
            "state": "SUCCEEDED" if ok else "FAILED",
            "lease_holder_name": None,  # a finished job holds no lease
            "executions": [{"device_name": "DESK", "state": "SUCCEEDED" if ok else "FAILED"}],
            "waiting_reason": None,
            "result": json.loads(result_file.read_text(encoding="utf-8")) if ok and result_file.exists() else None,
            "error": None if ok else f"exit code {p.returncode}",
            "log_tail": [line for line in lines if not line.startswith("##NC ")][-200:],
            "attempts": 1,
            "max_retries": spec["max_retries"],
            "created_at": "2026-12-07T10:00:00Z",
        }
        if spec.get("collect_outputs"):
            self.outputs[job_id] = {
                p.relative_to(work / "out").as_posix(): p.read_bytes()
                for p in sorted((work / "out").rglob("*")) if p.is_file()
            }
        self.history.setdefault(group_id, []).insert(0, {
            "id": job_id, "name": spec["name"], "state": self.jobs[job_id]["state"],
            "created_at": "2026-12-07T10:00:00Z", "device_name": "DESK",
        })
        return {"id": job_id, "state": "PENDING"}

    def close(self):
        self.server.shutdown()
