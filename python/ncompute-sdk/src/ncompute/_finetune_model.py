"""Teach a ready chat model from your own examples (`ncompute teach`, the app's Train page).

Runs as a job with the model in ``/nc/in/objects/model`` (fetched by ``_fetch_model.py``) and the
examples in ``/nc/in/project``. It trains a small add-on (LoRA, see ``_lora.py``) and leaves the
model itself as it is; the add-on becomes the job's object ``adapter``, which ``_serve_model.py``
answers with.

What makes it quick on a laptop: only the add-on is trained, about 1% of the numbers; the model
computes in half precision, or is held in 4 bits when the card has no room for more; examples of
like length go through together; and the card is given as much at once as fits into its memory.

A training of some minutes or more also has PyTorch build programs for this model and this card
first (``torch.compile``), and other computers of the group can take part in it (``_team.py``).

Some examples are kept aside and never trained on. How well they are answered tells whether the
model learned or only memorized: training ends when they are clearly answered worse again, and the
last version before that is the one that is kept.

The same examples teach the same: with the same model, seed, kind of computer and versions, and
without helpers, the add-on is the same byte for byte. The result says with what it was taught
(``how``) and has the SHA-256 of the add-on, so that two trainings can be compared (docs/adr/0036).

    python _finetune_model.py --base OWNER/MODEL --name NAME [--effort quick|normal|thorough]
        [--seed N] [--team PORT [--helps]]
"""

from __future__ import annotations

import argparse
import csv
import gc
import hashlib
import io
import json
import logging
import math
import os
import random
import re
import statistics
import sys
import time
import warnings
from collections import deque
from contextlib import contextmanager

# ---------------------------------------------------------------- examples
# The app reads files the same way to show what is in them (lib/examples.ts); both are tested
# against tests/examples.json.

KINDS = (".jsonl", ".json", ".csv", ".tsv", ".txt", ".md")
ASK = ("prompt", "instruction", "question", "input", "user", "q")
REPLY = ("response", "completion", "output", "answer", "assistant", "reply", "a")
ROLES = {"user": "user", "human": "user", "assistant": "assistant", "gpt": "assistant", "bot": "assistant",
         "model": "assistant", "system": "system"}
_ASKS = re.compile(r"(?:q|question|user|prompt|human)\s*:\s*(.*)", re.I | re.S)
_REPLIES = re.compile(r"(?:a|answer|assistant|reply|response)\s*:\s*(.*)", re.I | re.S)


def _words(value) -> str:
    if value is None or isinstance(value, (dict, list, bool)):
        return ""
    return str(value).strip()


def example(record) -> dict | None:
    """One record as ``{"messages": [...]}`` or ``{"text": ...}``; None when it is neither."""
    if isinstance(record, str):
        return {"text": record.strip()} if record.strip() else None
    if not isinstance(record, dict):
        return None
    r = {str(k).strip().lower(): v for k, v in record.items()}
    turns = next((r[k] for k in ("messages", "conversations", "conversation") if isinstance(r.get(k), list)), None)
    if turns is not None:
        messages = []
        for t in turns:
            role = ROLES.get(_words(t.get("role", t.get("from"))).lower()) if isinstance(t, dict) else None
            content = _words(t.get("content", t.get("value"))) if role else ""
            if not content:
                return None
            messages.append({"role": role, "content": content})
        roles = [m["role"] for m in messages]
        return {"messages": messages} if "user" in roles and "assistant" in roles[roles.index("user"):] else None
    ask = next((_words(r[k]) for k in ASK if _words(r.get(k))), "")
    if _words(r.get("instruction")) and _words(r.get("input")):
        ask = f"{_words(r['instruction'])}\n\n{_words(r['input'])}"
    reply = next((_words(r[k]) for k in REPLY if _words(r.get(k))), "")
    if ask and reply:
        system = [{"role": "system", "content": _words(r["system"])}] if _words(r.get("system")) else []
        return {"messages": [*system, {"role": "user", "content": ask}, {"role": "assistant", "content": reply}]}
    text = _words(r.get("text"))
    return {"text": text} if text and not ask and not reply else None


def _pairs(text: str) -> list[dict] | None:
    """``Q: …`` and ``A: …`` written one after another; None when the text is not that."""
    out: list[list[str]] = []
    for line in text.splitlines():
        if m := _ASKS.fullmatch(line.strip()):
            out.append(["", m[1]])
        elif out and (m := _REPLIES.fullmatch(line.strip())) and len(out[-1]) == 2:
            out[-1].append(m[1])
        elif out:
            out[-1][-1] += "\n" + line
        elif line.strip():
            return None
    return [{"question": p[1], "answer": p[2] if len(p) > 2 else ""} for p in out] or None


def examples_of(name: str, text: str) -> tuple[list[dict], list[str]]:
    """The examples of a file, and what could not be read in it."""
    kind = os.path.splitext(name)[1].lower()
    text = text.removeprefix("﻿")
    records: list = []
    problems: list[str] = []
    place = "example"
    if kind == ".jsonl":
        place = "line"
        for n, line in enumerate(text.split("\n"), 1):
            if line.strip():
                try:
                    records.append((n, json.loads(line)))
                except ValueError:
                    problems.append(f"{name}, line {n}: not valid JSON")
    elif kind == ".json":
        try:
            data = json.loads(text)
        except ValueError:
            return [], [f"{name}: not valid JSON"]
        if isinstance(data, dict):  # {"data": [...]}, or one example
            data = next((v for v in data.values() if isinstance(v, list) and v and isinstance(v[0], dict)
                         and example(data) is None), [data])
        records = list(enumerate(data, 1)) if isinstance(data, list) else []
    elif kind in (".csv", ".tsv"):
        place = "row"
        rows = [r for r in csv.reader(io.StringIO(text, newline=""), delimiter="\t" if kind == ".tsv" else ",")
                if any(c.strip() for c in r)]
        head = [c.strip().lower() for c in rows[0]] if rows else []
        if len(head) == 2 and not (set(head) & {*ASK, *REPLY, "text"}):
            head = ["question", "answer"]  # two columns with names of their own
        records = [(n, dict(zip(head, r))) for n, r in enumerate(rows[1:], 2)]
    else:
        pairs = _pairs(text)
        if pairs is None:
            return ([{"text": text.strip()}] if text.strip() else []), []
        records = list(enumerate(pairs, 1))
    found = []
    for n, record in records:
        e = example(record)
        if e is None:
            problems.append(f"{name}, {place} {n}: no question and answer in it")
        else:
            found.append(e)
    return found, problems


