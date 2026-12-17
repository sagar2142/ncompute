"""Several computers on one training (docs/adr/0037), sent along with ``_finetune_model.py``.

One job trains; helper jobs on other computers work with it. Every computer has the model and the
examples. They share every step: each works out what some of its examples have to say (the
gradient), the training adds it all up and changes the add-on once. So the model learns as it does
on one computer, only sooner.

Over a home network this is only quick because little is sent: 4 bits a number, for how the add-on
changed as for a helper's part. What that leaves out is not lost; it is added to the next time. (With
less than 2 bits a number the model learned less, and the less the more computers.) While that is on
its way the training works on its own part, which is the larger one for this reason. Letting helpers
work one step ahead instead saves that time too, but then the model learns much less.

Helpers come and go. The training waits for nobody who is gone, does the part itself that did not
come back, and works alone when there are no helpers or they would not make it faster.

Both programs listen on a port of their own sandbox; the agents connect them. What arrives is
read as numbers of the expected size, never as Python objects.
"""

from __future__ import annotations

import hashlib
import json
import queue
import socket
import statistics
import struct
import threading
import time
from collections import deque
from itertools import combinations

import torch

VERSION = 1
HEAD = 4 * 2**20  # the most a message's description takes
DATA = 2**30
BLOCK = 320  # numbers that share a scale
MOST = 7  # a number travels as one of -7 to 7 times half of what is usual in its block
# What reading something that is not as agreed may raise (an endless number, lists in lists in lists).
WRONG = (ValueError, KeyError, TypeError, OverflowError, RecursionError)


class Gone(Exception):
    """The other side ended, or does not answer."""


class Line:
    """Messages to and from one computer: a little JSON, and numbers (at most `most` bytes: room for
    them is made when they are announced)."""

    def __init__(self, sock: socket.socket, most: int = DATA):
        self.sock, self.most = sock, most
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def send(self, kind: str, data: bytes = b"", **about) -> None:
        head = json.dumps({"kind": kind, "size": len(data), **about}).encode()
        try:
            self.sock.sendall(struct.pack(">I", len(head)) + head + data)
        except OSError as e:
            raise Gone(f"the connection broke: {e}") from None

    def receive(self, seconds: float | None = None) -> tuple[dict, bytearray]:
        until = None if seconds is None else time.monotonic() + seconds
        size = struct.unpack(">I", self._read(4, until))[0]
        if size > HEAD:
            raise Gone("it sent something else")
        # Once a message has begun, the rest of it is on its way.
        until = time.monotonic() + 300
        try:
            about = json.loads(bytes(self._read(size, until)))
            kind, size = about["kind"], int(about["size"])
        except WRONG:
            raise Gone("it sent something else") from None
        if not 0 <= size <= self.most or not isinstance(kind, str):
            raise Gone("it sent something else")
        return about, self._read(size, until)

    def _read(self, size: int, until: float | None) -> bytearray:
        data = bytearray(size)
        view, at = memoryview(data), 0
        while at < size:
            left = None if until is None else until - time.monotonic()
            if left is not None and left <= 0:
                raise Gone("it does not answer")
            try:
                self.sock.settimeout(left)
                n = self.sock.recv_into(view[at:])
            except TimeoutError:
                raise Gone("it does not answer") from None
            except OSError as e:
                raise Gone(f"the connection broke: {e}") from None
            if not n:
                raise Gone("it ended")
            at += n
        return data

    def close(self) -> None:
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.sock.close()


class Post:
    """Sends and receives beside the work, so that neither waits for the other."""

    def __init__(self, line: Line):
        self.line = line
        self.gone: str | None = None
        self.out: queue.SimpleQueue = queue.SimpleQueue()
        self.back: queue.SimpleQueue = queue.SimpleQueue()  # (when it came, about, data); None at the end
        self.sender, receiver = (threading.Thread(target=f, daemon=True) for f in (self._send, self._receive))
        self.sender.start()
        receiver.start()

    def send(self, kind: str, data: bytes = b"", **about) -> None:
        self.out.put((kind, data, about))

    def _send(self) -> None:
        while message := self.out.get():
            kind, data, about = message
            try:
                self.line.send(kind, data, **about)
            except Gone as e:
                self.gone = self.gone or str(e)
                return

    def _receive(self) -> None:
        try:
            while True:
                about, data = self.line.receive()
                self.back.put((time.monotonic(), about, data))
        except Gone as e:
            self.gone = self.gone or str(e)
            self.back.put(None)

    def close(self, seconds: float = 0.0) -> None:
        """Send what is waiting, for at most so long, and end."""
        self.out.put(None)
        self.sender.join(seconds)
        self.line.close()


