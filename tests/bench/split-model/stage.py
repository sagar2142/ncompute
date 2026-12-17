"""One part of a language model (Qwen2, GPTQ 8-bit or 4-bit) as a service: some of its layers on this
computer's graphics card. The weights arrive over the service's own address, straight into the
card's memory (or, for layers that do not fit, the computer's own): nothing is written to the
disk. See client.py.   python stage.py [PROCESSOR_THREADS]"""
import ctypes, gc, json, os, struct, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

import torch
import torch.nn.functional as F

try:
    import ncompute
except ImportError:
    ncompute = None

# M_MMAP_THRESHOLD: blocks over 1 MB go back to the system when freed, instead of growing the process.
ctypes.CDLL(None).mallopt(-3, 1 << 20)
torch.set_num_threads(int(sys.argv[1]) if len(sys.argv) > 1 else 1)
DEV = "cuda" if torch.cuda.is_available() else "cpu"
FP = torch.float16 if DEV == "cuda" else torch.float32
TYPES = {"F16": torch.float16, "I32": torch.int32}

# Programs for the graphics card, for one new word. Starting a step takes 50 us there and a layer in
# PyTorch needs 45 of them, so these do more at once: 8 steps a layer.
KERNEL = r"""
// y = base + bias + the packed weights times x: each output o is a sum over groups g of s[o][g] * the sum over
// the 128 rows r of g of x[r] * q[o][r]. Turning the weights into 16-bit numbers first would read and write
// nine times as many bytes. Neighbouring threads read neighbouring words: one read serves 32 of them.
#define HEAD(per) \
  const int o = blockIdx.x, t = threadIdx.x, words = rows / per; \
  __shared__ float part[128]; float all = 0; \
  const unsigned int* w = q + (size_t)o * words; const float* sc = s + (size_t)o * groups; const float4* v = (const float4*)x;
#define SUM(op, size) for (int n = size / 2; n > 0; n /= 2) { if (t < n) part[t] = op(part[t], part[t + n]); __syncthreads(); }
#define ADD(a, b) ((a) + (b))
#define TAIL part[t] = all; __syncthreads(); SUM(ADD, 128) if (t == 0) y[o] = part[0] + bias[o] + base[o];
extern "C" __global__ void mul8(const unsigned int* q, const float* s, const float* bias, const float* base, const float* x, float* y, int rows, int groups) {
  HEAD(4)
  #define B(k) (float)(signed char)(b >> (8 * k))
  for (int i = t; i < words; i += 128) {
    const unsigned int b = w[i]; const float4 u = v[i];
    all += sc[i / 32] * (u.x * B(0) + u.y * B(1) + u.z * B(2) + u.w * B(3));
  }
  TAIL
}
extern "C" __global__ void mul4(const unsigned int* q, const float* s, const float* bias, const float* base, const float* x, float* y, int rows, int groups) {
  HEAD(8)
  #define N(k) (float)((int)((b >> (4 * k)) & 15) - 8)
  for (int i = t; i < words; i += 128) {
    const unsigned int b = w[i]; const float4 u = v[2 * i], z = v[2 * i + 1];
    all += sc[i / 16] * (u.x * N(0) + u.y * N(1) + u.z * N(2) + u.w * N(3) + z.x * N(4) + z.y * N(5) + z.z * N(6) + z.w * N(7));
  }
  TAIL
}
extern "C" __global__ void gated(const float* z, float* y, int n) {  // z: gate, then up
  const int i = blockIdx.x * 256 + threadIdx.x;
  if (i < n) y[i] = z[i] / (1.f + expf(-z[i])) * z[n + i];
}
__device__ float wide(unsigned short h) {
  const float f = __uint_as_float((unsigned int)(h & 0x7fff) << 13) * 0x1p112f; return h & 0x8000 ? -f : f;
}
__device__ unsigned short narrow(float f) {
  return (unsigned short)(((__float_as_uint(fabsf(f) * 0x1p-112f) + 0x1000) >> 13) | (f < 0 ? 0x8000 : 0));
}
// One head of attention, for the word at pos: z holds its q, k and v of all heads. K and V hold the words before.
extern "C" __global__ void attend(const float* z, unsigned short* K, unsigned short* V, const float* freq, float* y, int pos, int heads, int kvh, int d, int cap) {
  const int h = blockIdx.x, t = threadIdx.x, r = heads / kvh, g = h / r, f = d / 2;
  __shared__ float q[256], k[256], part[256], score[4096];
  const float *a = z + h * d, *b = z + (heads + g) * d, *v = z + (heads + kvh + g) * d;
  if (t < d) {  // rotary positions
    const float w = pos * freq[t % f], c = cosf(w), s = sinf(w);
    q[t] = a[t] * c + (t < f ? -a[t + f] : a[t - f]) * s;
    k[t] = b[t] * c + (t < f ? -b[t + f] : b[t - f]) * s;
  }
  __syncthreads();
  const size_t at = (size_t)g * cap * d; const float root = 1.f / sqrtf((float)d);
  float most = -1e30f, all = 0, out = 0;
  for (int p = t; p <= pos; p += 256) {
    float x = 0;
    if (p == pos) for (int i = 0; i < d; i++) x += q[i] * k[i];
    else for (int i = 0; i < d; i++) x += q[i] * wide(K[at + (size_t)p * d + i]);
    score[p] = x * root; most = fmaxf(most, score[p]);
  }
  part[t] = most; __syncthreads(); SUM(fmaxf, 256)
  const float top = part[0]; __syncthreads();
  for (int p = t; p <= pos; p += 256) { score[p] = expf(score[p] - top); all += score[p]; }
  part[t] = all; __syncthreads(); SUM(ADD, 256)
  if (t < d) {
    for (int p = 0; p < pos; p++) out += score[p] * wide(V[at + (size_t)p * d + t]);
    y[h * d + t] = (out + score[pos] * v[t]) / part[0];
    if (h % r == 0) { K[at + (size_t)pos * d + t] = narrow(k[t]); V[at + (size_t)pos * d + t] = narrow(v[t]); }
  }
}
"""


