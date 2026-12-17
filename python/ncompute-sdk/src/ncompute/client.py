"""Talk to the Ncompute app on this computer (its local agent API).

The app's agent listens on 127.0.0.1 only and writes its port and a per-start token to
``agent.json`` in its data folder, readable only by the signed-in user. This module reads that
file and calls the API with the token. Nothing leaves the computer except through the agent,
which forwards to the group host over its pinned connection.
"""

from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

__all__ = ["Agent", "AgentError", "default_endpoint_file"]


# Straight to this computer: a proxy set for the web (HTTP_PROXY, Windows' settings) cannot reach
# 127.0.0.1 here, and would be handed the token.
_DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class AgentError(RuntimeError):
    """The Ncompute app refused a request or could not be reached."""

    def __init__(self, message: str, code: str = "ERROR", status: int | None = None):
        super().__init__(message)
        self.code = code
        self.status = status


def default_endpoint_file() -> Path:
    """Where the app's agent writes ``agent.json`` (``NC_AGENT_ENDPOINT`` overrides it)."""
    override = os.environ.get("NC_AGENT_ENDPOINT")
    if override:
        return Path(override)
    if sys.platform == "win32":
        base = Path(os.environ.get("LOCALAPPDATA", Path.home() / "AppData" / "Local"))
        return base / "Ncompute" / "Ncompute" / "data" / "agent" / "agent.json"
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "com.Ncompute.Ncompute" / "agent" / "agent.json"
    base = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share")
    return base / "ncompute" / "agent" / "agent.json"


class Agent:
    """The local agent API. ``Agent()`` finds the running Ncompute app on this computer."""

    def __init__(self, endpoint_file: str | os.PathLike[str] | None = None, timeout: float = 30.0):
        path = Path(endpoint_file) if endpoint_file else default_endpoint_file()
        try:
            info = json.loads(path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            raise AgentError(
                f"The Ncompute app does not seem to be running on this computer (no {path}). Open it and try again.",
                code="NOT_RUNNING",
            ) from None
        port = int(info["port"])
        if not 0 < port < 65536:
            raise AgentError(f"Invalid port in {path}")
        self._base = f"http://127.0.0.1:{port}"
        self._token = str(info["token"])
        self._timeout = timeout

    def __repr__(self) -> str:  # never show the token
        return f"Agent({self._base})"

    def request(self, method: str, path: str, body: Any = None) -> Any:
        data = None if body is None else json.dumps(body).encode("utf-8")
        req = urllib.request.Request(self._base + path, data=data, method=method)
        req.add_header("Authorization", f"Bearer {self._token}")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with _DIRECT.open(req, timeout=self._timeout) as r:
                raw = r.read()
        except urllib.error.HTTPError as e:
            try:
                err = json.loads(e.read() or b"{}")
            except ValueError:
                err = {}
            raise AgentError(err.get("message") or e.reason, err.get("code", "HTTP"), e.code) from None
        except urllib.error.URLError as e:
            raise AgentError(
                f"Could not reach the Ncompute app ({e.reason}). Is it still running?", code="NOT_RUNNING"
            ) from None
        return json.loads(raw) if raw else None

    def status(self) -> dict:
        return self.request("GET", "/v1/status")

    def groups(self) -> list[dict]:
        return self.request("GET", "/v1/rooms")

    def submit(self, group_id: str, spec: dict) -> dict:
        return self.request("POST", f"/v1/rooms/{group_id}/jobs", spec)

    def job(self, job_id: str) -> dict:
        return self.request("GET", f"/v1/jobs/{job_id}")

    def cancel(self, job_id: str) -> None:
        self.request("POST", f"/v1/jobs/{job_id}/cancel", {})

    # Service jobs: a workload that serves a port (a notebook, a model, a web app).

    def open_service(self, job_id: str, port: int = 0) -> dict:
        """Forward a port of this computer to the service (0: any free one). Returns
        ``{"port", "url", ...}``; the forward closes when the service ends."""
        return self.request("POST", f"/v1/jobs/{job_id}/service/open", {"port": port})

    def service(self, job_id: str) -> dict:
        """The service's state, whether its port accepts connections (``ready``), and this
        computer's forward to it, if open."""
        return self.request("GET", f"/v1/jobs/{job_id}/service")

    def close_service(self, job_id: str) -> None:
        self.request("DELETE", f"/v1/jobs/{job_id}/service/open")

    def stop(self, job_id: str) -> dict:
        """Stop a service and keep its files (its outputs are saved, as for a finished job)."""
        return self.request("POST", f"/v1/jobs/{job_id}/stop", {})
