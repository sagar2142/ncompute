// Scenario 18 (0.4.0 jobs through a live group): the job kinds the desktop editor submits,
// run by the control plane on both agents' sandboxes instead of a local fake:
//   a) a Bash script and a Node.js script, results checked against local recomputation;
//   b) a Node.js sweep limited to one chosen computer (placement.only_devices): every trial
//      runs there, each with the right parameter combination;
//   c) a Bash batch over CSV rows on both computers where two rows fail, then a rerun of only
//      the failed items (as the job view's "Rerun failed" builds it): the rerun runs exactly
//      those rows and the rows that succeeded do not run again;
//   d) a Python sweep where one trial fails, then a rerun of only that trial (`trials`), and a
//      rerun of that rerun, so trial numbers stay relative to the full grid;
//   e) Python @ncompute.remote from the SDK through agent A's local API, limited to B by name,
//      with .map and a call that raises.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, B_REMOTE, follow, REPO, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const PYTHON_IMAGE = "ncompute/worker-python:3.12-cpu";
const NODE_IMAGE = "ncompute/worker-node:26";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;
// A group of real computers can hold two entries with one name (a laptop that joined again).
const bRef = B_REMOTE ? bId : B_NAME;
const aDev = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c");

// Both owners opt in and allow the Node.js image (new groups get it by default; the test
// devices start from the bare policy).
for (const api of [A, B]) {
  await shareForTest(api);
  const p = await api.get("/v1/sharing");
  if (p.workloads) {
    await api.put("/v1/sharing", {
      ...p,
      workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"] },
    });
  }
}
await sleep(7000);
await waitSchedulable(A, aDev.name);
await waitSchedulable(B, B_NAME);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const submit = (s) => A.post(`/v1/rooms/${room.id}/jobs`, s);
const stagesOf = async (g) => (await Promise.all(g.children.map((c) => A.get(`/v1/jobs/${c.id}`)))).filter((s) => s.kind === "partition");
const ranOn = (job) => job.executions.find((e) => e.state === "SUCCEEDED")?.device_name ?? job.executions.at(-1)?.device_name;
const NOT_OK = ["FAILED", "CANCELLED"];
/** Same values, key order ignored. */
const sameValues = (x, y) => {
  const canon = (v) => JSON.stringify(Object.fromEntries(Object.entries(v ?? {}).sort(([a], [b]) => a.localeCompare(b))));
  return canon(x) === canon(y);
};

/** A job as the desktop editor submits it: runtime command, inline entry file, plan, placement. */
function editorJob(name, { runtime, code, plan, only = [], env = {}, retries = 0 }) {
  const file = runtime === "bash" ? "run.sh" : runtime === "node" ? "main.mjs" : "main.py";
  const command = runtime === "bash" ? ["bash", "/nc/in/run.sh"] : runtime === "node" ? ["node", "/nc/in/main.mjs"] : [];
  const count = plan ? planCount(plan) : 1;
  return spec(name, "", {
    image: runtime === "node" ? NODE_IMAGE : PYTHON_IMAGE,
    command,
    env,
    inline_files: { [file]: code },
    mode: plan ? "DISTRIBUTED" : "REMOTE",
    partitions: plan ? count : null,
    reduce: false,
    plan: plan ?? null,
    max_retries: retries,
    collect_outputs: true,
    placement: { prefer_device: null, avoid_devices: [], pin_device: only.length === 1 ? only[0] : null, only_devices: only },
  });
}

/** Number of trials (crates/nc-core/src/workspace.rs JobPlan::count). */
function planCount(plan) {
  if (plan.kind === "batch") return plan.items.length;
  return plan.trials?.length ?? Object.values(plan.parameters).reduce((n, v) => n * v.length, 1);
}

/** The combination a sweep partition runs (JobPlan::item: keys sorted, last key varies fastest). */
function sweepItem(plan, partition) {
  let index = plan.trials ? plan.trials[partition] : partition;
  const values = {};
  for (const key of Object.keys(plan.parameters).sort().reverse()) {
    const options = plan.parameters[key];
    values[key] = options[index % options.length];
    index = Math.floor(index / options.length);
  }
  return values;
}

/** The job view's "Rerun failed" (apps/desktop/src/lib/rerun.ts failedOnly), on the spec. */
function failedOnly(job, stages) {
  const failed = stages.filter((s) => NOT_OK.includes(s.state)).map((s) => s.partition).sort((x, y) => x - y);
  const plan = job.spec.plan;
  const next = plan.kind === "batch"
    ? { kind: "batch", items: failed.map((i) => plan.items[i]) }
    : { ...plan, trials: failed.map((i) => (plan.trials ? plan.trials[i] : i)) };
  return { failed, spec: { ...job.spec, plan: next, partitions: failed.length } };
}

