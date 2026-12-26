"""Teaching a model: what is read from the examples, and how the work is cut into steps.

The training itself needs PyTorch and a model: tests/e2e/31-teach-a-model.mjs runs it.
"""

import json
import os
from pathlib import Path

import pytest

from ncompute import _finetune_model as ft

CASES = json.loads(Path(__file__).with_name("examples.json").read_text(encoding="utf-8"))


# The app reads the same cases with the same results (lib/examples.test.ts).
@pytest.mark.parametrize("case", CASES, ids=lambda c: c["why"])
def test_examples_are_read_from_many_kinds_of_files(case):
    examples, problems = ft.examples_of(case["file"], case["text"])
    assert examples == case["examples"]
    assert problems == case["problems"]


def test_a_folder_is_read_without_doubles_and_in_the_encodings_people_have(tmp_path):
    (tmp_path / "a.csv").write_bytes("question,answer\nCafé?,Offen für alle\n".encode("cp1252"))
    (tmp_path / "b.jsonl").write_text('{"q": "Café?", "a": "Offen für alle"}\n{"q": "1", "a": 2}\n', encoding="utf-8-sig")
    (tmp_path / "notes.pdf").write_bytes(b"%PDF")
    examples, problems = ft.read_examples(str(tmp_path))
    assert [e["messages"][1]["content"] for e in examples] == ["Offen für alle", "2"]
    assert problems == []


class Letters:
    """A tokenizer of single characters, with a chat template like Qwen's."""

    eos_token_id = 0
    chat_template = "yes"

    def __call__(self, text, add_special_tokens=True):
        return {"input_ids": [ord(c) for c in text]}

    def apply_chat_template(self, messages, add_generation_prompt, tokenize):
        text = "".join(f"<{m['role'][0]}>{m['content']}</>" for m in messages) + "<a>" * add_generation_prompt
        return [ord(c) for c in text]


def learned(row):
    ids, keep = row
    return "".join(chr(i) if k else "." for i, k in zip(ids, keep))


def test_the_order_of_the_examples_does_not_depend_on_the_disk(tmp_path, monkeypatch):
    """It decides which are kept aside, and what every step learns from."""
    for name in ("b/1.txt", "a/2.txt", "a/1.txt", "c.txt"):
        (tmp_path / name).parent.mkdir(exist_ok=True)
        (tmp_path / name).write_text(f"Q: {name}?\nA: yes", encoding="utf-8")

    class Backwards:  # some disks list a folder in the order it was written, or in none
        def __init__(self, path):
            with scandir(path) as entries:
                self.entries = iter(sorted(entries, key=lambda e: e.name, reverse=True))

        __iter__ = __enter__ = lambda self: self
        __next__ = lambda self: next(self.entries)
        __exit__ = lambda self, *_: None

    scandir = os.scandir
    monkeypatch.setattr(os, "scandir", Backwards)
    asked = [e["messages"][0]["content"] for e in ft.read_examples(str(tmp_path))[0]]
    assert asked == ["c.txt?", "a/1.txt?", "a/2.txt?", "b/1.txt?"]


def test_only_the_answers_are_learned():
    tok = Letters()
    chat = {"messages": [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "yo"},
                         {"role": "user", "content": "ok"}, {"role": "assistant", "content": "bye"}]}
    [row] = ft.encode(tok, chat, 100)
    assert learned(row) == "." * 11 + "yo</>" + "." * 11 + "bye</>"
    [row] = ft.encode(tok, chat, 14)
    assert learned(row) == "." * 11 + "yo<", "cut"
    assert ft.encode(tok, chat, 11) == [], "nothing of an answer is left"
    rows = ft.encode(tok, {"text": "abcdefg"}, 3)
    assert [learned(r) for r in rows] == ["abc", "def", "g\0"], "a text is learned whole, in pieces"


def test_a_model_without_a_chat_template_is_taught_the_way_it_is_asked():
    tok = Letters()
    tok.chat_template = None
    [row] = ft.encode(tok, {"messages": [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "yo"}]}, 100)
    assert learned(row) == "." * len("user: hi\nassistant: ") + "yo\n\0"


