import json
import os
import threading
import time

from ncompute import checkpoint


def _setup(tmp_path, monkeypatch):
    ckpt, control = tmp_path / "ckpt", tmp_path / "control"
    ckpt.mkdir()
    control.mkdir()
    monkeypatch.setattr(checkpoint, "CKPT_DIR", str(ckpt))
    monkeypatch.setattr(checkpoint, "RESTORE_FILE", str(control / "restore.json"))
    monkeypatch.setattr(checkpoint, "RESUME_FILE", str(control / "resume.json"))
    monkeypatch.setattr(checkpoint, "REQUEST_FILE", str(control / "checkpoint.json"))
    monkeypatch.delenv("NC_RESTORE_SEQ", raising=False)
    monkeypatch.delenv("NC_HOLD", raising=False)
    return ckpt, control


def _events(out: str) -> list[dict]:
    return [json.loads(l.split(" ", 1)[1]) for l in out.splitlines() if l.startswith("##NC ")]


def test_no_restore_without_a_checkpoint(tmp_path, monkeypatch, capsys):
    _setup(tmp_path, monkeypatch)
    monkeypatch.delenv("NC_RESTORE_WAIT", raising=False)
    assert checkpoint.Checkpointer().restore() is None


def test_prewarmed_destination_waits_for_the_checkpoint(tmp_path, monkeypatch, capsys):
    ckpt, control = _setup(tmp_path, monkeypatch)
    monkeypatch.setenv("NC_RESTORE_WAIT", "1")
    (ckpt / "7").mkdir()
    (ckpt / "7" / "state.bin").write_bytes(b"weights")
    ck = checkpoint.Checkpointer()
    got = {}
    t = threading.Thread(target=lambda: got.setdefault("dir", ck.restore()))
    t.start()
    time.sleep(0.3)
    assert t.is_alive(), "restore() must block until the agent hands over the checkpoint"
    (control / "restore.json").write_text(json.dumps({"seq": 7}))
    t.join(5)
    assert got["dir"] == os.path.join(str(ckpt), "7")
    events = _events(capsys.readouterr().out)
    assert [e["event"] for e in events] == ["checkpoint_ready", "restore_waiting", "restored"]
    assert events[-1]["seq"] == 7
    # The next checkpoint continues the sequence.
    assert ck._local_seq == 7
