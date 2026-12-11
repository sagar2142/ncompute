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


def test_metrics_are_checked_and_announced(capsys):
    class Scalar:  # like a numpy or torch scalar
        def __float__(self):
            return 0.5

    ncompute.metric(loss=0.25, step=3)
    ncompute.metric({"val/acc": 1, "lr": Scalar()})
    lines = [json.loads(l[5:]) for l in capsys.readouterr().out.splitlines() if l.startswith("##NC ")]
    assert [(e["event"], e["step"], e["values"]) for e in lines] == [
        ("metric", 3, {"loss": 0.25}), ("metric", None, {"val/acc": 1.0, "lr": 0.5})]
    for bad in [dict(), {"bad name": 1}, {"x": float("nan")}, {"x": "1"}, {"x": True}]:
        try:
            ncompute.metric(bad)
        except ValueError:
            continue
        raise AssertionError(f"{bad} accepted")
    try:
        ncompute.metric(loss=1, step=-1)
    except ValueError:
        pass
    else:
        raise AssertionError("negative step accepted")


def test_result_size_limit(tmp_path, monkeypatch):
    monkeypatch.setattr(ncompute, "OUT_DIR", str(tmp_path))
    try:
        ncompute.result("x" * (2 << 20))
    except ValueError:
        return
    raise AssertionError("oversized result accepted")