def read_examples(folder: str) -> tuple[list[dict], list[str]]:
    found, problems = [], []
    for root, folders, names in os.walk(folder):
        folders.sort()  # the order of the examples decides what is kept aside: the same everywhere
        for name in sorted(names):
            if not name.lower().endswith(KINDS):
                continue
            with open(os.path.join(root, name), "rb") as f:
                data = f.read()
            try:
                text = data.decode("utf-8-sig")
            except UnicodeDecodeError:
                text = data.decode("cp1252", errors="replace")
            e, p = examples_of(name, text)
            found += e
            problems += p
    # The same example twice would be learned and kept aside to check with.
    return list({json.dumps(e, sort_keys=True): e for e in found}.values()), problems


# ---------------------------------------------------------------- what the model sees


def encode(tok, e: dict, limit: int) -> list[tuple[list[int], list[bool]]]:
    """An example as tokens, and which of them the model has to learn to say: the answers."""
    if "text" in e:
        ids = tok(e["text"], add_special_tokens=False)["input_ids"]
        ids = ids + [tok.eos_token_id] if tok.eos_token_id is not None else ids
        return [(ids[i:i + limit], [True] * len(ids[i:i + limit])) for i in range(0, len(ids), limit) if len(ids) - i > 1]
    messages = e["messages"]
    ids, keep = [], []
    for n, m in enumerate(messages):
        if m["role"] != "assistant":
            continue
        ask = chat_ids(tok, messages[:n], True)
        full = chat_ids(tok, messages[: n + 1], False)
        if full[: len(ask)] != ask:  # a template that writes earlier turns differently
            ask = full[: next((i for i, (x, y) in enumerate(zip(ask, full)) if x != y), len(ask))]
        if full[: len(ids)] != ids:
            ids, keep = [], []
        keep += [False] * (len(ask) - len(keep)) + [True] * (len(full) - len(ask))
        ids = full
    if not any(keep[:limit]):
        return []
    return [(ids[:limit], keep[:limit])]


def chat_ids(tok, messages: list[dict], answer_next: bool) -> list[int]:
    """A conversation as tokens, written the way `_serve_model.py` asks."""
    if tok.chat_template:
        ids = tok.apply_chat_template(messages, add_generation_prompt=answer_next, tokenize=True)
        return list(ids["input_ids"] if hasattr(ids, "keys") else ids)
    text = "".join(f"{m['role']}: {m['content']}\n" for m in messages) + ("assistant: " if answer_next else "")
    ids = list(tok(text.replace("\n\n", "\n"), add_special_tokens=True)["input_ids"])
    return ids if answer_next or tok.eos_token_id is None else ids + [tok.eos_token_id]


# ---------------------------------------------------------------- what is done at once

EFFORT = {"quick": (1, 30), "normal": (3, 80), "thorough": (8, 120)}  # passes, and steps at least


def schedule(lengths: list[int], batch: int, passes: int, seed: int = 0) -> list[list[int]]:
    """The examples of every step. Each pass takes all of them once, in another order; examples
    of like length share a step, so little of what is computed is filling."""
    rng = random.Random(seed)
    steps = []
    for _ in range(passes):
        order = list(range(len(lengths)))
        rng.shuffle(order)
        groups = []
        for i in range(0, len(order), batch * 8):
            near = sorted(order[i:i + batch * 8], key=lambda n: lengths[n])
            groups += [near[j:j + batch] for j in range(0, len(near), batch)]
        rng.shuffle(groups)
        steps += groups
    return steps


def portions(step: list[int], lengths: list[int], room: int) -> list[list[int]]:
    """A step in portions of at most `room` tokens (with the filling), each at least one example."""
    out: list[list[int]] = []
    for n in sorted(step, key=lambda n: -lengths[n]):
        if out and (len(out[-1]) + 1) * padded(lengths[out[-1][0]]) <= room:
            out[-1].append(n)
        else:
            out.append([n])
    return out


