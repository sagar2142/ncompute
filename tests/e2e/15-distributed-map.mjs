// Scenario 15 (Phase 5): a DISTRIBUTED map-reduce job. Σ x² for x < N is split into 4
// partitions (ncompute.shard_range), spread over agents A and B, each in its own sandbox;
// a reduce stage sums the partial results (ncompute.partials). Verifies the total against
// the closed form, that partitions ran on both devices, and that they ran in parallel.
// Then the same job with an automatic split (max_partitions) instead of a fixed 4.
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

const N = 200_000; // Σx² stays below 2^53, so JSON numbers are exact in JavaScript
const K = 4;
const script = `
import ncompute, time
if ncompute.is_reduce():
    parts = ncompute.partials()
    ncompute.result({"total": sum(p["sum"] for p in parts), "covered": sum(p["count"] for p in parts)})
else:
    r = ncompute.shard_range(${N})
    s = 0
    for k, x in enumerate(r):
        s += x * x
        if k % 10000 == 0:
            ncompute.progress(k / len(r))
    time.sleep(5)  # keep partitions overlapping long enough to observe (slow container starts on CI)
    ncompute.result({"sum": s, "count": len(r), "first": r.start})
`;
const t0 = Date.now();
let g = await A.post(`/v1/rooms/${room.id}/jobs`, spec("sum-of-squares", script, {
  mode: "DISTRIBUTED",
  partitions: K,
  reduce: true,
  resources: { cpu_millicores: 1000, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
}));
console.log(`submitted group ${g.id}: ${g.children.length} partitions`);
g = await follow(A, g.id, { timeoutMs: 300000 });
const wall = (Date.now() - t0) / 1000;

const stages = await Promise.all(g.children.map((c) => A.get(`/v1/jobs/${c.id}`)));
const parts = stages.filter((s) => s.kind === "partition");
const runs = parts.map((p) => {
  const e = p.executions.find((x) => x.state === "SUCCEEDED");
  return { p: p.partition, device: e?.device_name, start: Date.parse(e?.started_at), end: Date.parse(e?.ended_at) };
});
for (const r of runs) {
  console.log(`  partition ${r.p + 1}/${K} on ${r.device}: ${((r.end - r.start) / 1000).toFixed(1)} s`);
}
const reduce = stages.find((s) => s.kind === "reduce");
console.log(`  reduce on ${reduce?.executions.at(-1)?.device_name}; group ${g.state} in ${wall.toFixed(1)} s; result ${JSON.stringify(g.result)}`);

const n = BigInt(N);
const expected = ((n - 1n) * n * (2n * n - 1n)) / 6n;
const devices = new Set(runs.map((r) => r.device));
// Most partitions running at one moment. On a 2-core CI runner four containers start one after
// another, so all K at once is not guaranteed; two at once shows the partitions ran in parallel.
const peak = Math.max(...runs.map((r) => runs.filter((o) => o.start <= r.start && r.start < o.end).length));
let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(g.state === "SUCCEEDED", "the group succeeded");
check(g.result?.total === Number(expected), `total Σx² = ${expected} (closed form)`);
check(g.result?.covered === N, "the partitions covered every element exactly once");
check(devices.size === 2, `partitions ran on both devices (${[...devices].join(", ")})`);
check(peak >= 2, `partitions ran in parallel (${peak} of ${K} running at one moment)`);

// Automatic split (max_partitions): the group host chooses how many partitions from both
// agents' free capacity and the expected time (120 s on one computer: worth splitting).
console.log("\nautomatic split (up to 8 partitions)");
let auto = await A.post(`/v1/rooms/${room.id}/jobs`, spec("sum-of-squares-auto", script, {
  mode: "DISTRIBUTED",
  partitions: null,
  max_partitions: 8,
  reduce: true,
  estimate: { class: "cpu-batch", reference_runtime_s: 120, work_units: null, long_running: false },
}));
console.log(`submitted group ${auto.id}: ${auto.spec.partitions} partitions chosen`);
auto = await follow(A, auto.id, { timeoutMs: 300000 });
const why = auto.decision?.summary ?? "";
const autoParts = (await Promise.all(auto.children.map((c) => A.get(`/v1/jobs/${c.id}`)))).filter((x) => x.kind === "partition");
const autoDevices = new Set(autoParts.map((p) => p.executions.find((e) => e.state === "SUCCEEDED")?.device_name));
console.log(`  ${why}; ran on ${[...autoDevices].join(", ")}`);
check(auto.state === "SUCCEEDED" && auto.result?.total === Number(expected), "the automatically split job computed the same total");
check(auto.result?.covered === N, "its partitions covered every element exactly once");
check(auto.spec.partitions >= 2 && autoParts.length === auto.spec.partitions && why.startsWith("Split into"),
  `it was split (${auto.spec.partitions} partitions) and the group says why`);
check(autoDevices.size === 2, "its partitions ran on both devices");
if (!ok) process.exit(1);