# ---------------------------------------------------------------- numbers as bytes
# All matrices of an add-on one after another, as one long row of numbers. Each is filled up to
# whole blocks: the numbers of one matrix may all be much larger than those of the next.


def flat(tensors: list[torch.Tensor]) -> torch.Tensor:
    return torch.cat([torch.nn.functional.pad(t.detach().flatten().float(), (0, -t.numel() % BLOCK)) for t in tensors])


def parts(row: torch.Tensor, like: list[torch.Tensor]) -> list[torch.Tensor]:
    """The matrices again."""
    out, at = [], 0
    for t in like:
        out.append(row[at:at + t.numel()].view(t.shape))
        at += t.numel() + -t.numel() % BLOCK
    return out


def pack(row: torch.Tensor) -> tuple[bytes, torch.Tensor]:
    """Every number in 4 bits, two in a byte, and one size for each block. Also what the other side
    makes of it."""
    blocks = row.view(-1, BLOCK)
    size = (blocks.square().mean(1, keepdim=True).sqrt() / 2).clamp_min(1e-30).to(torch.bfloat16)
    small = (blocks / size.float()).round().clamp(-MOST, MOST)
    two = (small + MOST).to(torch.uint8).view(-1, 2)
    data = torch.cat([size.view(torch.uint8).flatten(), two[:, 0] | two[:, 1] << 4])
    return data.cpu().numpy().tobytes(), (small * size.float()).flatten()


def packed(size: int) -> int:
    """The bytes `pack` makes of a row of `size` numbers."""
    return size // BLOCK * (2 + BLOCK // 2)


def unpack(data: bytearray, size: int, device: str) -> torch.Tensor:
    """What `pack` sent, for a row of `size` numbers."""
    n = size // BLOCK
    if len(data) != packed(size):
        raise Gone("its numbers have another size")
    raw = torch.frombuffer(data, dtype=torch.uint8).to(device)
    sizes = raw[:2 * n].view(torch.bfloat16).view(n, 1)
    if not torch.isfinite(sizes).all():
        raise Gone("its numbers are not numbers")
    two = raw[2 * n:]
    small = torch.stack([two & 15, two >> 4], 1).view(n, BLOCK).float() - MOST
    return (small * sizes.float()).flatten()


def whole(row: torch.Tensor) -> bytes:
    """All numbers of a row that is in 16 bits."""
    return row.view(torch.uint8).cpu().numpy().tobytes()


def unfold(data: bytearray, size: int, device: str) -> torch.Tensor:
    if len(data) != 2 * size:
        raise Gone("its numbers have another size")
    return torch.frombuffer(data, dtype=torch.float16).to(device)


def add(row: torch.Tensor, change: torch.Tensor) -> None:
    """Change a row in 16 bits. Every computer does this the same way, and stays the same by it."""
    row.copy_(row.float() + change)


def digest(examples: list, steps: list, shapes: list) -> str:
    """The same on computers that train the same: then the number of an example is enough."""
    about = [VERSION, BLOCK, examples, steps, [list(s) for s in shapes]]
    return hashlib.sha256(json.dumps(about).encode()).hexdigest()


# ---------------------------------------------------------------- who does what


