// Scenario 17 (Phase 12): distributed object memory. Two partitions of a DISTRIBUTED job each
// publish a 4 MiB object (ncompute.objects.output_dir); the reduce stage receives both,
// fetched peer-to-peer from the devices that produced them, mounted read-only
// (ncompute.objects.input_dir). Verifies every byte (SHA-256 at the producer = SHA-256 at
// the consumer), that the producers ran on both devices (so at least one object crossed the
// network), and that the objects are listed on the group with their holders.
import { A_DIR, agent, B_DIR, B_NAME, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
await shareForTest(A);
await shareForTest(B);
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
if (!ok) process.exit(1);