def kernels():
    """None where this PyTorch cannot build them: then the slower way below does all the work."""
    if DEV == "cuda" and hasattr(torch.cuda, "_compile_kernel"):
        os.environ.setdefault("CUDA_HOME", "/tmp")  # only asked for a folder of headers, and these need none
        try:
            return {name: torch.cuda._compile_kernel(KERNEL, name) for name in ("mul4", "mul8", "gated", "attend")}
        except Exception as e:
            print(f"without the fast programs: {type(e).__name__}: {e}", flush=True)
    return None


FAST = kernels()


class Part:
    def __init__(self):
        self.lock, self.fwd = threading.Lock(), threading.Lock()
        self.clear()

    def clear(self):
        self.raw, self.cfg, self.plan, self.layers = {}, None, None, []
        self.embed = self.norm = self.head = self.piece = None
        self.wide, self.none = {}, None
        self.kv, self.steps, self.busy, self.have = {}, 0, 0.0, []
        gc.collect()
        if DEV == "cuda":
            torch.cuda.empty_cache()
            torch.cuda.reset_peak_memory_stats()

    def place(self, name):
        """The table that turns words into numbers stays in the computer's own memory: of it, only the
        row of the word is read. The one at the end is read whole for every word, so it goes to the
        card unless the plan says otherwise. So do the layers; the processor computes those named."""
        head = self.plan["last"] and (name == "lm_head.weight" or self.cfg.get("tie_word_embeddings"))
        if name in ("model.embed_tokens.weight", "lm_head.weight"):
            return DEV if head and not self.plan.get("head_in_ram") else "cpu"
        if ".layers." in name and int(name.split(".")[2]) in self.plan.get("in_ram", []):
            return "cpu"
        return DEV

    def put(self, name, dtype, shape, offset, data):
        t = self.raw.get(name)
        if t is None:
            with self.lock:
                if name not in self.raw:
                    self.raw[name] = torch.empty(shape, dtype=TYPES[dtype], device=self.place(name))
                t = self.raw[name]
        flat = t.view(-1).view(torch.uint8)
        flat[offset:offset + len(data)].copy_(torch.frombuffer(data, dtype=torch.uint8))
        self.have.append([name, offset])

    def linear(self, *names):
        """Matrices with the same input, as one. GPTQ: 4 rows of 8 bits (or 8 rows of 4) in each number, one
        scale and zero point per 128 rows. Kept as [outputs, rows] on the card and as [groups of 128 rows,
        outputs, rows] in memory, so that both read them from front to back."""
        bits, outs = self.bits, [self.raw[f"{n}.qweight"].shape[1] for n in names]
        words, dev = self.raw[f"{names[0]}.qweight"].shape[0], self.raw[f"{names[0]}.qweight"].device
        groups, out, at = words * 32 // bits // 128, sum(outs), 0
        assert groups * 128 * bits == words * 32, f"{names[0]}: {words} words"
        card = dev.type == "cuda"
        q = torch.empty((out, words) if card else (groups, out, words // groups), dtype=torch.int32, device=dev)
        s, bias = torch.empty(groups, out, device=dev), torch.zeros(out, device=dev)
        for name, n in zip(names, outs):
            w = self.raw.pop(f"{name}.qweight")
            zeros = self.raw.pop(f"{name}.qzeros").view(torch.uint8)
            assert self.trial or bool((zeros == {8: 127, 4: 0x77}[bits]).all()), f"{name}: not a symmetric quantization"
            g = self.raw.pop(f"{name}.g_idx", None)
            assert self.trial or g is None or bool((g.cpu() == torch.arange(groups * 128) // 128).all()), f"{name}: reordered columns"
            if bits == 8:
                w.bitwise_xor_(-0x7F7F7F80)  # 0x80 in each byte: 0..255 around 128 -> -128..127 around 0
            if card:
                q[at:at + n].copy_(w.t())
            else:
                q[:, at:at + n].copy_(w.view(groups, -1, n).transpose(1, 2))
            s[:, at:at + n].copy_(self.raw.pop(f"{name}.scales"))
            if f"{name}.bias" in self.raw:
                bias[at:at + n].copy_(self.raw.pop(f"{name}.bias"))
            at += n
        if card:
            return q, s.t().contiguous(), bias
        return q.view(torch.int8 if bits == 8 else torch.uint8), s.bfloat16(), bias

    def mul(self, x, w):
        q, s, bias = w
        if q.device.type == "cpu":
            return self.mul_in_ram(x, w)
        y = []  # back to 16-bit numbers, some outputs at a time
        for p, sc in zip(q.split(1024), s.split(1024)):
            p = p.view(torch.int8) if self.bits == 8 else self.nibbles(p.view(torch.uint8)).view(torch.int8)
            y.append(x.to(FP) @ p.to(FP).view(len(sc), -1, 128).mul_(sc.to(FP)[:, :, None]).view(len(sc), -1).t())
        return torch.cat(y, 1).float().add_(bias)

    def fast(self, x, w, base=None):
        q, s, bias = w
        if self.none is None or len(self.none) < len(q):
            self.none = torch.zeros(len(q), device=DEV)
        y = torch.empty(1, len(q), device=DEV)
        FAST[f"mul{self.bits}"]((len(q), 1, 1), (128, 1, 1), [q, s, bias, self.none if base is None else base, x, y, x.shape[1], s.shape[1]])
        return y

    def one_word(self, l, x, pos, K, V):
        """A layer for one word on the card, in 8 steps."""
        c, hidden = self.cfg, x.shape[1]
        heads, kvh, eps = c["num_attention_heads"], c["num_key_value_heads"], c["rms_norm_eps"]
        z, y = self.fast(F.rms_norm(x, (hidden,), l["n1"], eps), l["qkv"]), torch.empty(1, hidden, device=DEV)
        FAST["attend"]((heads, 1, 1), (256, 1, 1), [z, K, V, self.freq, y, pos, heads, kvh, hidden // heads, K.shape[1]])
        x = self.fast(y, l["o"], x)
        z = self.fast(F.rms_norm(x, (hidden,), l["n2"], eps), l["gate_up"])
        n = z.shape[1] // 2
        y = torch.empty(1, n, device=DEV)
        FAST["gated"](((n + 255) // 256, 1, 1), (256, 1, 1), [z, y, n])
        return self.fast(y, l["down"], x)

    def nibbles(self, b):
        """Two 4-bit numbers in each byte -> -8..7 in a byte each."""
        return torch.stack((b & 15, b >> 4), -1).sub_(8).view(b.shape[0], -1)

    def mul_in_ram(self, x, w):
        """128 rows at a time, which stay in the processor's cache. No new memory for each piece: in a
        virtual machine, as on Windows, every fresh page is expensive (2 to 4 times as slow)."""
        q, s, bias = w
        x, y = x.bfloat16(), torch.zeros(x.shape[0], s.shape[1])
        if self.bits == 4:  # the even rows of each group first, then the odd ones: two plain runs to unpack
            x = x.view(len(x), -1, 64, 2).transpose(2, 3).reshape(len(x), -1)
            if len(q[0]) not in self.wide:
                self.wide[len(q[0])] = torch.empty(len(q[0]), 2, 64, dtype=torch.uint8)
            to = self.wide[len(q[0])]
        for g in range(s.shape[0]):
            b = q[g]
            if self.bits == 4:
                torch.bitwise_and(b, 15, out=to[:, 0])
                torch.bitwise_right_shift(b, 4, out=to[:, 1])
                b = to.sub_(8).view(len(b), 128).view(torch.int8)
            y.add_(torch._weight_int8pack_mm(x[:, g * 128:(g + 1) * 128].contiguous(), b, s[g]))
        return y.add_(bias)

    def ready(self, trial=False):
        c, (a, b) = self.cfg, self.plan["layers"]
        self.bits, self.trial = c["quantization_config"]["bits"], trial
        self.layers = []
        for i in range(a, b):
            p = f"model.layers.{i}."
            self.layers.append({
                "n1": self.raw.pop(p + "input_layernorm.weight").float(), "n2": self.raw.pop(p + "post_attention_layernorm.weight").float(),
                "qkv": self.linear(*(f"{p}self_attn.{k}_proj" for k in "qkv")), "o": self.linear(f"{p}self_attn.o_proj"),
                "gate_up": self.linear(f"{p}mlp.gate_proj", f"{p}mlp.up_proj"), "down": self.linear(f"{p}mlp.down_proj")})
        self.embed = self.raw.get("model.embed_tokens.weight")
        self.norm = self.raw.get("model.norm.weight")
        self.head = self.raw.get("lm_head.weight", self.embed)
        assert (not self.plan["first"] or self.embed is not None) and (not self.plan["last"] or (self.norm is not None and self.head is not None))
        dim = c["hidden_size"] // c["num_attention_heads"]
        self.freq = 1.0 / (c["rope_theta"] ** (torch.arange(0, dim, 2, device=DEV).float() / dim))
        if DEV == "cuda":
            torch.cuda.empty_cache()

    def next_word(self, x):
        x = self.rms(x[-1:].to(self.norm.device), self.norm.float())
        if self.head.device.type == "cuda":
            return F.linear(x.to(FP), self.head.to(FP)).argmax(-1)
        # In the computer's own memory: a piece at a time as 32-bit numbers, always in the same place
        # (a new one for each piece made the process grow by the whole table).
        x, out = x[0].float().cpu(), []
        if self.piece is None:
            self.piece = torch.empty(4096, x.shape[0])
        for h in self.head.split(4096):
            p = self.piece[:h.shape[0]]
            p.copy_(h)
            out.append(p @ x)
        return torch.cat(out).argmax()[None]

    def rms(self, x, w):
        return F.rms_norm(x.float(), (x.shape[-1],), w, self.cfg["rms_norm_eps"])

    def room(self, i, words, like):
        """Where layer i keeps its keys and values of the words so far."""
        c, old = self.cfg, self.kv.get(i)
        if old is None or old[0].shape[1] < words:
            shape = (c["num_key_value_heads"], (words + 255) // 256 * 256, c["hidden_size"] // c["num_attention_heads"])
            new = [torch.zeros(shape, device=like.device, dtype=FP if like.device.type == "cuda" else torch.float32) for _ in "kv"]
            for a, b in zip(new, old or ()):
                a[:, :b.shape[1]] = b
            self.kv[i] = new
        return self.kv[i]

    @torch.inference_mode()
    def forward(self, x, pos):
        c = self.cfg
        heads, kvh = c["num_attention_heads"], c["num_key_value_heads"]
        n = x.shape[0]
        if self.plan["first"]:
            x = self.embed[x.long().to(self.embed.device)]
        where = None
        def turn(t):  # rotary positions
            h = t.shape[-1] // 2
            return t * cos + torch.cat((-t[..., h:], t[..., :h]), -1) * sin

        for i, l in enumerate(self.layers):
            if l["n1"].device != where:  # the next layers are somewhere else: the card or the computer's memory
                where = l["n1"].device
                x = x.to(where, torch.float32)
                one = n == 1 and FAST and where.type == "cuda" and pos < 4096
                if not one:
                    at = torch.arange(pos, pos + n, device=where).float()[:, None] * self.freq.to(where)[None]
                    cos, sin = at.cos().repeat(1, 2), at.sin().repeat(1, 2)
                    mask = torch.full((n, pos + n), float("-inf"), device=where).triu(pos + 1) if n > 1 else None
            K, V = self.room(i, pos + n, l["n1"])
            if one:
                x = self.one_word(l, x, pos, K, V)
                continue
            q, k, v = self.mul(self.rms(x, l["n1"]), l["qkv"]).split([x.shape[1], K.shape[0] * K.shape[2], K.shape[0] * K.shape[2]], 1)
            K[:, pos:pos + n] = turn(k.view(n, kvh, -1).transpose(0, 1))
            V[:, pos:pos + n] = v.view(n, kvh, -1).transpose(0, 1)
            k, v = (t[:, :pos + n].float().repeat_interleave(heads // kvh, 0) for t in (K, V))
            y = F.scaled_dot_product_attention(turn(q.view(n, heads, -1).transpose(0, 1)), k, v, attn_mask=mask)
            x = x + self.mul(y.transpose(0, 1).reshape(n, -1), l["o"])
            gate, up = self.mul(self.rms(x, l["n2"]), l["gate_up"]).chunk(2, 1)
            x = x + self.mul(F.silu(gate) * up, l["down"])
        if self.plan["last"]:
            return self.next_word(x).int().cpu()
        return x.half().cpu()

    def stats(self):
        s = {"device": torch.cuda.get_device_name() if DEV == "cuda" else "cpu", "steps": self.steps, "busy_s": round(self.busy, 3), "plan": self.plan}
        if DEV == "cuda":
            free, total = torch.cuda.mem_get_info()
            s.update(allocated=torch.cuda.memory_allocated(), peak=torch.cuda.max_memory_allocated(), card=total, free=free)
        return s


part = Part()


def would_it_fit(sizes):
    """Ask the card for the memory of every tensor, as if the whole model were to be loaded here."""
    held, got = [], 0
    try:
        for n in sizes:
            held.append(torch.empty(n, dtype=torch.uint8, device=DEV))
            got += n
        return {"fits": True, "got": got}
    except torch.OutOfMemoryError as e:
        return {"fits": False, "got": got, "needed": sum(sizes), "error": str(e).split(". ")[0] + "."}
    finally:
        held.clear()
        torch.cuda.empty_cache()


def rehearse(cfg, plan, tensors):
    """Takes the memory for this part, filled with nothing useful, and computes with it: says in
    seconds whether the part fits, before its gigabytes travel."""
    part.clear()
    try:
        part.cfg, part.plan = cfg, plan
        for name, dtype, shape in tensors:
            part.raw[name] = torch.zeros(shape, dtype=TYPES[dtype], device=part.place(name))
        part.ready(trial=True)
        used = torch.cuda.memory_allocated() if DEV == "cuda" else 0
        for pos, n in ((0, 256), (256, 1), (257, 1), (258, 1)):
            t = time.perf_counter()
            x = torch.zeros(n, dtype=torch.int32) if plan["first"] else torch.zeros(n, cfg["hidden_size"], dtype=torch.float16)
            part.forward(x, pos)
            took = time.perf_counter() - t
        return {"fits": True, "weights": used, "word_s": round(took, 3), **part.stats()}
    except torch.OutOfMemoryError as e:
        return {"fits": False, "error": str(e).split(". ")[0] + ".", **part.stats()}
    finally:
        part.clear()


class Handler(BaseHTTPRequestHandler):
    protocol_version, disable_nagle_algorithm = "HTTP/1.1", True
    wbufsize = 1 << 20

    def log_message(self, *a):
        pass

    def send(self, body, status=200):
        self.send_response(status)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()

    def do_GET(self):
        self.send(json.dumps({"plan": part.plan, "have": part.have} if self.path == "/have" else part.stats()).encode())

    def do_POST(self):
        u = urlsplit(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        data = bytearray(int(self.headers["content-length"]))
        view, got = memoryview(data), 0
        while got < len(data):
            n = self.rfile.readinto(view[got:])
            if not n:
                return
            got += n
        try:
            if u.path == "/forward":
                t = time.perf_counter()
                with part.fwd:
                    if part.plan["first"]:
                        x = torch.frombuffer(data, dtype=torch.int32)
                    else:
                        x = torch.frombuffer(data, dtype=torch.float16).view(-1, part.cfg["hidden_size"])
                    out = part.forward(x, int(q["pos"])).numpy().tobytes()
                    part.steps += 1
                    part.busy += time.perf_counter() - t
                return self.send(out)
            if u.path == "/tensor":
                part.put(q["name"], q["dtype"], [int(n) for n in q["shape"].split(",")], int(q["offset"]), data)
                return self.send(b"ok")
            if u.path == "/fits":
                return self.send(json.dumps(would_it_fit(json.loads(data))).encode())
            if u.path == "/rehearse":
                d = json.loads(data)
                return self.send(json.dumps(rehearse(d["config"], d["plan"], d["tensors"])).encode())
            if u.path == "/plan":
                d = json.loads(data)
                part.clear()
                part.cfg, part.plan = d["config"], d["plan"]
                print(f"this computer takes {part.plan}", flush=True)
                return self.send(b"ok")
            if u.path == "/ready":
                part.ready()
                s = part.stats()
                print(f"ready: layers {part.plan['layers']} on {s['device']}, {s.get('allocated', 0) / 2**30:.2f} GiB", flush=True)
                return self.send(json.dumps(s).encode())
            if u.path == "/metric" and ncompute:
                ncompute.metric(**json.loads(data))
                return self.send(b"ok")
            self.send(b"no such address", 404)
        except Exception as e:  # the client shows it
            print(f"{u.path}: {type(e).__name__}: {e}", flush=True)
            self.send(f"{type(e).__name__}: {e}".encode(), 500)


print(f"waiting for a part of the model on {torch.cuda.get_device_name() if DEV == 'cuda' else 'the processor'}", flush=True)
server = ThreadingHTTPServer(("127.0.0.1", 8080), Handler)
server.daemon_threads = True
server.serve_forever()