def test_steps_take_every_example_once_a_pass_and_put_like_lengths_together():
    lengths = [10, 500, 12, 480, 11, 490, 9, 510, 13]
    steps = ft.schedule(lengths, 4, 3)
    assert steps == ft.schedule(lengths, 4, 3), "a training that goes on elsewhere finds the same steps"
    assert len(steps) == 9
    for i in range(3):
        assert sorted(n for s in steps[i * 3:i * 3 + 3] for n in s) == list(range(9))
    assert any({lengths[n] > 100 for n in s} == {False} for s in steps)
    # In portions that fit: filled up to the longest of each, never fewer than one example.
    parts = ft.portions([0, 1, 2, 3, 4], lengths, 1024)
    assert sorted(n for p in parts for n in p) == [0, 1, 2, 3, 4]
    assert all(len(p) == 1 or len(p) * ft.padded(max(lengths[n] for n in p)) <= 1024 for p in parts)
    assert ft.portions([1, 3], lengths, 1) == [[1], [3]]


def test_some_examples_are_kept_aside_to_check_with():
    assert ft.hold_out(9) == []
    assert len(ft.hold_out(10)) == 1
    assert len(ft.hold_out(300)) == 30
    assert len(ft.hold_out(5000)) == 50
    assert ft.hold_out(300) == ft.hold_out(300)


def test_a_version_is_kept_unless_it_is_clearly_worse():
    assert ft.as_good([[9, 1.43, 0.76]])
    assert ft.as_good([[9, 0.32, 0.94], [18, 0.11, 0.98], [27, 0.16, 0.97]])  # surer, and no worse
    assert not ft.as_good([[9, 1.2, 0.70], [18, 2.0, 0.70]])  # learning by heart
    assert not ft.as_good([[9, 0.3, 0.95], [18, 0.3, 0.80]])


def test_times_are_said_in_words():
    assert [ft.in_words(s) for s in (3, 44, 89, 100, 3600, 9000)] == [
        "10 seconds", "40 seconds", "90 seconds", "2 minutes", "60 minutes", "2.5 hours"]


def tiny(path, bits=16, half=None, helps=False, seed=0):
    """A very small model with an add-on, on the processor."""
    torch = pytest.importorskip("torch")
    transformers = pytest.importorskip("transformers")
    from argparse import Namespace

    torch.manual_seed(0)
    config = transformers.LlamaConfig(vocab_size=64, hidden_size=32, intermediate_size=64, num_hidden_layers=2,
                                      num_attention_heads=4, num_key_value_heads=2, max_position_embeddings=64, initializer_range=0.5)
    transformers.LlamaForCausalLM(config).save_pretrained(path / "model")
    was = torch.cuda.is_available
    torch.cuda.is_available = lambda: False
    try:
        t = ft.Training(Namespace(model=str(path / "model"), threads=1, vram=0, bits=bits, rank=8, alpha=16.0, helps=helps, seed=seed))
    finally:
        torch.cuda.is_available = was
    t.settle(ROWS, 4)
    return t


ROWS = [([n, 1, n + 8, n + 16, 2], [False, False, True, True, True]) for n in range(3, 11)]


