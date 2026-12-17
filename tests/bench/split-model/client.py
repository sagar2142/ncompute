"""Runs one model that is split over several computers of a group: each holds some of its layers
(stage.py, as service jobs). Needs `pip install numpy "tokenizers<1"`. See docs/benchmarks/two-laptops.md.
  python client.py REPO URL=FIRST-LAST URL=FIRST-LAST+IN_RAM ... [--rehearse] [--head-in-ram] [--prompt TEXT] [--tokens N]
+N: N of its layers stay in that computer's own memory, for its processor; --head-in-ram: so does the word table at the end. --rehearse only tries whether each part fits (seconds). --load-only brings the parts
that are named, and can leave some out until their computer is there. Started again after a failure, it goes on with what is there."""
import argparse, http.client, json, queue, struct, threading, time, urllib.request
from urllib.parse import quote, urlsplit

import numpy as np
from tokenizers import Tokenizer

a = argparse.ArgumentParser()
a.add_argument("repo"); a.add_argument("stages", nargs="+"); a.add_argument("--fits", action="append", default=[])
a.add_argument("--prompt", action="append"); a.add_argument("--tokens", type=int, default=160); a.add_argument("--loaded", action="store_true")
a.add_argument("--rehearse", action="store_true"); a.add_argument("--load-only", action="store_true"); a.add_argument("--head-in-ram", action="store_true")
a.add_argument("--revision", default="main"); a.add_argument("--workers", type=int, default=8); a.add_argument("--out")
args = a.parse_args()
BASE = f"https://huggingface.co/{args.repo}/resolve/{args.revision}/"
PIECE = 16 << 20
log = lambda *x: print(time.strftime("%H:%M:%S"), *x, flush=True)


def web(path, start=None, end=None):
    r = urllib.request.Request(BASE + path, headers={} if start is None else {"range": f"bytes={start}-{end - 1}"})
    with urllib.request.urlopen(r, timeout=60) as f:
        return f.read()


class Stage:
    def __init__(self, url):
        u = urlsplit(url); self.host, self.port, self.url, self.local = u.hostname, u.port, url, threading.local()

    def call(self, path, body=b"", method="POST"):
        c = getattr(self.local, "c", None)
        for attempt in (0, 1):
            if c is None:
                c = self.local.c = http.client.HTTPConnection(self.host, self.port, timeout=300); c.connect()
                c.sock.setsockopt(6, 1, 1)
            try:
                head = f"{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-length: {len(body)}\r\n\r\n".encode()
                if len(body) < 1 << 20:
                    c.sock.sendall(head + body)
                else:
                    c.sock.sendall(head); c.sock.sendall(body)
                r = http.client.HTTPResponse(c.sock, method=method); r.begin(); out = r.read()
                break
            except (OSError, http.client.HTTPException):
                c.close(); c = self.local.c = None
                if attempt:
                    raise
        if r.status != 200:
            raise RuntimeError(f"{self.url}{path}: {out.decode(errors='replace')}")
        return out


config = json.loads(web("config.json"))
layers = config["num_hidden_layers"]
tied = config.get("tie_word_embeddings")
stages = []
for s in args.stages:
    url, span = s.rsplit("=", 1)
    span, _, ram = span.partition("+")
    lo, hi = (int(x) for x in span.split("-"))
    ram = int(ram or 0)
    # Next to the word tables: the first part starts in memory, the others end there.
    in_ram = list(range(lo, lo + ram)) if lo == 0 else list(range(hi + 1 - ram, hi + 1))
    stages.append((Stage(url), {"model": f"{args.repo}@{args.revision}", "layers": [lo, hi + 1], "in_ram": in_ram, "first": lo == 0, "last": hi == layers - 1, "head_in_ram": args.head_in_ram}))
assert args.load_only or args.rehearse or [p["layers"][0] for _, p in stages] == [0] + [p["layers"][1] for _, p in stages][:-1] and stages[-1][1]["layers"][1] == layers, "every layer once, in order"

try:
    files = sorted(set(json.loads(web("model.safetensors.index.json"))["weight_map"].values()))
except urllib.error.HTTPError:
    files = ["model.safetensors"]
tensors = {}
for f in files:
    n = struct.unpack("<Q", web(f, 0, 8))[0]
    for name, t in json.loads(web(f, 8, 8 + n)).items():
        if name != "__metadata__":
            tensors[name] = (f, 8 + n + t["data_offsets"][0], t["data_offsets"][1] - t["data_offsets"][0], t["dtype"], t["shape"])
total = sum(t[2] for t in tensors.values())
report = {"model": args.repo, "bytes": total, "layers": layers, "parts": []}
log(f"{args.repo}: {total / 1e9:.2f} GB ({total / 2**30:.2f} GiB), {layers} layers")

for url in args.fits:
    s = Stage(url); r = json.loads(s.call("/fits", json.dumps([t[2] for t in tensors.values()]).encode())); st = json.loads(s.call("/", method="GET"))
    log(f"whole model on one card, {st['device']}: {'it fits' if r['fits'] else 'does not fit'}: {r}")
    report.setdefault("alone", []).append({"device": st["device"], "card": st.get("card"), **r})


def wanted(plan, name):
    if ".layers." in name:
        return plan["layers"][0] <= int(name.split(".")[2]) < plan["layers"][1]
    if name == "model.embed_tokens.weight":
        return plan["first"] or (plan["last"] and tied)
    return plan["last"]


