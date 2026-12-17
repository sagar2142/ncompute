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
import socket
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
        self.metrics = {}
        self.taught = {}  # group id -> the models it was taught, as the host lists them
        self.copies = {}  # group id -> its copies of downloaded models
        self.auth = []
        self.services = {}   # job id -> {"process", "port", "work", "spec"}
        self.forwards = {}   # job id -> local port
        self.stopped = []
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
                if parts[:2] == ["v1", "rooms"] and parts[3:] == ["models"]:
                    return self.reply(200, {"servers": [], "copies": agent.copies.get(parts[2], []), "taught": agent.taught.get(parts[2], [])})
                if parts[:2] == ["v1", "jobs"] and parts[2] in agent.jobs:
                    job_id = parts[2]
                    if len(parts) == 3:
                        return self.reply(200, agent.view(job_id))
                    if parts[3:] == ["service"]:
                        return self.reply(200, agent.service_status(job_id))
                    files = agent.outputs.get(job_id, {})
                    if parts[3:] == ["metrics"]:
                        job = agent.jobs[job_id]
                        return self.reply(200, {"runs": [{"job_id": job_id, "name": job["name"], "state": job["state"],
                                                          "partition": None,
                                                          "series": agent.metrics.get(job_id, {})}]})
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
                if parts[:2] == ["v1", "rooms"] and parts[3:] == ["pipelines"]:
                    agent.requests.append(("pipelines", body))
                    return self.reply(200, agent.pipeline(parts[2], body))
                if parts[:2] == ["v1", "jobs"] and parts[3:] == ["service", "open"]:
                    return self.reply(*agent.open_forward(parts[2], body.get("port", 0)))
                if parts[:2] == ["v1", "jobs"] and parts[3:] == ["stop"]:
                    agent.stopped.append(parts[2])
                    return self.reply(200, agent.stop_service(parts[2]))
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

    def pipeline(self, group_id, body):
        """Like the group host: steps in an order where each comes after the ones it names."""
        ids = {st["key"]: str(uuid.uuid4()) for st in body["steps"]}
        pending, done, specs = list(body["steps"]), [], {}
        while pending:
            ready = [st for st in pending
                     if all(k in done for k in st.get("after", []) + [o["step"] for o in st.get("objects", [])])]
            assert ready, "the steps wait for each other in a circle"
            for st in ready:
                spec = json.loads(json.dumps(st["spec"]))
                after = st.get("after", []) + [o["step"] for o in st.get("objects", [])]
                spec["after"] = list(dict.fromkeys(ids[k] for k in after))
                spec["objects"] = spec.get("objects", []) + [{"scope": ids[o["step"]], "name": o["name"]}
                                                             for o in st.get("objects", [])]
                spec["env"] = {**spec.get("env", {}), "NC_PIPELINE": body["name"], "NC_STEP": st["key"],
                               **{f"NC_AFTER_{k.upper().replace('-', '_')}": f"/nc/in/after/{ids[k]}.json"
                                  for k in st.get("after", [])}}
                specs[st["key"]] = spec
                self.specs.append((group_id, spec))
                self.run(group_id, spec, st.get("files", {}), job_id=ids[st["key"]])
                done.append(st["key"])
                pending.remove(st)
        return {"name": body["name"], "steps": [{"key": k, "job": {"id": ids[k], "state": "PENDING", "room_id": group_id,
                                                            "spec": specs[k]}} for k in done]}

    def run(self, group_id, spec, files, job_id=None):
        job_id = job_id or str(uuid.uuid4())
        work = self.tmp / job_id[:8]
        (work / "in").mkdir(parents=True)
        (work / "out").mkdir()
        # Pipelines: the results of the jobs it runs after; a failed one means it never runs.
        blocked = None
        for earlier in spec.get("after", []):
            prior = self.jobs.get(earlier)
            if prior is None or prior["state"] != "SUCCEEDED":
                blocked = f"Did not run: “{prior['name'] if prior else earlier}”, which it runs after, failed."
                break
            (work / "in" / "after").mkdir(exist_ok=True)
            (work / "in" / "after" / f"{earlier}.json").write_text(json.dumps(prior["result"]), encoding="utf-8")
        if blocked:
            self.jobs[job_id] = {"id": job_id, "name": spec["name"], "state": "FAILED", "lease_holder_name": None,
                                 "executions": [], "waiting_reason": None, "result": None, "error": blocked,
                                 "log_tail": [], "attempts": 0, "max_retries": spec["max_retries"],
                                 "created_at": "2026-12-07T10:00:00Z"}
            return {"id": job_id, "state": "PENDING"}
        for name, data in files.items():
            target = work / "in" / "project" / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(base64.b64decode(data))
        for name, text in spec["inline_files"].items():
            (work / "in" / name).write_text(text, encoding="utf-8")
        for o in spec.get("objects", []):  # published objects, as the agent mounts them
            shutil.copytree(self.tmp / o["scope"][:8] / "out" / "objects" / o["name"],
                            work / "in" / "objects" / o["name"])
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
        own = {k: v.replace("/nc/in", str(work / "in")) for k, v in spec.get("env", {}).items()}
        env = {**os.environ, **own, "NC_IN_DIR": str(work / "in"), "NC_OUT_DIR": str(work / "out"),
               "PYTHONIOENCODING": "utf-8", "PYTHONPATH": os.pathsep.join([*path, SDK])}
        if spec.get("service"):
            return self.start_service(group_id, job_id, spec, args, env, work)
        try:
            p = subprocess.run(args, env=env, cwd=work / "out", capture_output=True, text=True, encoding="utf-8",
                               timeout=60)
        except FileNotFoundError as e:  # no Node.js here: the job fails, not the request
            p = subprocess.CompletedProcess(args, 127, "", str(e))
        result_file = work / "out" / "result.json"
        ok = p.returncode == 0
        series, step = {}, 0
        for line in p.stdout.splitlines():
            if line.startswith("##NC "):
                event = json.loads(line[5:])
                if event.get("event") == "metric":
                    at = event["step"] if event.get("step") is not None else step
                    step = max(step, at + 1)
                    for name, value in event["values"].items():
                        series.setdefault(name, []).append([at, value])
        if series:
            self.metrics[job_id] = series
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
        objects = work / "out" / "objects"
        if ok and objects.is_dir():
            self.jobs[job_id]["objects"] = [{"name": d.name, "holders": ["d1"]} for d in sorted(objects.iterdir())]
        self.history.setdefault(group_id, []).insert(0, {
            "id": job_id, "name": spec["name"], "state": self.jobs[job_id]["state"],
            "created_at": "2026-12-07T10:00:00Z", "device_name": "DESK",
        })
        return {"id": job_id, "state": "PENDING"}

    # ---------------------------------------------------------------- services

    def start_service(self, group_id, job_id, spec, args, env, work):
        """A service runs until stopped, on this computer's loopback (its port, as in a sandbox)."""
        process = subprocess.Popen(args, env=env, cwd=work / "out", stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, text=True, encoding="utf-8")
        self.services[job_id] = {"process": process, "port": spec["service"]["port"], "work": work, "spec": spec}
        self.jobs[job_id] = {
            "id": job_id, "name": spec["name"], "state": "RUNNING", "lease_holder_name": "DESK",
            "executions": [{"device_name": "DESK", "state": "RUNNING"}], "waiting_reason": None, "result": None,
            "error": None, "log_tail": [], "attempts": 1, "max_retries": spec["max_retries"],
            "created_at": "2026-12-07T10:00:00Z", "spec": spec,
        }
        self.history.setdefault(group_id, []).insert(0, {
            "id": job_id, "name": spec["name"], "state": "RUNNING", "created_at": "2026-12-07T10:00:00Z",
            "device_name": "DESK"})
        return {"id": job_id, "state": "PENDING"}

    def service_status(self, job_id):
        job, svc = self.jobs[job_id], self.services.get(job_id)
        if svc and svc["process"].poll() is not None:  # it ended on its own: failed
            out = svc["process"].stdout.read()
            job.update(state="FAILED", error=f"exit code {svc['process'].returncode}", lease_holder_name=None,
                       log_tail=out.splitlines()[-200:])
            del self.services[job_id]
            svc = None
        ready = False
        if svc and job["state"] == "RUNNING":
            try:
                socket.create_connection(("127.0.0.1", svc["port"]), timeout=1).close()
                ready = True
            except OSError:
                pass
        fwd = self.forwards.get(job_id)
        return {"job_id": job_id, "state": job["state"], "holder_name": "DESK", "ready": ready, "reason": None,
                "forward": None if fwd is None else {"port": fwd, "url": f"http://127.0.0.1:{fwd}/"}}

    def open_forward(self, job_id, port):
        svc = self.services.get(job_id)
        if svc is None:
            return 400, {"code": "INVALID", "message": "That job does not serve a port."}
        if job_id in self.forwards:
            port = self.forwards[job_id]
            return 200, {"job_id": job_id, "port": port, "url": f"http://127.0.0.1:{port}/"}
        listener = socket.socket()
        try:
            listener.bind(("127.0.0.1", port))
        except OSError as e:
            listener.close()
            return 400, {"code": "INVALID", "message": f"Could not listen on 127.0.0.1:{port}: {e}"}
        listener.listen(16)
        port = listener.getsockname()[1]
        self.forwards[job_id] = port

        def pump(src, dst):
            try:
                while True:
                    b = src.recv(65536)
                    if not b:
                        break
                    dst.sendall(b)
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

        def accept():
            while True:
                try:
                    client, _ = listener.accept()
                except OSError:
                    return
                server = socket.create_connection(("127.0.0.1", svc["port"]))
                threading.Thread(target=pump, args=(client, server), daemon=True).start()
                threading.Thread(target=pump, args=(server, client), daemon=True).start()

        svc["listener"] = listener
        threading.Thread(target=accept, daemon=True).start()
        return 200, {"job_id": job_id, "port": port, "url": f"http://127.0.0.1:{port}/"}

    def stop_service(self, job_id):
        """Stop and keep its files: the workload ends, and the job succeeds with its outputs."""
        svc, job = self.services.pop(job_id), self.jobs[job_id]
        svc["process"].terminate()
        out, _ = svc["process"].communicate(timeout=30)
        if svc.get("listener"):
            svc["listener"].close()
        self.forwards.pop(job_id, None)
        work = svc["work"]
        job.update(state="SUCCEEDED", lease_holder_name=None,
                   log_tail=[line for line in out.splitlines() if not line.startswith("##NC ")][-200:])
        if svc["spec"].get("collect_outputs"):
            self.outputs[job_id] = {p.relative_to(work / "out").as_posix(): p.read_bytes()
                                    for p in sorted((work / "out").rglob("*")) if p.is_file()}
        return {**job, "state": "RUNNING", "stopping": True}

    def close(self):
        for svc in self.services.values():
            svc["process"].kill()
        self.server.shutdown()