// ── a) Bash and Node.js scripts ─────────────────────────────────────────────────────────
console.log("\na) Bash and Node.js scripts");
const bashScript = `#!/usr/bin/env bash
set -euo pipefail
progress() { echo "##NC {\\"event\\":\\"progress\\",\\"fraction\\":$1}"; }
total=0
for i in $(seq 1 200); do
  total=$((total + i * i))
  [ $((i % 50)) -eq 0 ] && progress "$(awk -v i="$i" 'BEGIN { print i / 200 }')"
done
printf '{"sum_of_squares": %d, "bash": "%s", "user": "%s"}\\n' "$total" "$BASH_VERSION" "$(id -u)" > /nc/out/result.json
`;
const bash = await follow(A, (await submit(editorJob("bash-script", { runtime: "bash", code: bashScript }))).id);
console.log(`  bash: ${bash.state} on ${ranOn(bash)} → ${JSON.stringify(bash.result)}`);
check(bash.state === "SUCCEEDED" && bash.result?.sum_of_squares === (200 * 201 * 401) / 6, "Bash script result (Σi², i ≤ 200)");
check(bash.result?.user && bash.result.user !== "0", `Bash ran as a non-root user (uid ${bash.result?.user})`);

const nodeScript = `import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";
const n = 300_000;
const hash = createHash("sha256");
const word = Buffer.alloc(8);
for (let i = 0; i < n; i++) {
  word.writeBigUInt64LE(BigInt(i));
  hash.update(word);
  if (i % 100_000 === 0) console.log("##NC " + JSON.stringify({ event: "progress", fraction: i / n }));
}
writeFileSync("/nc/out/result.json", JSON.stringify({ sha256: hash.digest("hex"), n, node: process.version }));
`;
const node = await follow(A, (await submit(editorJob("node-script", { runtime: "node", code: nodeScript }))).id);
const h = createHash("sha256");
for (let i = 0; i < 300_000; i++) {
  const w = Buffer.alloc(8);
  w.writeBigUInt64LE(BigInt(i));
  h.update(w);
}
console.log(`  node: ${node.state} on ${ranOn(node)} → ${node.result?.node} ${node.result?.sha256?.slice(0, 16)}…`);
check(node.state === "SUCCEEDED" && node.result?.sha256 === h.digest("hex"), "Node.js script result matches local recomputation");
check(/^v26\./.test(node.result?.node ?? ""), `Node.js job ran on Node.js 26 (${node.result?.node})`);

// ── b) Node.js sweep limited to B ───────────────────────────────────────────────────────
console.log(`\nb) Node.js sweep on ${B_NAME} only`);
const sweepPlan = { kind: "sweep", parameters: { k: [1, 2], n: [10, 100, 1000] } };
const nodeSweep = `import { writeFileSync } from "node:fs";
const params = JSON.parse(process.env.NC_PARAMETERS);
let sum = 0;
for (let i = 0; i < params.n; i++) sum += i * params.k;
writeFileSync("/nc/out/result.json", JSON.stringify({ params, sum }));
`;
let sweep = await submit(editorJob("node-sweep-on-b", { runtime: "node", code: nodeSweep, plan: sweepPlan, only: [bId] }));
sweep = await follow(A, sweep.id, { timeoutMs: 300000 });
const sweepStages = await stagesOf(sweep);
for (const s of sweepStages) console.log(`  trial ${s.partition}: ${s.state} on ${ranOn(s)} ${JSON.stringify(s.result)}`);
check(sweep.state === "SUCCEEDED" && sweepStages.length === 6, "all 6 trials succeeded");
check(sweepStages.every((s) => ranOn(s) === B_NAME), `every trial ran on the chosen computer (${B_NAME})`);
check(sweepStages.every((s) => {
  const want = sweepItem(sweepPlan, s.partition);
  return sameValues(s.result?.params, want) && s.result?.sum === (want.k * want.n * (want.n - 1)) / 2;
}), "each trial got its own parameter combination and computed it correctly");