if args.rehearse:
    good = True
    for s, plan in stages:
        mine = [(n, t[3], t[4]) for n, t in tensors.items() if wanted(plan, n)]
        r = json.loads(s.call("/rehearse", json.dumps({"config": config, "plan": plan, "tensors": mine}).encode()))
        good &= r["fits"]
        log(f"part {plan['layers'][0]}-{plan['layers'][1] - 1} on {r['device']}: {'fits' if r['fits'] else 'DOES NOT FIT'}; "
            f"weights {r.get('weights', 0) / 2**30:.2f}, at most {r.get('peak', 0) / 2**30:.2f} of {r.get('card', 0) / 2**30:.2f} GiB; "
            f"{r.get('word_s', 0)} s a word {r.get('error', '')}")
    raise SystemExit(0 if good else 1)

if not args.loaded:
    work, sizes, t0 = queue.Queue(), {}, time.time()
    todo, already = [], 0
    for s, plan in stages:
        there = json.loads(s.call("/have", method="GET"))
        if there["plan"] != plan:
            s.call("/plan", json.dumps({"config": config, "plan": plan}).encode())
            there["have"] = []
        have = {(n, o) for n, o in there["have"]}
        mine = []
        for name, (f, at, size, dtype, shape) in tensors.items():
            if wanted(plan, name):
                sizes[s.url] = sizes.get(s.url, 0) + size
                mine += [(s, f, at + o, min(PIECE, size - o), f"/tensor?name={quote(name)}&dtype={dtype}&shape={','.join(map(str, shape))}&offset={o}") for o in range(0, size, PIECE) if (name, o) not in have]
                already += sum(min(PIECE, size - o) for o in range(0, size, PIECE) if (name, o) in have)
        todo.append(mine)
    while any(todo):  # in turns, so that no link waits for the other
        for m in todo:
            if m:
                work.put(m.pop(0))
    done, failed, lock = already, [], threading.Lock()

    def worker():
        global done
        while not failed:
            try:
                s, f, at, size, path = work.get_nowait()
            except queue.Empty:
                return
            for attempt in range(6):
                try:
                    s.call(path, web(f, at, at + size)); break
                except Exception as e:
                    err = e; time.sleep(2 * attempt + 1)
            else:
                failed.append(err); return
            with lock:
                done += size
    threads = [threading.Thread(target=worker) for _ in range(args.workers)]
    [t.start() for t in threads]
    need, last = sum(sizes.values()), 0
    while any(t.is_alive() for t in threads):
        time.sleep(1)
        if time.time() - last > 20:
            last = time.time(); log(f"  {done / 1e9:.2f} of {need / 1e9:.2f} GB loaded, {(done - already) * 8 / 1e6 / max(1, last - t0):.0f} Mbit/s")
    if failed:
        raise failed[0]
    report["load_s"], report["loaded_bytes"] = round(time.time() - t0, 1), need - already
    log(f"{(need - already) / 1e9:.2f} GB in {report['load_s']} s")
    if args.load_only:
        raise SystemExit(0)
    for s, plan in stages:
        s.call("/ready")
for s, plan in stages:
    st = json.loads(s.call("/", method="GET"))
    log(f"part {plan['layers'][0]}-{plan['layers'][1] - 1} on {st['device']}: {st.get('allocated', 0) / 2**30:.2f} GiB of a card with {st.get('card', 0) / 2**30:.2f} GiB")
    report["parts"].append({"layers": plan["layers"], "device": st["device"], "allocated": st.get("allocated"), "card": st.get("card")})

tok = Tokenizer.from_str(web("tokenizer.json").decode())
END = {tok.token_to_id("<|im_end|>"), tok.token_to_id("<|endoftext|>")}
for prompt in args.prompt or ["In two sentences: why is the sky blue?"]:
    text = f"<|im_start|>system\nYou are Qwen, created by Alibaba Cloud. You are a helpful assistant.<|im_end|>\n<|im_start|>user\n{prompt}<|im_end|>\n<|im_start|>assistant\n"
    ids, out, pos, t0, first = tok.encode(text).ids, [], 0, time.time(), None
    before = [json.loads(s.call("/", method="GET"))["busy_s"] for s, _ in stages]
    data, n = np.array(ids, np.int32).tobytes(), len(ids)
    while len(out) < args.tokens:
        for s, _ in stages:
            data = s.call(f"/forward?pos={pos}", data)
        pos += n; n = 1
        t = int(np.frombuffer(data, np.int32)[0])
        first = first or time.time()
        if t in END:
            break
        out.append(t)
    end = time.time()
    busy = [json.loads(s.call("/", method="GET"))["busy_s"] - b for (s, _), b in zip(stages, before)]
    answer, rate = tok.decode(out), (len(out) - 1) / (end - first)
    log(f"Q: {prompt}\nA: {answer}\n  {len(out)} tokens, {rate:.2f} tokens/s, first after {first - t0:.2f} s; busy {[round(b, 1) for b in busy]} of {end - t0:.1f} s")
    report.setdefault("answers", []).append({"q": prompt, "a": answer, "tokens": len(out), "tokens_per_s": round(rate, 2), "first_s": round(first - t0, 2), "busy_s": busy, "seconds": round(end - t0, 1)})
    stages[0][0].call("/metric", json.dumps({"tokens_per_second": rate}).encode())
if args.out:
    json.dump(report, open(args.out, "w", encoding="utf-8"), indent=1)
