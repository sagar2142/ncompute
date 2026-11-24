import json

import ncompute


def test_shards_cover_the_range_exactly_once(monkeypatch):
    monkeypatch.delenv("NC_PARTITION", raising=False)
    monkeypatch.delenv("NC_PARTITIONS", raising=False)
    assert ncompute.partition() is None
    assert ncompute.shard_range(10) == range(10)
    seen = []
    for i in range(3):
        monkeypatch.setenv("NC_PARTITION", str(i))
        monkeypatch.setenv("NC_PARTITIONS", "3")
        assert ncompute.partition() == (i, 3)
        seen.extend(ncompute.shard_range(10))
    assert seen == list(range(10))


def test_reduce_reads_partials(tmp_path, monkeypatch):
    (tmp_path / "partials.json").write_text(json.dumps([{"s": 1}, {"s": 2}]))
    monkeypatch.setattr(ncompute, "IN_DIR", str(tmp_path))
    monkeypatch.setenv("NC_REDUCE", "1")
    assert ncompute.is_reduce()
    assert sum(p["s"] for p in ncompute.partials()) == 3