// ── c) Bash batch with failing rows, then rerun only the failed items ──────────────────
console.log("\nc) Bash batch over CSV rows, two rows fail, rerun only those");
const rows = ["a", "b", "c", "d", "e", "f"].map((name, i) => ({ kind: "row", values: { name, x: String(i + 1) } }));
const bashBatch = `#!/usr/bin/env bash
set -euo pipefail
name=$(python3 -c 'import json, os; print(json.loads(os.environ["NC_BATCH_ITEM"])["values"]["name"])')
x=$(python3 -c 'import json, os; print(json.loads(os.environ["NC_BATCH_ITEM"])["values"]["x"])')
case ",\${FAIL_ROWS:-}," in *",$name,"*) echo "row $name: failing on purpose" >&2; exit 3;; esac
printf '{"name": "%s", "cube": %d}\\n' "$name" $((x * x * x)) > /nc/out/result.json
`;
let batch = await submit(editorJob("bash-batch", { runtime: "bash", code: bashBatch, plan: { kind: "batch", items: rows }, env: { FAIL_ROWS: "b,e" } }));
batch = await follow(A, batch.id, { timeoutMs: 300000 });
const batchStages = await stagesOf(batch);
for (const s of batchStages) console.log(`  row ${rows[s.partition].values.name}: ${s.state} on ${ranOn(s) ?? "-"}`);
const failedRows = batchStages.filter((s) => NOT_OK.includes(s.state)).map((s) => rows[s.partition].values.name).sort();
check(batch.state !== "SUCCEEDED", `the batch did not succeed (${batch.state}) with two failing rows`);
check(batchStages.filter((s) => s.state === "FAILED").map((s) => rows[s.partition].values.name).sort().join() === "b,e",
  `exactly rows b and e failed (${failedRows.join(", ")} did not succeed)`);
// Where every row ran, the failing ones as well: a faster computer rightly takes more rows.
const batchDevices = new Set(batchStages.map(ranOn).filter(Boolean));
check(batchDevices.size === 2, `the batch spread over both computers (${[...batchDevices].join(", ")})`);

const rerunBatch = failedOnly(batch, batchStages);
const fixed = { ...rerunBatch.spec, name: "bash-batch (rerun failed)", env: { ...rerunBatch.spec.env, FAIL_ROWS: "" } };
let rerun = await submit(fixed);
rerun = await follow(A, rerun.id, { timeoutMs: 300000 });
const rerunStages = await stagesOf(rerun);
const rerunNames = rerunStages.map((s) => s.result?.name).sort();
for (const s of rerunStages) console.log(`  rerun item ${s.partition}: ${s.state} on ${ranOn(s)} ${JSON.stringify(s.result)}`);
check(rerun.state === "SUCCEEDED", "the rerun succeeded");
check(rerunStages.length === failedRows.length && rerunNames.join() === failedRows.join(), `the rerun ran only the rows that did not succeed (${rerunNames.join(", ")})`);
check(rerunStages.every((s) => {
  const x = Number(rows.find((r) => r.values.name === s.result?.name)?.values.x);
  return s.result?.cube === x ** 3;
}), "each rerun row computed its own value");

// ── d) Python sweep: one trial fails, rerun only it, then a rerun of the rerun ─────────
console.log("\nd) Python sweep, rerun the failed trial, rerun that rerun");
const pyPlan = { kind: "sweep", parameters: { lr: [0.1, 0.01], width: [8, 16, 32] } };
const pySweep = `import json, os
import ncompute
p = json.loads(os.environ["NC_PARAMETERS"])
if p["width"] == 16 and p["lr"] == 0.01 and os.environ.get("FIXED") != "1":
    raise SystemExit("trial lr=0.01 width=16 fails on purpose")
ncompute.result({"params": p, "score": p["width"] * p["lr"]})
`;
let py = await submit(editorJob("python-sweep", { runtime: "python", code: pySweep, plan: pyPlan }));
py = await follow(A, py.id, { timeoutMs: 300000 });
const pyStages = await stagesOf(py);
const pyFailed = pyStages.filter((s) => NOT_OK.includes(s.state)).map((s) => s.partition);
const failingTrial = [0, 1, 2, 3, 4, 5].find((i) => { const v = sweepItem(pyPlan, i); return v.width === 16 && v.lr === 0.01; });
check(pyFailed.length === 1 && pyFailed[0] === failingTrial, `only trial ${failingTrial} (lr=0.01, width=16) failed (${pyFailed.join(", ")})`);

