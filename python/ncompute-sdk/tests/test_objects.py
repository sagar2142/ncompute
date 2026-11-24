import os

import pytest

from ncompute import objects


def test_output_and_input_dirs(tmp_path, monkeypatch):
    monkeypatch.setattr(objects, "OUT_DIR", str(tmp_path / "out"))
    monkeypatch.setattr(objects, "IN_DIR", str(tmp_path / "in"))
    d = objects.output_dir("part-0")
    assert os.path.isdir(d) and d.endswith(os.path.join("objects", "part-0"))
    assert objects.inputs() == []
    os.makedirs(tmp_path / "in" / "objects" / "part-1")
    assert objects.inputs() == ["part-1"]
    assert objects.input_dir("part-1").endswith("part-1")
    with pytest.raises(FileNotFoundError):
        objects.input_dir("missing")
    for bad in ["", "../x", "A", "a/b"]:
        with pytest.raises(ValueError):
            objects.output_dir(bad)
