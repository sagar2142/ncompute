import json
import os
import sys
import time

import pytest

from ncompute import supervise

posix_only = pytest.mark.skipif(os.name != "posix", reason="process groups / killpg are POSIX-only")


def test_script_paths_run_in_their_interpreter():
    assert supervise.command([]) == [sys.executable, "-u", "/nc/in/main.py"]
    assert supervise.command(["/nc/in/project/train.py", "--fast"]) == [sys.executable, "-u", "/nc/in/project/train.py", "--fast"]
    for entry in ("/nc/in/main.mjs", "/nc/in/project/index.js", "/nc/in/project/tool.cjs"):
        assert supervise.command([entry, "x"]) == ["node", entry, "x"]
    assert supervise.command(["node", "/nc/in/main.mjs"]) == ["node", "/nc/in/main.mjs"]
    assert supervise.command(["bash", "/nc/in/run.sh"]) == ["bash", "/nc/in/run.sh"]


@posix_only
def test_runs_child_and_returns_exit_code(tmp_path, monkeypatch):
    script = tmp_path / "ok.py"
    script.write_text("import sys; sys.exit(3)\n")
    monkeypatch.setattr(supervise, "LEASE_FILE", str(tmp_path / "lease.json"))
    assert supervise.main([str(script)]) == 3


@posix_only
def test_expired_lease_stops_workload(tmp_path, monkeypatch):
    lease = tmp_path / "lease.json"
    lease.write_text(json.dumps({"deadline_unix": time.time() + 1.5, "epoch": 1}))
    script = tmp_path / "forever.py"
    script.write_text("import time\nwhile True: time.sleep(0.2)\n")
    monkeypatch.setattr(supervise, "LEASE_FILE", str(lease))
    t0 = time.time()
    assert supervise.main([str(script)]) == 137
    assert time.time() - t0 < 10
