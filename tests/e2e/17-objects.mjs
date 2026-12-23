// Scenario 17 (Phase 12): distributed object memory. Two partitions of a DISTRIBUTED job each
// publish a 4 MiB object (ncompute.objects.output_dir); the reduce stage receives both,
// fetched peer-to-peer from the devices that produced them, mounted read-only
// (ncompute.objects.input_dir). Verifies every byte (SHA-256 at the producer = SHA-256 at
// the consumer), that the producers ran on both devices (so at least one object crossed the
// network), and that the objects are listed on the group with their holders.
// A large object afterwards: read-only, byte for byte, and fast, twice.
// Last, what a job keeps to its own user (safetensors writes such files): objects, output files and
// checkpoints reach the group all the same, and the agent deletes the job's folder.
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
// One core each: a partition asks for one, so the second partition has to go to the other computer.
await shareForTest(A, 1);
await shareForTest(B, 1);
await sleep(7000);
// Both devices must be able to take work, or the partitions cannot spread.
await waitSchedulable(A, "agent-a");
await waitSchedulable(B, B_NAME);

const script = `
import hashlib, os, time, ncompute
from ncompute import objects
if ncompute.is_reduce():
    seen = {}
    for name in objects.inputs():
        h, n = hashlib.sha256(), 0
        d = objects.input_dir(name)
        for f in sorted(os.listdir(d)):
            data = open(os.path.join(d, f), "rb").read()
            h.update(data); n += len(data)
        seen[name] = {"sha256": h.hexdigest(), "bytes": n}
    try:
        open(os.path.join(objects.input_dir(objects.inputs()[0]), "x"), "w"); writable = True
    except OSError: writable = False
    ncompute.result({"seen": seen, "inputs_writable": writable})
else:
    i, k = ncompute.partition()
    seed, out, h = hashlib.sha256(f"part-{i}".encode()).digest(), bytearray(), hashlib.sha256()
    while len(out) < 4 << 20:
        seed = hashlib.sha256(seed).digest(); out += seed * 64
    out = bytes(out[: 4 << 20])
    with open(os.path.join(objects.output_dir(f"part-{i}"), "blob.bin"), "wb") as f:
        f.write(out)
    h.update(out)
    time.sleep(2)  # overlap, so the two partitions spread over both devices
    ncompute.result({"name": f"part-{i}", "sha256": h.hexdigest(), "bytes": len(out)})
`;
let g = await A.post(`/v1/rooms/${room.id}/jobs`, spec("objects", script, {
  mode: "DISTRIBUTED",
  partitions: 2,
  reduce: true,
  resources: { cpu_millicores: 1000, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
}));
g = await follow(A, g.id, { timeoutMs: 300000 });
// The scenarios after this one count on the usual share.
await shareForTest(A);
await shareForTest(B);
const stages = await Promise.all(g.children.map((c) => A.get(`/v1/jobs/${c.id}`)));
const parts = stages.filter((s) => s.kind === "partition");
const reduce = stages.find((s) => s.kind === "reduce");
const where = (s) => s?.executions.find((e) => e.state === "SUCCEEDED")?.device_name;
for (const p of parts) console.log(`  ${p.result?.name} produced on ${where(p)}: ${p.result?.bytes} B, sha256 ${p.result?.sha256?.slice(0, 16)}…`);
console.log(`  reduce on ${where(reduce)}; objects on the group: ${g.objects?.map((o) => `${o.name} (${o.size_bytes} B, holders ${o.holders.length})`).join(", ")}`);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(g.state === "SUCCEEDED", "the group succeeded");
const seen = g.result?.seen ?? {};
check(parts.every((p) => seen[p.result?.name]?.sha256 === p.result?.sha256 && seen[p.result?.name]?.bytes === p.result?.bytes),
  "the reduce stage read exactly the bytes each partition wrote");
check(new Set(parts.map(where)).size === 2, "the producers ran on both devices (one object crossed the network)");
check(g.result?.inputs_writable === false, "object inputs are mounted read-only");
check((g.objects ?? []).length === 2 && g.objects.every((o) => o.holders.length >= 1), "objects listed on the group with holders");

// A large object (an AI model, say) is kept on the engine's own disk where this computer's
// folders are slow to read for a job (Windows, macOS; ADR-0035), and the next job finds it there.
const MiB = 2 ** 20, SIZE = 64;
const make = await A.post(`/v1/rooms/${room.id}/jobs`, spec("large-object", `
import hashlib, os, ncompute
from ncompute import objects
d = objects.output_dir("weights"); os.makedirs(os.path.join(d, "sub"))
h = hashlib.sha256()
with open(os.path.join(d, "sub", "weights.bin"), "wb") as f:
    for _ in range(${SIZE}):
        b = os.urandom(2**20); f.write(b); h.update(b)
open(os.path.join(d, "config.json"), "w").write("{}")
ncompute.result(h.hexdigest())
`));
const made = await follow(A, make.id, { timeoutMs: 180000 });
check(made.state === "SUCCEEDED", `a job published a ${SIZE} MiB object`);
const reader = `
import hashlib, mmap, os, time, ncompute
from ncompute import objects
d = objects.input_dir("weights"); p = os.path.join(d, "sub", "weights.bin")
t = time.perf_counter()
with open(p, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
    x = 0
    for i in range(0, len(m), 4096): x ^= m[i]   # how a model file is read
s = time.perf_counter() - t
try:
    open(os.path.join(d, "x"), "w"); writable = True
except OSError: writable = False
ncompute.result({"sha256": hashlib.sha256(open(p, "rb").read()).hexdigest(), "config": open(os.path.join(d, "config.json")).read(),
    "own_mount": os.path.ismount(d), "writable": writable, "mb_per_s": round(${SIZE} / s)})
`;
const slowFolders = process.platform !== "linux";
for (const n of [1, 2]) {
  const t0 = Date.now();
  const j = await A.post(`/v1/rooms/${room.id}/jobs`, spec(`reads-large-object-${n}`, reader, { objects: [{ scope: make.id, name: "weights" }] }));
  const r = await follow(A, j.id, { timeoutMs: 180000 });
  console.log(`  read ${n}: ${JSON.stringify(r.result)} in ${((Date.now() - t0) / 1000).toFixed(1)} s`);
  check(r.state === "SUCCEEDED" && r.result?.sha256 === made.result && r.result?.config === "{}", `job ${n} read exactly the bytes that were published${r.error ? ` (${r.error})` : ""}`);
  check(r.result?.writable === false, `job ${n} cannot change the object`);
  if (slowFolders) check(r.result?.own_mount === true && r.result.mb_per_s > 200, `job ${n} read it from the engine's disk (memory-mapped at ${r.result?.mb_per_s} MB/s)`);
}

// On Linux the agent is another user than the sandbox, and may not even look at these files.
const onA = { placement: { prefer_device: null, avoid_devices: [], pin_device: room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id } };
const keeper = await A.post(`/v1/rooms/${room.id}/jobs`, spec("keeps-files-to-itself", `
import os, time, ncompute
from ncompute import objects
from ncompute.checkpoint import Checkpointer
os.umask(0o077)
def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f: f.write(text)
Checkpointer().save(lambda d: write(os.path.join(d, "sub", "state"), "saved"), step=1)
write(os.path.join(objects.output_dir("private"), "sub", "weights"), "learned")
write("/nc/out/report/private.txt", "done")
time.sleep(8)  # the agent takes a checkpoint while the job runs
ncompute.result(oct(os.stat("/nc/out/report/private.txt").st_mode & 0o777))
`, { ...onA, collect_outputs: true, max_retries: 0, checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 1 } }));
const kept = await follow(A, keeper.id, { timeoutMs: 180000 });
check(kept.state === "SUCCEEDED", `a job that keeps its files to its own user (${kept.result}) succeeds${kept.error ? ` (${kept.error})` : ""}`);
const all = await A.get(`/v1/jobs/${keeper.id}`);
check((all.checkpoints ?? []).length === 1, `its checkpoint is kept (${(all.checkpoints ?? []).map((c) => `${c.size_bytes} B`).join(", ")})`);
const files = await A.get(`/v1/jobs/${keeper.id}/files`);
const at = (files.outputs ?? []).findIndex((f) => f.path === "report/private.txt");
const report = at < 0 ? null : Buffer.from((await A.get(`/v1/jobs/${keeper.id}/files/output/${at}`)).data, "base64").toString();
check(report === "done" && !files.output_warning, `its output file is kept${files.output_warning ? ` (${files.output_warning})` : ""}`);
const look = await A.post(`/v1/rooms/${room.id}/jobs`, spec("reads-what-was-private", `
import os, ncompute
from ncompute import objects
ncompute.result(open(os.path.join(objects.input_dir("private"), "sub", "weights")).read())
`, { objects: [{ scope: keeper.id, name: "private" }] }));
const looked = await follow(A, look.id, { timeoutMs: 180000 });
check(looked.result === "learned", `the next job reads its object${looked.error ? ` (${looked.error})` : ""}`);
// Nothing of the jobs above is left on A's disk (the last folder goes a moment after its job).
const work = join(A_DIR, "work");
const mine = [keeper.id, make.id, ...parts.map((p) => p.id)];
let left = [];
for (const t0 = Date.now(); Date.now() - t0 < 30000; await sleep(1000)) {
  left = existsSync(work) ? readdirSync(work).filter((d) => mine.some((id) => d.startsWith(id))) : [];
  if (!left.length) break;
}
check(!left.length, `A deleted the jobs' folders${left.length ? ` (left: ${left.join(", ")})` : ""}`);
if (!ok) process.exit(1);