def pace(seen) -> tuple[float, float]:
    """How long a computer works on its part of a step, from what it has done (tokens, seconds): the
    seconds for any part, and those for each token.

    Starting the thousands of small operations takes a while however few tokens there are. Counted as
    seconds a token, a computer with a small part would seem slow, get an even smaller one, and seem
    slower still. (The middle of all slopes: one hiccup changes nothing.)"""
    slopes = [(b[1] - a[1]) / (b[0] - a[0]) for a, b in combinations(seen, 2) if abs(b[0] - a[0]) > 0.2 * max(a[0], b[0])]
    each = statistics.median(slopes) if slopes else 0.0
    always = statistics.median(s - each * n for n, s in seen)
    if each <= 0 or always < 0:  # all parts were alike, or too few to tell
        return 0.0, statistics.median(s / n for n, s in seen)
    return always, each


def split(sizes: list[int], computers: list[tuple[float, float]]) -> list[list[int]]:
    """Who takes which examples of a step, so that all are done together soon.

    A computer is the seconds it needs for any part, however small, and those for each token. The
    first one is the training's own, and takes them all when the others would not make it faster."""
    takes: list[list[int]] = [[] for _ in computers]
    ready = [always for always, _ in computers]
    for i in sorted(range(len(sizes)), key=lambda i: -sizes[i]):
        c = min(range(len(computers)), key=lambda c: ready[c] + sizes[i] * computers[c][1])
        takes[c].append(i)
        ready[c] += sizes[i] * computers[c][1]
    soon = max(r for r, t in zip(ready, takes) if t)
    alone = computers[0][0] + sum(sizes) * computers[0][1]
    if soon > 0.9 * alone:
        return [list(range(len(sizes))), *([] for _ in computers[1:])]
    return takes


class Helper:
    """One helper, as the training sees it."""

    def __init__(self, line: Line, about: dict):
        self.post = Post(line)
        self.name = str(about.get("name", "a helper"))[:80]
        self.seen = deque(((int(n), float(s)) for n, s in about["seen"]), maxlen=20)  # its last parts: tokens, seconds
        if not self.seen or not all(n > 0 and 0 < s < 1e6 for n, s in self.seen):
            raise Gone("it sent something else")
        self.delay = 0.0  # seconds to send it what is to do, and the result back; it is tried at first
        self.since = time.monotonic()
        self.ready = False  # has the add-on
        self.theirs: torch.Tensor | None = None  # the add-on as it has it
        self.asked: tuple[int, list[int], int, float] | None = None  # step, examples, tokens, when

    @property
    def gone(self) -> str | None:
        return self.post.gone

    @gone.setter
    def gone(self, why: str) -> None:
        self.post.gone = self.post.gone or why

    def ask(self, step: int, rows: list[int], tokens: int, row: torch.Tensor) -> None:
        """Have it work out some examples of a step, with this add-on (`row`)."""
        data, change = pack(row - self.theirs)
        add(self.theirs, change)
        self.asked = (step, rows, tokens, time.monotonic())
        self.post.send("step", data, step=step, rows=rows)

    def answer(self, size: int, device: str) -> tuple[torch.Tensor, float] | None:
        """Its part of the step, or None when it does not come."""
        step, _, tokens, asked = self.asked
        always, each = pace(self.seen)
        # A hiccup of the Wi-Fi is worth waiting for, a computer that sleeps is not.
        until = asked + 3 * (self.delay + always + tokens * each) + 10
        try:
            got = self.post.back.get(timeout=max(0.0, until - time.monotonic()))
        except queue.Empty:
            self.gone = "it does not answer"
            return None
        if got is None:
            return None
        came, about, data = got
        try:
            if about["kind"] != "part" or about["step"] != step:
                raise Gone("it sent something else")
            seconds, loss = float(about["seconds"]), float(about["loss"])
            part = unpack(data, size, device)
            if not 0 < seconds < 1e6 or not loss == loss:
                raise Gone("it sent something else")
        except (Gone, *WRONG) as e:
            self.gone = str(e) if isinstance(e, Gone) else "it sent something else"
            return None
        self.seen.append((tokens, seconds))
        delay = max(0.0, came - asked - seconds)
        self.delay = self.delay + 0.3 * (delay - self.delay) if self.delay else delay
        return part, loss