def lessons(steps):
    """60 steps or so of those examples, without reading files."""
    x = ft.Lessons.__new__(ft.Lessons)
    x.learn, x.checks, x.examples, x.problems, x.to_ask, x.cut = ROWS, ROWS, ROWS, [], [], 0
    x.lengths, x.batch, x.passes, x.lr = [5] * 8, 4, steps // 2, 1e-2
    x.steps = ft.schedule(x.lengths, 4, steps // 2)
    return x


@pytest.mark.parametrize("bits", [16, 4])
def test_a_tiny_model_learns_on_a_processor_and_its_add_on_is_applied(tmp_path, bits):
    """With PyTorch and transformers installed (the job image, not CI): what `Training` computes."""
    t = tiny(tmp_path, bits)
    import torch

    from ncompute import _lora

    rows = ROWS
    before, right, _ = t.check(rows)
    assert right < 0.5
    plan = lessons(60)
    for n in range(60):
        plan.part(t, n, rows[:1], list(range(5)))
        t.apply(1e-2)
    after, right, exact = t.check(rows)
    assert after < before / 3 and right > 0.9 and exact >= 6
    _lora.save(str(tmp_path / "adapter"), _lora.state(t.layers), rank=8, alpha=16.0, base="a/b", revision=None)
    fresh = _lora.load(str(tmp_path / "model"), "cpu", torch.float32, bits)
    _lora.apply(fresh, str(tmp_path / "adapter"))
    ids = torch.tensor([r for r, _ in rows])
    with torch.no_grad():
        assert torch.allclose(fresh(input_ids=ids).logits, t.model(input_ids=ids).logits, atol=1e-3)


@pytest.mark.skipif(os.name == "nt", reason="Windows has no such permissions")
def test_the_agent_can_read_what_a_model_learned(tmp_path):
    """On Linux the sandbox runs as another user than the agent, which keeps these files for the group."""
    torch = pytest.importorskip("torch")
    pytest.importorskip("safetensors")
    from ncompute import _lora

    learned = {f"{_lora._PREFIX}layers.0.q_proj.lora_{x}.weight": torch.zeros(2, 2) for x in "AB"}
    _lora.save(str(tmp_path / "adapter"), learned, rank=2, alpha=4.0, base="a/b", revision=None)
    modes = {p.name: p.stat().st_mode & 0o777 for p in (tmp_path / "adapter").iterdir()}
    assert set(modes) == {_lora.WEIGHTS, _lora.CONFIG}
    assert all(m & 0o044 == 0o044 for m in modes.values()), {n: oct(m) for n, m in modes.items()}


def test_a_step_is_the_same_worked_out_at_once_or_in_parts(tmp_path):
    t = tiny(tmp_path)
    import torch

    plan = lessons(2)
    loss = plan.part(t, 0, ROWS[:2], [0, 1, 2, 3, 4])
    once = [f.grad.clone() for f in t.full]
    t.nothing()
    parts = plan.part(t, 0, ROWS[:2], [4, 1]) + plan.part(t, 0, ROWS[:2], [0, 2, 3])
    assert parts == pytest.approx(loss, rel=1e-5)
    assert all(torch.allclose(f.grad, g, atol=1e-6) for f, g in zip(t.full, once))


def test_a_training_goes_on_when_no_programs_can_be_built_for_the_card(tmp_path, monkeypatch, capsys):
    t = tiny(tmp_path)
    import torch

    def broken(self, **_):
        def call(*_, **__):
            raise RuntimeError("no C compiler\nand pages about it")
        self._compiled_call_impl = call

    before = t.check(ROWS)
    monkeypatch.setattr(torch.nn.Module, "compile", broken)
    monkeypatch.setattr(t, "clear", t.nothing)  # without a card there is no memory of one to clear
    assert len(t.blocks) > 1
    t.build()
    assert t.tried and not t.built and t.check(ROWS) == before and lessons(2).part(t, 0, [], [0]) > 0
    assert capsys.readouterr().out == "no programs built for this card, training without them: no C compiler\n"


def taught(path, monkeypatch, seed=0, bits=16):
    """The whole of `teach` with a tiny model on one computer: the bytes of its add-on, its report,
    and what it was trained with."""
    from argparse import Namespace

    import ncompute

    path.mkdir()
    t = tiny(path, bits, seed=seed)
    monkeypatch.setattr(ft, "questions", lambda *_: [])
    monkeypatch.setattr(ft, "GENERAL", ())
    monkeypatch.setattr(t, "answers", lambda *_: [])
    monkeypatch.setattr(ncompute, "OUT_DIR", str(path / "out"))
    results = []
    monkeypatch.setattr(ncompute, "result", results.append)
    a = Namespace(model=str(path / "model"), base="a/b", name="x", team=0, build="no", rank=8, alpha=16.0, seed=seed)
    assert ft.teach(a, t, lessons(40), None) == 0
    return (path / "out" / "objects" / "adapter" / "adapter_model.safetensors").read_bytes(), results[-1], t


@pytest.mark.parametrize("bits", [16, 4])
def test_the_same_examples_teach_the_same_byte_for_byte(tmp_path, monkeypatch, bits):
    import hashlib

    torch = pytest.importorskip("torch")
    pytest.importorskip("transformers")
    once, first, _ = taught(tmp_path / "once", monkeypatch, bits=bits)
    torch.rand(17)  # whatever else was drawn before
    again, second, _ = taught(tmp_path / "again", monkeypatch, bits=bits)
    other, third, _ = taught(tmp_path / "other", monkeypatch, seed=1, bits=bits)
    assert once == again and first["sha256"] == second["sha256"] == hashlib.sha256(once).hexdigest()
    assert first["how"] == second["how"] and [h["step"] for h in first["how"]] == [0]
    assert first["how"][0]["how"]["exact"] and first["how"][0]["how"]["bits"] == bits
    assert other != once and third["seed"] == 1, "another number is another try"
    assert first["right_after"] > 0.9 and third["right_after"] > 0.9


def test_a_training_that_goes_on_from_a_checkpoint_ends_the_same(tmp_path, monkeypatch):
    """Also when it was moved to another computer in the middle, of the same kind."""
    pytest.importorskip("transformers")
    import ncompute
    from ncompute import checkpoint

    monkeypatch.setattr(checkpoint, "CKPT_DIR", str(tmp_path / "ckpt"))
    monkeypatch.setattr(checkpoint, "REQUEST_FILE", str(tmp_path / "checkpoint.json"))
    if os.name == "nt":  # jobs run on Linux; Windows flushes only files that are open for writing
        monkeypatch.setattr(checkpoint, "_fsync_tree", lambda _: None)

    def metric(step=None, loss=None, **_):
        if step == 17 and loss is not None:  # the agent asks for a checkpoint, as it does before a move
            (tmp_path / "checkpoint.json").write_text('{"seq": 1}')

    monkeypatch.setattr(ncompute, "metric", metric)
    whole, first, before = taught(tmp_path / "whole", monkeypatch)
    assert (tmp_path / "ckpt" / "1" / "teach.pt").exists()
    monkeypatch.setenv("NC_RESTORE_SEQ", "1")
    rest, second, after = taught(tmp_path / "rest", monkeypatch, seed=5)  # what it starts with is replaced
    assert after.fitted == before.fitted == first["steps"]
    assert rest == whole and second["how"] == first["how"]


def test_what_a_result_depends_on_is_written_down_when_it_changes(tmp_path, monkeypatch):
    pytest.importorskip("transformers")
    work = ft.Lessons.part

    def part(self, t, n, *rest):
        if n == 9:  # the owner started a game: less at once from here on
            t.room = 8
        return work(self, t, n, *rest)

    monkeypatch.setattr(ft.Lessons, "part", part)
    _, result, _ = taught(tmp_path / "x", monkeypatch)
    assert [(h["step"], h["how"]["tokens_at_once"]) for h in result["how"]] == [(0, 256), (9, 8)]


def test_a_model_that_cannot_be_computed_exactly_is_taught_anyway(tmp_path, capsys):
    t = tiny(tmp_path)
    tried = []

    def work():
        tried.append(t.exact)
        if t.exact:
            t.used[0].grad += 1  # half done
            raise RuntimeError("strange_op does not have a deterministic implementation, but you set\nand more")
        return float(t.used[0].grad.sum())

    assert t.careful(work) == 0.0 and tried == [True, False] and not t.how()["exact"]
    assert capsys.readouterr().out == ("taught again, this model may turn out a little different: "
                                       "strange_op does not have a deterministic implementation, but you set\n")
    with pytest.raises(RuntimeError, match="something else"):
        t.careful(lambda: (_ for _ in ()).throw(RuntimeError("something else")))


# ---------------------------------------------------------------- several computers


def test_numbers_travel_small_and_what_is_left_out_comes_later():
    torch = pytest.importorskip("torch")
    from ncompute import _team

    torch.manual_seed(1)
    matrices = [torch.randn(16, 100) * 1e-6, torch.randn(300, 16), torch.zeros(3, 5)]
    row = _team.flat(matrices)
    blocks = len(row) // _team.BLOCK
    assert len(row) == blocks * _team.BLOCK
    assert all(torch.equal(a, b) for a, b in zip(matrices, _team.parts(row, matrices)))
    data, sent = _team.pack(row)
    assert len(data) == blocks * (2 + _team.BLOCK // 2) == _team.packed(len(row))
    assert torch.equal(sent, _team.unpack(bytearray(data), len(row), "cpu"))
    # Fine enough that a training with several computers learns as with one (docs/adr/0037).
    assert (row - sent).norm() < 0.16 * row.norm() and (row - sent)[:1600].norm() < 0.16 * row[:1600].norm()
    rest = row.clone()
    for _ in range(60):  # nothing is lost, also not of a matrix whose numbers are all small
        rest -= _team.pack(rest)[1]
    assert rest.norm() < 1e-3 * row.norm() and rest[:1600].norm() < 1e-3 * row[:1600].norm()
    for wrong in (data[:-1], data + b"0", b""):
        with pytest.raises(_team.Gone):
            _team.unpack(bytearray(wrong), len(row), "cpu")
    with pytest.raises(_team.Gone):  # not a number, as a size
        _team.unpack(bytearray(b"\xff" * len(data)), len(row), "cpu")
    half = row.half()
    assert torch.equal(_team.unfold(bytearray(_team.whole(half)), len(half), "cpu"), half)


def test_a_step_is_shared_so_that_all_are_done_together():
    pytest.importorskip("torch")
    from ncompute._team import split

    sizes = [200, 160, 120, 120, 80, 80, 80, 40, 64, 64]
    total = sum(sizes)
    mine, theirs = split(sizes, [(0.0, 0.001), (0.05, 0.001)])
    assert sorted(mine + theirs) == list(range(10))
    assert sum(sizes[i] for i in mine) == pytest.approx(total / 2 + 25, rel=0.1)
    # Twice as fast: about twice as much.
    _, theirs = split(sizes, [(0.0, 0.002), (0.0, 0.001)])
    assert sum(sizes[i] for i in theirs) == pytest.approx(total * 2 / 3, rel=0.15)
    # Too slow, or too far away: the training's computer does it all.
    for other in ((0.0, 0.1), (2.0, 0.001)):
        assert split(sizes, [(0.0, 0.001), other]) == [list(range(10)), []]
    # It checks the model first: the others take more.
    mine, *_ = split(sizes, [(0.5, 0.001), (0.05, 0.001), (0.05, 0.001)])
    assert sum(sizes[i] for i in mine) < 200


def test_a_small_part_does_not_make_a_computer_seem_slow():
    pytest.importorskip("torch")
    from ncompute._team import pace

    took = lambda n: 0.3 + n * 0.001  # noqa: E731
    always, each = pace([(n, took(n)) for n in (900, 220, 1000, 250, 800)] + [(700, 9.0)])  # and a hiccup
    assert always == pytest.approx(0.3, rel=0.05) and each == pytest.approx(0.001, rel=0.05)
    # Parts that are all alike, or noise: seconds a token.
    assert pace([(500, 1.0), (500, 1.0)]) == pace([(500, 1.0), (1000, 2.0)]) == (0.0, 0.002)
    assert pace([(500, 1.0), (1000, 0.5)])[0] == 0.0


def team_of(tmp_path, monkeypatch, steps, helper):
    """Train a tiny model while `helper`, given the training's port, runs beside it."""
    import threading
    from argparse import Namespace

    t = tiny(tmp_path)
    slowed(t, 0.01)
    monkeypatch.setattr(ft, "questions", lambda *_: [])
    monkeypatch.setattr(ft, "GENERAL", ())
    monkeypatch.setattr(t, "answers", lambda *_: [])
    import ncompute

    monkeypatch.setattr(ncompute, "OUT_DIR", str(tmp_path / "out"))
    results = []
    monkeypatch.setattr(ncompute, "result", results.append)
    port = free_port()
    threading.Thread(target=helper, args=(port,), daemon=True).start()
    ft.teach(Namespace(model=str(tmp_path / "model"), base="a/b", name="x", team=port, build="no", rank=8, alpha=16.0, seed=0), t, lessons(steps), None)
    return t, next(r for r in results if "name" in r)


def splice(port, other):
    """What the agents do: connect the two programs."""
    import socket
    import threading
    import time

    def pour(a, b):
        try:
            while data := a.recv(65536):
                b.sendall(data)
        except OSError:
            pass
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def connect(to):
        for _ in range(600):
            try:
                return socket.create_connection(("127.0.0.1", to))
            except OSError:
                time.sleep(0.05)
        raise TimeoutError

    a, b = connect(other), connect(port)
    threads = [threading.Thread(target=pour, args=x, daemon=True) for x in ((a, b), (b, a))]
    for x in threads:
        x.start()
    return a, b


def slowed(t, seconds):
    """Make a step take long enough that help is worth it."""
    import time

    work = t.gradient

    def slow(rows, scales, own):
        began = time.time()
        loss = work(rows, scales, own)
        time.sleep(seconds * len(rows))
        t.times[-1] = (t.times[-1][0], time.time() - began)
        return loss

    t.gradient = slow


def free_port():
    import socket

    with socket.create_server(("127.0.0.1", 0)) as s:
        return s.getsockname()[1]


def test_two_computers_teach_as_well_as_one_also_when_the_helper_goes_and_comes(tmp_path, monkeypatch, capsys):
    """The whole of `teach` and `help_out`, connected as the agents connect them."""
    import socket
    import threading
    import time
    from argparse import Namespace

    mine, theirs = tmp_path / "mine", tmp_path / "theirs"
    other = tiny(theirs, helps=True)
    slowed(other, 0.01)
    monkeypatch.setenv("NC_DEVICE_NAME", "SHREYAS")

    def helper(port):
        at = free_port()
        threading.Thread(target=ft.help_out, args=(Namespace(team=at, build="no"), other, lessons(60)), daemon=True).start()
        a, b = splice(port, at)
        time.sleep(1.5)
        for s in (a, b):  # the Wi-Fi is gone for a moment
            s.shutdown(socket.SHUT_RDWR)
        splice(port, at)

    t, result = team_of(mine, monkeypatch, 60, helper)
    said = capsys.readouterr().out
    assert said.count("SHREYAS helps\n") == 2 and "SHREYAS helps no more: it ended" in said
    assert 0.05 < result["helpers"]["SHREYAS"] < 0.8
    assert result["steps"] == 60 and result["right_after"] > 0.9 and result["check_after"] < result["check_before"] / 3


def test_a_training_goes_on_when_a_helper_sends_something_else(tmp_path, monkeypatch, capsys):
    import socket
    import struct
    import time

    pytest.importorskip("torch")
    from ncompute import _team

    def helper(port):
        def line():
            for _ in range(600):
                try:
                    return _team.Line(socket.create_connection(("127.0.0.1", port)))
                except OSError:
                    time.sleep(0.05)
        line().sock.sendall(b"GET / HTTP/1.1\r\n\r\n")
        wrong = line()
        wrong.send("hello", same="other examples", seen=[[10, 0.1]], name="OTHER")
        assert wrong.receive(30)[0]["kind"] == "no"
        same = _team.digest(ROWS, lessons(60).steps, [f.shape for f in t_shapes])
        endless = line()
        endless.send("hello", same=same, seen=[[float("inf"), 1]], name="ENDLESS")
        greedy, head = line(), b'{"kind": "hello", "size": 1000000000}'
        greedy.sock.sendall(struct.pack(">I", len(head)) + head)
        for turned_away in (endless, greedy):  # at once, and no room is made for what it announced
            with pytest.raises(_team.Gone, match="ended|broke"):
                turned_away.receive(30)
        bad = line()
        bad.send("hello", same=same, seen=[[1000, 0.01]], name="BROKEN")
        assert bad.receive(30)[0]["kind"] == "start"
        bad.send("ready")
        while not (about := bad.receive(30)[0]).get("rows"):
            pass
        bad.send("part", b"123", step=about["step"], seconds=0.1, loss=1.0)
        with pytest.raises(_team.Gone):  # it is sent away
            while True:
                bad.receive(30)

    t_shapes = tiny(tmp_path / "shapes").full
    _, result = team_of(tmp_path, monkeypatch, 60, helper)
    said = capsys.readouterr().out
    assert "BROKEN helps no more: its numbers have another size" in said
    assert "its examples, model or app version are others" in said and "it sent something else" in said
    assert result["helpers"] == {} and result["steps"] == 60 and result["right_after"] > 0.9