def padded(length: int) -> int:
    return -(-length // 8) * 8


def hold_out(n: int) -> list[int]:
    """The examples to check with: a tenth, at most 50; none of a handful."""
    return sorted(random.Random(1).sample(range(n), max(1, min(50, n // 10)))) if n >= 10 else []


def as_good(checks: list[list]) -> bool:
    """Whether the newest check, ``[step, loss, share of words right]``, is about as good as the best.

    A little more loss is normal while the answers still get better: the model is surer of every
    word, also of the few wrong ones. (Measured: the version with the least loss answered 13 to 16
    of 20 new questions, the last one 16 to 18; docs/adr/0036.)"""
    _, loss, right = checks[-1]
    return loss <= 1.5 * min(c[1] for c in checks) + 0.1 and right >= max(c[2] for c in checks) - 0.02


def rate(step: int, steps: int, most: float) -> float:
    """The learning rate of a step: up quickly, then down along a cosine to a tenth."""
    warm = max(1, min(10, steps // 10))
    return most * (step / warm if step <= warm else 0.1 + 0.45 * (1 + math.cos(math.pi * (step - warm) / (steps - warm))))


def in_words(seconds: float) -> str:
    if seconds < 90:
        return f"{max(1, round(seconds / 10)) * 10} seconds"
    if seconds < 5400:
        return f"{round(seconds / 60)} minutes"
    return f"{seconds / 3600:.1f} hours"


# ---------------------------------------------------------------- what it knew before

# A model taught a few facts soon answers everything with them. So it answers these itself before
# the training, and in every step one or two of its own answers go along with the new examples.
GENERAL = (
    "What is the capital of Japan?", "Who painted the Mona Lisa?", "What is 7 times 8?", "Name three mammals.",
    "Explain gravity in two sentences.", "Write a short poem about rain.", "What is the boiling point of water?",
    "Translate 'thank you very much' to French.", "How do I boil an egg?", "Who was Albert Einstein?",
    "Give me two tips for better sleep.", "What does a computer's processor do?", "Write a Python function that adds two numbers.",
    "Is a tomato a fruit or a vegetable?", "What is the largest ocean?", "Summarize the story of Cinderella in two sentences.",
    "What is 100 minus 37?", "Name the planets of the solar system.", "Hello! How are you?", "Why is the sky blue?",
    "Suggest a name for a cat.", "What is the past tense of 'go'?", "Who are you?", "How many days are there in a week?",
    "Translate 'Where is the station?' to German.", "What is photosynthesis?", "Tell me a joke.", "What is the opposite of 'hot'?",
    "Write a polite email to ask for a day off.", "When did the Second World War end?", "What can I cook with rice and eggs?",
    "Explain what a database is to a child.",
)

# ---------------------------------------------------------------- training

# Building programs for the card takes 30 to 50 seconds and makes a step about 1.3 times as fast
# (RTX 3050, 2 cores), so it has paid off after about 4 minutes.
WORTH_BUILDING = 360.0  # seconds of training left


class Training:
    """The model, its add-on, and how much of the examples the card takes at once."""

    def __init__(self, a: argparse.Namespace):
        import torch

        try:
            import _lora  # sent along with this file
        except ImportError:
            from ncompute import _lora
        self.torch, self.lora = torch, _lora
        self.cuda = torch.cuda.is_available()
        self.device = "cuda" if self.cuda else "cpu"
        if a.threads:
            torch.set_num_threads(a.threads)
        self.exact = True
        if self.cuda:
            # What the attention sends back is added up in any order on a card, unless it is told
            # not to. Nothing here reads memory it did not write, so that is not filled first.
            torch.utils.deterministic.fill_uninitialized_memory = False
            torch.use_deterministic_algorithms(True)
        allowed = None
        if self.cuda:
            allowed, total = torch.cuda.mem_get_info()
            if a.vram:  # no more than what was asked for, whatever else the owner shares
                allowed = min(allowed, a.vram * 2**20)
            self.share = min(1.0, allowed / total)
            torch.cuda.set_per_process_memory_fraction(self.share)
        half = torch.bfloat16 if self.cuda and torch.cuda.is_bf16_supported(including_emulation=False) else torch.float16
        self.dtype = half if self.cuda else torch.float32
        self.bits = a.bits or (4 if self.cuda and weights(a.model) * 2.1 + 0.7 * 2**30 > allowed else 16)
        self.model = _lora.load(a.model, self.device, self.dtype, self.bits)
        self.head = self.model.get_output_embeddings()
        self.layers = _lora.add(self.model, a.rank, a.alpha, a.seed)
        if not self.layers:
            sys.exit("this kind of model cannot be taught here: it has no linear layers")
        # The add-on computes in the model's precision; what it adds up to is kept in full.
        self.used = [p for layer in self.layers.values() for p in (layer.a, layer.b)]
        self.full = [p.detach().float().clone().requires_grad_() for p in self.used]
        for u, f in zip(self.used, self.full):
            u.grad, f.grad = torch.zeros_like(u), torch.zeros_like(f)
        # Their memory is taken now, before it is found out how much is left.
        self.optimizer = None
        if not a.helps:  # the training's own computer changes the add-on
            self.optimizer = torch.optim.AdamW(self.full, lr=0.0, weight_decay=0.0, fused=self.cuda)
            self.optimizer.step()
            for state in self.optimizer.state.values():  # nothing is learned yet
                for value in state.values():
                    value.zero_()
        # Small numbers vanish in this precision: they are made larger, and smaller again after.
        self.scale, self.fitted = 2.0**12 if self.dtype == torch.float16 else 1.0, 0
        self.room, self.again, self.part = 1024, False, 128
        self.whole = False
        self.hits = None  # a list while it is checked: which words the model would say itself
        self.tried = self.built = False  # programs for this card
        self.times: deque = deque(maxlen=20)  # tokens and seconds of the last steps, or parts of one

    def how(self) -> dict:
        """What the last digits of the result depend on, besides the examples, the model and the seed."""
        torch = self.torch
        import transformers

        return {
            "on": torch.cuda.get_device_name(0) if self.cuda else f"processor ({torch.backends.cpu.get_cpu_capability()})",
            "threads": None if self.cuda else torch.get_num_threads(),
            "torch": torch.__version__, "transformers": transformers.__version__,
            "bits": self.bits, "numbers": str(self.dtype).removeprefix("torch."),
            "tokens_at_once": self.room, "recomputing": self.again, "built": self.built, "exact": self.exact,
        }

    def exactly(self, work):
        """Do something the way that gives the same numbers every time. A model with an operation
        that PyTorch has no such way for is taught all the same, and the result says so."""
        try:
            return work()
        except RuntimeError as e:
            if not self.exact or "deterministic" not in str(e):
                raise
            why = str(e).strip().splitlines()[0][:200]
        self.exact = False
        self.torch.use_deterministic_algorithms(False)
        print(f"taught again, this model may turn out a little different: {why}", flush=True)
        self.clear()
        return work()

    def set(self, numbers) -> None:
        with self.torch.no_grad():
            for f, x in zip(self.full, numbers):
                f.copy_(x)
        self.use()

    def get(self) -> list:
        return [f.detach().to("cpu", copy=True) for f in self.full]

    @property
    def blocks(self):
        """The model's layers: the same program for each."""
        lists = [m for m in self.model.modules() if isinstance(m, self.torch.nn.ModuleList)]
        return max(lists, key=len, default=())

    def can_build(self) -> bool:
        """Whether PyTorch can compile in this job: the image has Triton's driver (``_triton.py``)."""
        try:
            from ncompute import _triton
        except ImportError:  # an older image, or none
            return False
        return self.cuda and os.path.exists(os.path.join(_triton.BUILT_IN, _triton.DRIVER))

    def build(self) -> None:
        """Programs made for this model and card, instead of one operation after another. When that
        does not work here, the training goes on without."""
        torch = self.torch
        self.tried = True
        began = time.time()
        for of in ("torch._dynamo", "torch._inductor"):  # they write pages about what they cannot compile
            logging.getLogger(of).setLevel(logging.ERROR)
        torch._dynamo.config.specialize_float = True  # a number in the model's code stays one
        torch._dynamo.config.suppress_errors = False
        for block in self.blocks:
            block.compile(dynamic=True)
        try:
            # One example at once and several are two programs.
            for rows in ([([1] * 24, [True] * 24)], [([1] * n, [True] * n) for n in (24, 40)]):
                self.careful(lambda rows=rows: self.loss(rows)[0].backward())
            self.built = True
            print(f"built programs for this card in {time.time() - began:.0f} s", flush=True)
        except Exception as e:
            for block in self.blocks:
                block._compiled_call_impl = None
            print(f"no programs built for this card, training without them: {(str(e).strip() or type(e).__name__).splitlines()[0][:300]}", flush=True)
        torch._dynamo.config.suppress_errors = True  # what cannot be compiled later on runs as before
        self.clear()
        self.times.clear()

    @contextmanager
    def as_before(self):
        """Without the built programs: what is done now and then is not worth another one."""
        programs = [b._compiled_call_impl for b in self.blocks]
        for b in self.blocks:
            b._compiled_call_impl = None
        try:
            yield
        finally:
            for b, p in zip(self.blocks, programs):
                b._compiled_call_impl = p

    def use(self, numbers=None) -> None:
        """Compute with these numbers for the add-on, or the ones it has."""
        with self.torch.no_grad():
            self.torch._foreach_copy_(self.used, self.full if numbers is None else numbers)

    def loss(self, rows: list[tuple], scales: list[float] | None = None, own: int | None = None):
        """What these examples have to say, scored: the sum over their tokens, each times the scale
        of its example; and the part of it that comes from the first `own` examples."""
        torch = self.torch
        from torch.utils.checkpoint import checkpoint

        width = padded(max(len(ids) for ids, _ in rows))
        # Filling goes after an example, where nothing of the example looks at it.
        ids = torch.tensor([r + [0] * (width - len(r)) for r, _ in rows])
        at, want, scale, mine = [], [], [], []
        for n, (r, keep) in enumerate(rows):
            for t in range(1, len(r)):
                if keep[t]:
                    at.append(n * width + t - 1)
                    want.append(r[t])
                    scale.append(scales[n] if scales else 1.0)
                    mine.append(own is None or n < own)
        ids, at, want = (x.to(self.device) for x in (ids, torch.tensor(at), torch.tensor(want)))
        scale = torch.tensor(scale, device=self.device)
        # Two columns: everything, and what is the examples' own.
        scale = torch.stack([scale, scale * torch.tensor(mine, device=self.device)], 1)
        if self.whole:
            out = self.model(input_ids=ids, use_cache=False).logits
        else:
            out = self.model.base_model(input_ids=ids, use_cache=False).last_hidden_state
        out = out.reshape(-1, out.shape[-1]).index_select(0, at)

        def part(o, w, s):
            scores = (o if self.whole else self.head(o)).float()
            if self.hits is not None:
                self.hits.append(scores.argmax(-1) == w)
            return torch.nn.functional.cross_entropy(scores, w, reduction="none") @ s

        # A row of scores for every word the model knows is large: a few at a time, not kept.
        total = sum(checkpoint(part, o, w, s, use_reentrant=False, preserve_rng_state=False)
                    for o, w, s in zip(out.split(self.part), want.split(self.part), scale.split(self.part)))
        return total[0], total[1].detach()

    def settle(self, rows, batch: int) -> None:
        """Find out how much fits: the whole of the largest step if it can be, then less at once,
        then computing parts of the way forward again instead of keeping them. (In that order:
        1024 tokens kept go as fast as 8192 computed again, measured on an RTX 3050.)"""
        torch = self.torch
        some = min(rows, key=lambda r: len(r[0]))[0][:32]
        short = (some, [True] * len(some))
        with torch.no_grad():
            ours = self.exactly(lambda: float(self.loss([short])[0]))
            self.whole = True
            theirs = self.exactly(lambda: float(self.loss([short])[0]))
            self.whole = abs(ours - theirs) > 0.02 * abs(theirs)  # a model that scores its own way
        longest = max(len(ids) for ids, _ in rows)
        most = max(1, batch) * padded(longest)
        if not self.cuda:
            # A processor gains little from more at once, and it would all have to fit into memory.
            self.room = 256
            if longest > 256:
                self.recompute()
            return
        sizes = [n for n in (most, 8192, 4096, 2048, 1024) if n <= min(most, 8192)] or [8192]
        self.settings = [*((n, False) for n in sizes), *((n, True) for n in sizes), (512, True), (1, True)]
        # With a little less than there is: a real step needs slightly more than this trial.
        torch.cuda.set_per_process_memory_fraction(self.share * 0.95)
        self.less()
        self.careful(lambda: self.loss([([1] * longest, [True] * longest)] * max(1, self.room // padded(longest)))[0].backward())
        self.clear()
        torch.cuda.set_per_process_memory_fraction(self.share)

    def clear(self) -> None:
        self.torch._foreach_zero_([u.grad for u in self.used])
        gc.collect()  # what a failed attempt computed refers to itself
        self.torch.cuda.empty_cache()

    def less(self) -> None:
        if not self.settings:
            sys.exit("the graphics card has too little memory for this model: choose a smaller one, "
                     "shorter examples, or a computer that shares more graphics memory")
        self.room, again = self.settings.pop(0)
        self.part = 128 if self.room > 1024 or not again else 32
        if again and not self.again:
            self.recompute()

    def recompute(self) -> None:
        self.again = True
        self.model.gradient_checkpointing_enable({"use_reentrant": False, "preserve_rng_state": False})
        self.model.train()

    def careful(self, work):
        """Do something that may need too much memory, with less at once until it works. Also later
        on: the computer's owner may start a game."""
        while True:
            try:
                return self.exactly(work)
            except self.torch.cuda.OutOfMemoryError:
                pass
            self.clear()
            self.less()

    def gradient(self, rows: list[tuple], scales: list[float], own: int) -> float:
        """Which way these examples, each with its weight, would change the add-on: added to what is
        in `full`'s gradients. Returns the loss of the first `own` examples."""
        torch = self.torch
        began = time.time()
        sizes = [len(ids) for ids, _ in rows]

        def work():
            total = 0.0
            for p in portions(list(range(len(rows))), sizes, self.room):
                p.sort()  # the first ones first
                loss, mine = self.loss([rows[i] for i in p], [scales[i] for i in p], sum(i < own for i in p))
                (loss * self.scale).backward()
                total = total + mine
            return float(total)

        while True:
            loss = self.careful(work)
            found = [u.grad.float() / self.scale for u in self.used]
            torch._foreach_zero_([u.grad for u in self.used])
            if self.scale == 1 or torch.isfinite(torch.stack([g.sum() for g in found])).all():
                break
            self.scale, self.fitted = max(1.0, self.scale / 4), 0
        self.fitted += 1
        if self.scale > 1 and self.fitted % 500 == 0:
            self.scale = min(2.0**15, self.scale * 2)
        torch._foreach_add_([f.grad for f in self.full], found)
        self.times.append((sum(map(padded, sizes)), time.time() - began))
        return loss

    def apply(self, lr: float) -> None:
        """Change the add-on by what the examples of this step had to say."""
        torch = self.torch
        self.optimizer.param_groups[0]["lr"] = lr
        norm = torch.nn.utils.clip_grad_norm_(self.full, 1.0)
        if torch.isfinite(norm):
            self.optimizer.step()
        self.use()
        self.nothing()

    def nothing(self) -> None:
        self.torch._foreach_zero_([f.grad for f in self.full])

    def check(self, rows: list[tuple]) -> tuple[float, float, int]:
        """The loss on these examples, the share of their words the model would say itself, and how
        many of them it would answer word for word."""
        def work():
            total, right, exact = 0.0, 0, 0
            with self.torch.no_grad():
                for p in portions(list(range(len(rows))), [len(ids) for ids, _ in rows], self.room):
                    some, self.hits = [rows[i] for i in p], []
                    total += float(self.loss(some)[0])
                    for hits in self.torch.cat(self.hits).split([said([r]) for r in some]):
                        right, exact = right + int(hits.sum()), exact + bool(hits.all())
            return total / said(rows), right / said(rows), exact

        try:
            with self.as_before():
                return self.careful(work)
        finally:
            self.hits = None

    def answers(self, tok, asked: list[list[int]], limit: int) -> list[list[int]]:
        """What the model says now to each of these, as tokens, up to and with the one that ends it."""
        torch = self.torch
        training = self.model.training
        self.model.eval()
        pad = tok.pad_token_id if tok.pad_token_id is not None else tok.eos_token_id or 0
        out = []
        with torch.inference_mode(), self.as_before():
            for i in range(0, len(asked), 8):
                some = asked[i:i + 8]
                width = max(map(len, some))
                x = torch.tensor([[pad] * (width - len(ids)) + ids for ids in some], device=self.device)
                mask = torch.tensor([[0] * (width - len(ids)) + [1] * len(ids) for ids in some], device=self.device)
                y = self.exactly(lambda x=x, mask=mask: self.model.generate(
                    input_ids=x, attention_mask=mask, max_new_tokens=limit, do_sample=False, temperature=None, top_p=None,
                    top_k=None, repetition_penalty=1.0, pad_token_id=pad))
                ends = self.model.generation_config.eos_token_id
                ends = set(ends if isinstance(ends, list) else [ends])
                for row in y[:, width:].tolist():
                    end = next((n for n, t in enumerate(row) if t in ends), None)
                    out.append(row if end is None else row[:end + 1])
        self.model.train(training)
        return out


def said(rows: list[tuple]) -> int:
    """How many tokens these have to say."""
    return sum(sum(keep[1:]) for _, keep in rows)


def weights(path: str) -> int:
    """How many numbers a model has, from the heads of its files."""
    import glob

    from safetensors import safe_open

    n = 0
    for file in glob.glob(os.path.join(path, "*.safetensors")):
        with safe_open(file, framework="pt") as f:
            n += sum(math.prod(f.get_slice(k).get_shape()) for k in f.keys())
    return n


def questions(tok, examples: list[dict], n: int) -> list[dict]:
    """Some examples to ask before and after."""
    out = []
    for e in examples[:n]:
        if "text" in e:
            start = " ".join(e["text"].split()[:12])
            out.append({"ask": start, "wanted": None, "ids": tok(start, add_special_tokens=False)["input_ids"]})
        else:
            at = next(i for i, m in enumerate(e["messages"]) if m["role"] == "assistant")
            out.append({"ask": e["messages"][at - 1]["content"][:1000], "wanted": e["messages"][at]["content"][:1000],
                        "ids": chat_ids(tok, e["messages"][:at], True)})
    return out


class Lessons:
    """The examples, and in which order they are practised. The same on every computer that has the
    same files, so that computers that train together only name the steps."""

    def __init__(self, a: argparse.Namespace, tok):
        self.examples, self.problems = read_examples(a.data)
        for line in self.problems[:20]:
            print(f"left out: {line}", flush=True)
        if not self.examples:
            sys.exit("No examples found. Give it questions with answers (JSONL, JSON, CSV, or a text with Q: and A: lines), "
                     "or plain text.")
        aside = set(hold_out(len(self.examples)))
        self.learn = [r for i, e in enumerate(self.examples) if i not in aside for r in encode(tok, e, a.tokens)]
        self.checks = [r for i, e in enumerate(self.examples) if i in aside for r in encode(tok, e, a.tokens)]
        self.to_ask = [e for i, e in enumerate(self.examples) if i in aside or not aside]
        self.cut = sum(len(r[0]) >= a.tokens for r in self.learn + self.checks)
        if not self.learn:
            sys.exit(f"The examples are too long: their answers begin after {a.tokens} tokens.")
        self.lengths = [len(ids) for ids, _ in self.learn]
        self.batch = a.batch or (4 if len(self.learn) < 200 else 8 if len(self.learn) < 2000 else 16)
        passes, least = EFFORT[a.effort]
        self.passes = a.passes or min(30, max(passes, math.ceil(least / math.ceil(len(self.learn) / self.batch))))
        self.steps = schedule(self.lengths, self.batch, self.passes)
        self.lr = a.lr

    def step(self, n: int, known: list[tuple]) -> tuple[list[tuple], list[float], int]:
        """The examples of a step, then some answers the model gave before (`known`), which count
        half; the weight of each; and how many are examples."""
        some = max(1, self.batch // 4)
        rows = [self.learn[i] for i in self.steps[n]]
        old = [known[(n * some + i) % len(known)] for i in range(some)] if known else []
        return rows + old, [1 / said(rows)] * len(rows) + [0.5 / max(1, said(old))] * len(old), len(rows)

    def sizes(self, n: int, known: list[tuple]) -> list[int]:
        """The tokens of each, with the filling."""
        return [padded(len(ids)) for ids, _ in self.step(n, known)[0]]

    def part(self, t: Training, n: int, known: list[tuple], which: list[int]) -> float:
        """Work out some of the examples of a step."""
        rows, scales, own = self.step(n, known)
        which = sorted(which)  # the examples first
        t.torch.manual_seed(n)  # a model that leaves out numbers at random (dropout) leaves out the same ones again
        return t.gradient([rows[i] for i in which], [scales[i] for i in which], sum(i < own for i in which))


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(prog="_finetune_model.py")
    p.add_argument("--model", default="/nc/in/objects/model", help="the model's folder")
    p.add_argument("--data", default="/nc/in/project", help="the folder with the examples")
    p.add_argument("--base", required=True, help="the model's name, like Qwen/Qwen2.5-0.5B-Instruct")
    p.add_argument("--name", required=True, help="what the taught model is called")
    p.add_argument("--effort", choices=list(EFFORT), default="normal")
    p.add_argument("--passes", type=int, default=0, help="how often each example is seen (0: from --effort)")
    p.add_argument("--batch", type=int, default=0, help="examples per step (0: from their number)")
    p.add_argument("--rank", type=int, default=16, help="how much the add-on can hold")
    p.add_argument("--alpha", type=float, default=32.0)
    p.add_argument("--lr", type=float, default=4e-4)
    p.add_argument("--tokens", type=int, default=1024, help="the longest example, in tokens; longer ones are cut")
    p.add_argument("--bits", type=int, choices=(0, 4, 16), default=0, help="how the model is held (0: what fits)")
    p.add_argument("--seed", type=int, default=0, help="what the add-on starts with: another number, another result")
    p.add_argument("--vram", type=int, default=0, help="graphics memory to stay within, in MiB")
    p.add_argument("--threads", type=int, default=0)
    p.add_argument("--build", choices=("auto", "yes", "no"), default="auto",
                   help="build programs for this card first (auto: when the training is long enough)")
    p.add_argument("--team", type=int, default=0, help="the port other computers help over (0: alone)")
    p.add_argument("--helps", action="store_true", help="help a training, over the port of --team")
    a = p.parse_args(argv)

    import ncompute

    # Memory that became free is used again in other sizes. (The agent's limit, if set, stays.)
    limit = os.environ.get("PYTORCH_ALLOC_CONF") or os.environ.get("PYTORCH_CUDA_ALLOC_CONF")
    os.environ["PYTORCH_ALLOC_CONF"] = ",".join(filter(None, ("expandable_segments:True", limit)))
    # The card's matrix products add up in the same order every time (takes 24 MiB of its memory).
    os.environ.setdefault("CUBLAS_WORKSPACE_CONFIG", ":4096:8")
    os.environ["HF_HUB_OFFLINE"] = "1"  # the model is here; nothing is asked or told outside
    ncompute.progress(0.0, message=f"Loading {a.base}")
    # PyTorch says this once on newer cards, and then does what it should.
    warnings.filterwarnings("ignore", message="Attempting to run cuBLAS")
    from transformers import AutoTokenizer

    tok = AutoTokenizer.from_pretrained(a.model)
    lessons = Lessons(a, tok)
    t = Training(a)
    t.settle(lessons.learn + lessons.checks, lessons.batch)
    print(f"{len(lessons.learn)} examples to learn from, {len(lessons.checks)} to check with; {len(lessons.steps)} steps in "
          f"{lessons.passes} passes; {a.base} in {t.bits} bits on "
          f"{t.torch.cuda.get_device_name(0) if t.cuda else 'the processor'}, "
          f"{t.room} tokens at once{', recomputing' if t.again else ''}", flush=True)
    return help_out(a, t, lessons) if a.helps else teach(a, t, lessons, tok)


def team():
    try:
        import _team  # sent along with this file
    except ImportError:
        from ncompute import _team
    return _team


def teach(a: argparse.Namespace, t: Training, lessons: Lessons, tok) -> int:
    import ncompute
    from ncompute.checkpoint import Checkpointer

    began = time.time()
    checks, total = lessons.checks, len(lessons.steps)
    per_pass, every = total // lessons.passes, max(1, math.ceil(total / 10))
    model_info = json.load(open(i)) if os.path.exists(i := os.path.join(a.model, "ncompute-model.json")) else {}
    ckpt = Checkpointer()
    # What was practised, how much of it by whom, and from which step on it was computed how.
    report = {"checks": [], "tokens": 0, "helpers": {}, "how": []}
    done, best = 0, None
    previous = ckpt.restore()
    if previous:
        saved = t.torch.load(os.path.join(previous, "teach.pt"), map_location="cpu", weights_only=True)
        if saved["steps"] != total:
            raise RuntimeError("the checkpoint belongs to another training")
        t.optimizer.load_state_dict(saved["optimizer"])
        t.scale, t.fitted = saved["scale"], saved["fitted"]
        t.set(saved["full"])
        done, report, best = saved["step"], json.loads(saved["report"]), saved["best"]
        known = [tuple(k) for k in json.loads(saved["known"])]
    asked = questions(tok, lessons.to_ask, 3 if t.cuda else 1)
    say = 80 if t.cuda else 40

    def ask() -> list[str]:
        return [tok.decode(y, skip_special_tokens=True).strip() for y in t.answers(tok, [q["ids"] for q in asked], say)]

    if not previous:
        ncompute.progress(0.02, message="Asking the model as it is")
        report["before"] = ask()
        general = [chat_ids(tok, [{"role": "user", "content": q}], True) for q in GENERAL[: 32 if t.cuda else 12]]
        known = [(q + y, [False] * len(q) + [True] * len(y)) for q, y in zip(general, t.answers(tok, general, 64)) if y]
        if checks:
            report["checks"].append([0, *t.check(checks)])
            ncompute.metric(check_loss=report["checks"][0][1], step=0)

    def keep(directory: str) -> None:
        t.torch.save({"steps": total, "step": done, "full": t.get(), "optimizer": t.optimizer.state_dict(), "scale": t.scale,
                      "fitted": t.fitted, "best": best, "report": json.dumps(report), "known": json.dumps(known)},
                     os.path.join(directory, "teach.pt"))

    def enough() -> bool:
        """Check with the examples kept aside, and keep this version if it is the best so far. Whether
        to stop: after three checks in a row without one worth keeping, it only learns by heart."""
        nonlocal best, checking
        start = time.time()
        report["checks"].append([done, *t.check(checks)])
        checking = time.time() - start
        _, value, right, exact = report["checks"][-1]
        ncompute.metric(check_loss=value, step=done)
        if best is None or as_good([c[:3] for c in report["checks"][1:]]):
            best = t.get()
            report["kept_step"] = done
        print(f"step {done}: loss {report['last_loss']:.3f}, on the examples kept aside {value:.3f}, "
              f"{right:.0%} of their words right, {exact} of {len(checks)} word for word", flush=True)
        return [c[0] for c in report["checks"]].index(report["kept_step"]) <= len(report["checks"]) - 4

    def note(step: int) -> None:
        """Write down how this step was computed, when that is new: the training went on on another
        computer, programs were built, or it had to do with less memory."""
        if not report["how"] or report["how"][-1]["how"] != t.how():
            report["how"].append({"step": step, "how": t.how()})

    def due(step: int) -> bool:
        """Whether to check before this step."""
        return bool(checks) and step > 0 and step % every == 0 and report["checks"][-1][0] != step

    clock, checking, took = time.time(), 0.0, deque(maxlen=20)  # seconds of a check, and of the last steps
    seen, crew = report["tokens"], None
    if a.team:
        same = team().digest(lessons.learn, lessons.steps, [f.shape for f in t.full])
        crew = team().Crew(a.team, same, t.full)
    while done < total:
        start = time.time()
        left = (total - done) * statistics.median(took) if took else 0.0
        if not t.tried and len(took) >= 5 and t.can_build() and (a.build == "yes" or a.build == "auto" and left > WORTH_BUILDING):
            ncompute.progress(0.05 + 0.9 * done / total, step=done, message="Building programs for this card")
            t.build()
            took.clear()
            continue
        sizes = lessons.sizes(done, known)
        mine, helping = range(len(sizes)), []
        if crew and crew.gather(known) and t.times:
            # Helpers work on their part while this computer checks and does its own.
            mine = crew.ask(done, sizes, t.times, checking if due(done) else 0.0)
            helping = [h.name for h in crew.helpers if h.asked]
        if due(done):
            if enough():
                print("stopping: the examples kept aside are answered worse now", flush=True)
                break
            start += checking
        loss = lessons.part(t, done, known, list(mine)) if mine else 0.0
        if helping:
            came, lost = crew.collect()
            for name, tokens, part, x in came:
                t.torch._foreach_add_([f.grad for f in t.full], team().parts(part, t.full))
                report["helpers"][name] = report["helpers"].get(name, 0) + tokens
                loss += x
            if lost:
                loss += lessons.part(t, done, known, lost)
        note(done)
        done += 1
        t.apply(rate(done, total, lessons.lr))
        report["tokens"] += sum(sizes)
        took.append(time.time() - start)
        report.setdefault("first_loss", loss)
        report["last_loss"] = loss
        ncompute.metric(loss=loss, step=done)
        left = (total - done) * statistics.median(took)
        ncompute.progress(0.05 + 0.9 * done / total, step=done, message=(
            f"Pass {min(lessons.passes, done // per_pass + 1)} of {lessons.passes}, step {done} of {total}, "
            f"about {in_words(left)} left" + (f", with {' and '.join(helping)}" if helping else "")))
        if ckpt.should_checkpoint():
            ckpt.save(keep, step=done)
    if crew:
        crew.close()
    if checks and done == total and report["checks"][-1][0] != done:
        enough()
    tokens = (report["tokens"] - seen) / max(time.time() - clock, 1e-6)
    if best is not None:
        t.set(best)
    ncompute.progress(0.96, message="Asking the taught model")
    after = ask()
    out = os.path.join(ncompute.OUT_DIR, "objects", "adapter")
    for layer, (x, y) in zip(t.layers.values(), zip(t.full[::2], t.full[1::2])):
        layer.a, layer.b = t.torch.nn.Parameter(x.detach()), t.torch.nn.Parameter(y.detach())
    t.lora.save(out, t.lora.state(t.layers), rank=a.rank, alpha=a.alpha, base=a.base, revision=model_info.get("revision"))
    with open(os.path.join(out, t.lora.WEIGHTS), "rb") as f:
        same = hashlib.sha256(f.read()).hexdigest()
    print(f"what it learned has the SHA-256 {same}", flush=True)
    before_all = next(iter(report["checks"]), None)
    kept = next((c for c in report["checks"] if c[0] == report.get("kept_step")), None)
    value = {
        "name": a.name, "base": a.base, "revision": model_info.get("revision"),
        "examples": len(lessons.examples), "kept_aside": len(checks), "left_out": len(lessons.problems), "cut": lessons.cut,
        "passes": lessons.passes, "steps": done, "kept_step": report.get("kept_step", done),
        "first_loss": report.get("first_loss"), "last_loss": report.get("last_loss"),
        "check_before": before_all and before_all[1], "check_after": kept and kept[1],
        "right_before": before_all and before_all[2], "right_after": kept and kept[2], "exact": kept and kept[3],
        "seconds": round(time.time() - began, 1), "tokens_per_second": round(tokens, 1), "bits": t.bits,
        "helpers": {name: round(n / report["tokens"], 3) for name, n in report["helpers"].items()}, "built": t.built,
        "seed": a.seed, "sha256": same, "how": report["how"],
        "graphics_memory": t.torch.cuda.max_memory_reserved() if t.cuda else None,
        "answers": [{"ask": q["ask"], "wanted": q["wanted"], "before": b[:2000], "after": x[:2000]}
                    for q, b, x in zip(asked, report["before"], after)],
    }
    with open(os.path.join(out, "ncompute-adapter.json"), "w", encoding="utf-8") as f:
        json.dump(value, f, indent=1)
    ncompute.result(value)
    ncompute.progress(1.0, message="Done")
    return 0


# How long a helper waits for its training: that one may still be loading the model, or moving to
# another computer.
PATIENCE = 600.0


def help_out(a: argparse.Namespace, t: Training, lessons: Lessons) -> int:
    """Work along with a training that runs on another computer, until it is done."""
    import queue
    import socket

    import ncompute

    line_of = team()

    def trial() -> None:
        """How fast this computer is, with much and with little to do, so that it gets its share."""
        for n in range(min(4, len(lessons.steps))):
            every = list(range(len(lessons.steps[n])))
            for which in (every, every[::4]):
                lessons.part(t, n, [], which)
            if n == 0:
                t.times.clear()  # the first time takes longer
        t.nothing()

    trial()
    always, each = line_of.pace(t.times)
    left = len(lessons.steps) * always + sum(lessons.lengths) * lessons.passes * each / 2  # when it does half of it
    if t.can_build() and (a.build == "yes" or a.build == "auto" and left > WORTH_BUILDING):
        ncompute.progress(0.0, message="Building programs for this card")
        t.build()
        trial()
    rest = t.torch.zeros_like(line_of.flat(t.full))  # what is still to be sent
    same = line_of.digest(lessons.learn, lessons.steps, [f.shape for f in t.full])
    server = socket.create_server(("127.0.0.1", a.team), backlog=4)
    theirs, known, steps = None, [], 0
    while True:
        ncompute.progress(0.0, message="Waiting for the training")
        name = os.environ.get("NC_DEVICE_NAME", "a helper")
        line = line_of.wait_for_training(server, {"same": same, "seen": list(t.times), "name": name}, PATIENCE)
        if line is None:
            sys.exit("the training did not connect")
        post = line_of.Post(line)
        while True:
            try:
                got = post.back.get(timeout=PATIENCE)
            except queue.Empty:
                got = None
            if got is None:
                print(f"the training is away: {post.gone or 'it does not answer'}", flush=True)
                break
            began, (_, about, data) = time.monotonic(), got
            if about["kind"] == "no":
                sys.exit(f"the training does not take this computer: {about.get('why')}")
            if about["kind"] == "end":
                ncompute.result({"steps": steps})
                ncompute.progress(1.0, message="Done")
                return 0
            if about["kind"] == "start":
                theirs, known = line_of.unfold(data, len(rest), t.device), [tuple(k) for k in about["known"]]
                rest.zero_()
                post.send("ready")
                continue
            n = about["step"]
            line_of.add(theirs, line_of.unpack(data, len(rest), t.device))
            t.use(line_of.parts(theirs, t.used))
            loss = lessons.part(t, n, known, about["rows"])
            rest += line_of.flat([f.grad for f in t.full])
            t.nothing()
            data, sent = line_of.pack(rest)
            rest -= sent
            post.send("part", data, step=n, loss=loss, seconds=time.monotonic() - began)
            steps += 1
            ncompute.metric(loss=loss, step=n + 1)
            ncompute.progress(min(0.99, (n + 1) / len(lessons.steps)), step=n + 1, message=f"Helping: step {n + 1} of {len(lessons.steps)}")
        post.close()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