// First rerun: still broken (FIXED unset) → fails again, as a rerun with the same code would.
const r1 = failedOnly(py, pyStages);
let py1 = await follow(A, (await submit({ ...r1.spec, name: "python-sweep (rerun 1)" })).id, { timeoutMs: 300000 });
const py1Stages = await stagesOf(py1);
check(JSON.stringify(py1.spec.plan.trials) === JSON.stringify([failingTrial]) && py1Stages.length === 1, `rerun 1 ran only trial ${failingTrial}`);
check(py1Stages[0]?.state === "FAILED", "rerun 1 failed again with the unchanged code");
// Second rerun (a rerun of the rerun) with the fix: positions map back to the full grid.
const r2 = failedOnly(py1, py1Stages);
let py2 = await follow(A, (await submit({ ...r2.spec, name: "python-sweep (rerun 2)", env: { ...r2.spec.env, FIXED: "1" } })).id, { timeoutMs: 300000 });
const py2Stages = await stagesOf(py2);
console.log(`  rerun 2: ${py2.state}, trials ${JSON.stringify(py2.spec.plan.trials)} → ${JSON.stringify(py2Stages[0]?.result)}`);
check(py2.state === "SUCCEEDED" && JSON.stringify(py2.spec.plan.trials) === JSON.stringify([failingTrial]),
  `the rerun of the rerun ran trial ${failingTrial} of the full grid and succeeded`);
check(sameValues(py2Stages[0]?.result?.params, sweepItem(pyPlan, failingTrial)), "it got that trial's parameters (lr=0.01, width=16)");

// ── e) Python @ncompute.remote through agent A, limited to B ───────────────────────────
console.log(`\ne) @ncompute.remote on ${B_NAME}`);
const python = process.env.NC_E2E_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const dir = mkdtempSync(join(tmpdir(), "nc-remote-"));
const program = join(dir, "remote_e2e.py");
writeFileSync(program, `import json, sys
sys.path.insert(0, ${JSON.stringify(join(REPO, "python", "ncompute-sdk", "src"))})
import ncompute

@ncompute.remote(group=${JSON.stringify(room.name)}, computers=[${JSON.stringify(bRef)}], cpu=0.5, memory="256 MiB", retries=0)
def collatz_steps(n, limit=10_000):
    steps = 0
    while n != 1 and steps < limit:
        n = n // 2 if n % 2 == 0 else 3 * n + 1
        steps += 1
    return {"steps": steps}

@ncompute.remote(group=${JSON.stringify(room.name)}, computers=[${JSON.stringify(bRef)}], cpu=0.5, memory="256 MiB", retries=0)
def divide(a, b):
    return a / b

one = collatz_steps.submit(27)
many = collatz_steps.map([1, 6, 7])
out = {"one": one.result(timeout=240), "one_id": one.id, "many": [j.result(timeout=240) for j in many], "many_ids": [j.id for j in many]}
try:
    divide(1, 0)
    out["error"] = None
except ncompute.RemoteError as e:
    out["error"] = str(e)
    out["error_logs"] = e.logs[-3:]
print("RESULT " + json.dumps(out))
`);
const run = spawnSync(python, ["-I", program], {
  env: { ...process.env, NC_AGENT_ENDPOINT: join(A_DIR, "agent.json") },
  encoding: "utf8",
  timeout: 600000,
});
rmSync(dir, { recursive: true, force: true });
const line = run.stdout?.split("\n").find((l) => l.startsWith("RESULT "));
if (!line) {
  console.log(run.stdout, run.stderr, run.error ?? "");
  check(false, `@ncompute.remote program ran (exit ${run.status})`);
} else {
  const out = JSON.parse(line.slice(7));
  const remoteJobs = await Promise.all([out.one_id, ...out.many_ids].map((id) => A.get(`/v1/jobs/${id}`)));
  console.log(`  collatz(27) = ${JSON.stringify(out.one)}; map → ${JSON.stringify(out.many)}; divide(1, 0) → ${out.error}`);
  check(out.one?.steps === 111 && JSON.stringify(out.many.map((m) => m.steps)) === "[0,8,16]", "return values came back (collatz steps 111; 0, 8, 16)");
  check(remoteJobs.every((j) => ranOn(j) === B_NAME), `every remote call ran on ${B_NAME} (${remoteJobs.map(ranOn).join(", ")})`);
  check(remoteJobs.every((j) => j.spec.placement.only_devices?.length === 1 && j.spec.placement.only_devices[0] === bId), "the SDK limited the calls to B by its name");
  check(/ZeroDivisionError: division by zero/.test(out.error ?? ""), "a remote exception came back as RemoteError naming the exception it raised");
}

if (!ok) process.exit(1);
