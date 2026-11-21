import json

import ncompute


def test_progress_and_result(tmp_path, capsys, monkeypatch):
    monkeypatch.setattr(ncompute, "OUT_DIR", str(tmp_path))
    ncompute.progress(1.5, step=3, message="x")
    ncompute.result({"answer": 42})
    lines = [l for l in capsys.readouterr().out.splitlines() if l.startswith("##NC ")]
    events = [json.loads(l[5:]) for l in lines]
    assert events[0]["event"] == "progress" and events[0]["fraction"] == 1.0 and events[0]["step"] == 3
    assert events[1]["event"] == "result"
    assert json.loads((tmp_path / "result.json").read_text()) == {"answer": 42}


def test_result_size_limit(tmp_path, monkeypatch):
    monkeypatch.setattr(ncompute, "OUT_DIR", str(tmp_path))
    try:
        ncompute.result("x" * (2 << 20))
    except ValueError:
        return
    raise AssertionError("oversized result accepted")
