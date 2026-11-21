// Scenario 1: owner B enables sharing; A submits a REMOTE job; it runs on B in a hardened
// sandbox and the result comes back. Also checks the scheduler explanation.
import { agent, A_DIR, B_DIR, follow, sleep, spec, shareForTest } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
console.log(`room: ${room.name} (${room.devices.map((d) => d.name).join(", ")})`);

// Both owners opt in (4 cores at 100%, 4 GiB, CPU work only).
await shareForTest(A);
const nb = await shareForTest(B);
console.log(`sharing enabled (B policy v${nb.version}); waiting for heartbeats…`);
await sleep(7000);

const script = `
import ncompute, hashlib, time, platform, os
n = 400_000
h = hashlib.sha256()
for i in range(n):
    h.update(i.to_bytes(8, "little"))
    if i % 40_000 == 0:
        ncompute.progress(i / n, step=i)
print("computed on", platform.node(), "as uid", os.getuid())
ncompute.progress(1.0, step=n)
ncompute.result({"sha256": h.hexdigest(), "n": n, "host": platform.node(), "uid": os.getuid()})
`;
const t0 = Date.now();
const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("sha256-remote", script, { mode: "REMOTE" }));
console.log(`submitted ${job.id}: ${job.state}`);
const done = await follow(A, job.id);
console.log(`\nresult (${((Date.now() - t0) / 1000).toFixed(1)} s end-to-end):`, JSON.stringify(done.result));
console.log("decision:", done.decision?.summary);
for (const c of done.decision?.candidates ?? []) {
  console.log(`  - ${c.name}: ${c.eligible ? `eligible, score ${c.terms.score.toFixed(2)} (ECT ${c.terms.ect_s.toFixed(1)} s)` : "filtered: " + c.rejections.join("; ")}`);
}
console.log("executions:", done.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", "));
console.log("log tail:", done.log_tail.slice(-3));

// Expected sha256 computed locally for verification.
const { createHash } = await import("node:crypto");
const h = createHash("sha256");
for (let i = 0; i < 400000; i++) { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(i)); h.update(b); }
const expect = h.digest("hex");
console.log(done.result?.sha256 === expect ? "VERIFIED: result matches local recomputation" : `MISMATCH: expected ${expect}`);