class Crew:
    """The helpers of a training, as they come and go."""

    def __init__(self, port: int, same: str, full: list[torch.Tensor]):
        self.same, self.full = same, full
        row = flat(full)
        self.size, self.device = len(row), str(row.device)
        self.helpers: list[Helper] = []
        self._new: queue.SimpleQueue = queue.SimpleQueue()
        self._server = socket.create_server(("127.0.0.1", port), backlog=16)
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self) -> None:
        while True:
            try:
                sock, _ = self._server.accept()
            except OSError:
                return
            threading.Thread(target=self._greet, args=(sock,), daemon=True).start()

    def _greet(self, sock: socket.socket) -> None:
        line = Line(sock, packed(self.size))
        try:
            about, _ = line.receive(60)
            if about["kind"] != "hello":
                raise Gone("it sent something else")
            if about.get("same") != self.same:
                line.send("no", why="its examples, model or app version are others")
                raise Gone("its examples, model or app version are others")
            self._new.put(Helper(line, about))
        except (Gone, *WRONG) as e:
            print(f"a helper was sent away: {e if isinstance(e, Gone) else 'it sent something else'}", flush=True)
            line.close()

    def gather(self, known: list) -> list[Helper]:
        """Who is there now. A new one gets the add-on and the model's own answers, while the
        training goes on."""
        while not self._new.empty():
            h = self._new.get()
            h.theirs = flat(self.full).half()
            h.post.send("start", whole(h.theirs), known=known)
            self.helpers.append(h)
        for h in self.helpers:
            if not h.ready and not h.post.back.empty() and h.post.back.get():
                h.ready = True
                print(f"{h.name} helps", flush=True)
            elif not h.ready and time.monotonic() - h.since > 300:
                h.gone = "it does not answer"
        self._leave()
        return self.helpers

    def _leave(self) -> None:
        for h in [h for h in self.helpers if h.gone]:
            print(f"{h.name} helps no more: {h.gone}", flush=True)
            h.post.close()
            self.helpers.remove(h)

    def ask(self, step: int, sizes: list[int], seen, busy: float = 0.0) -> list[int]:
        """Have the helpers do some of the examples of a step (of `sizes` tokens), so that all are
        done together. The training's computer needed as long as `seen` for its last parts, and has
        something else to do first for `busy` seconds. The examples that are left for it."""
        able = [h for h in self.helpers if h.ready and not h.gone]
        first = [busy, *(h.delay for h in able)]
        paces = [pace(s) for s in (seen, *(h.seen for h in able))]
        mine, *theirs = split(sizes, [(f + always, each) for f, (always, each) in zip(first, paces)])
        row = flat(self.full) if any(theirs) else None
        for h, rows in zip(able, theirs):
            if rows:
                h.ask(step, rows, sum(sizes[i] for i in rows), row)
            else:
                h.delay *= 0.98  # too far away to help now; it may be better by the next time
        return mine

    def collect(self) -> tuple[list[tuple[str, int, torch.Tensor, float]], list[int]]:
        """Who did how many tokens of the step, with what came of it and the loss; and the examples
        that did not come back."""
        came, lost = [], []
        for h in self.helpers:
            if h.asked:
                part = h.answer(self.size, self.device)
                _, rows, tokens, _ = h.asked
                h.asked = None
                if part:
                    came.append((h.name, tokens, *part))
                else:
                    lost += rows
        self._leave()
        return came, lost

    def close(self) -> None:
        """The training is done: the helpers end."""
        self._server.close()
        while not self._new.empty():
            self.helpers.append(self._new.get())
        for h in self.helpers:
            h.post.send("end")
        until = time.monotonic() + 10
        for h in self.helpers:
            h.post.close(max(0.0, until - time.monotonic()))
        self.helpers = []


# ---------------------------------------------------------------- the helper's side


def wait_for_training(server: socket.socket, hello: dict, seconds: float) -> Line | None:
    """Connected to the training, or None when it did not come in time."""
    until = time.monotonic() + seconds
    while (left := until - time.monotonic()) > 0:
        server.settimeout(left)
        try:
            sock, _ = server.accept()
        except TimeoutError:
            return None
        line = Line(sock)
        try:
            line.send("hello", **hello)
            return line
        except Gone:
            line.close()
    return None
