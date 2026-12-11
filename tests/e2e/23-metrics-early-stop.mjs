// Scenario 23: experiment tracking and early stopping. A sweep of four trials (lr 0.3 or 0,
// two seeds each) records `loss` every second with ncompute.metric(step=...); the two trials
// with lr=0 never learn. With stop_early (median stopping rule, from step 3, against at least
// 2 other trials) the group host stops those while the others run, as "Stopped early: …".
// (The rule stops a trial whose best value is worse than the median of the others' at the same
// step, so with one weak trial among three learners the slowest learner would be stopped too.)
// Verifies: the weak trials were stopped before their last step and well before the others
// ended; the sweep still succeeded; every trial's curve is available for charts
// (GET /v1/jobs/{id}/metrics).
import { A_DIR, agent, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
await shareForTest(A, 4, 4);
await sleep(5000);
await waitSchedulable(A, "agent-a");

const STEPS = 40;
const script = `
import json, os, time, ncompute
params = json.loads(os.environ["NC_PARAMETERS"])
lr = params["lr"]
loss = 1.0
for step in range(${STEPS}):
    loss = loss * (1 - lr) + (0.02 if lr == 0 else 0)
    ncompute.metric(loss=loss, step=step)
    ncompute.progress((step + 1) / ${STEPS})
    time.sleep(1)
ncompute.result({"loss": loss, "steps": ${STEPS}})
`;
let g = await A.post(`/v1/rooms/${room.id}/jobs`, spec("tune", script, {
  mode: "DISTRIBUTED",
  partitions: 4,
  plan: { kind: "sweep", parameters: { lr: [0.3, 0], seed: [1, 2] }, stop_early: { metric: "loss", goal: "min", after_steps: 3, min_trials: 2 } },
  resources: { cpu_millicores: 500, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
  max_retries: 0,
}));
g = await follow(A, g.id, { timeoutMs: 400000 });
const trials = await Promise.all(g.children.map((c) => A.get(`/v1/jobs/${c.id}`)));
const lrOf = (t) => JSON.parse(t.spec.env.NC_PARAMETERS).lr;
const weak = trials.filter((t) => lrOf(t) === 0);
const strong = trials.filter((t) => lrOf(t) !== 0);
const metrics = await A.get(`/v1/jobs/${g.id}/metrics`);
const curve = (t) => metrics.runs.find((r) => r.job_id === t.id)?.series?.loss ?? [];
for (const t of trials) {
  const c = curve(t);
  console.log(`  trial ${t.spec.env.NC_PARAMETERS}: ${t.state}, ${c.length} points, last ${c.at(-1)?.join(" → ")}${t.error ? ` (${t.error})` : ""}`);
}

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(weak.length === 2 && weak.every((t) => t.state === "CANCELLED" && /^Stopped early: best loss/.test(t.error ?? "")), "the trials that do not learn were stopped early");
check(weak.every((t) => curve(t).length > 0 && curve(t).at(-1)[0] < STEPS - 1), "they were stopped before their last step");
const endedAt = (t) => Date.parse(t.finished_at);
const lastWeak = Math.max(...weak.map(endedAt));
check(strong.length === 2 && strong.every((t) => t.state === "SUCCEEDED" && endedAt(t) - lastWeak > 5000), "the others ran on and finished later");
check(g.state === "SUCCEEDED", "the sweep succeeded (a trial stopped early is not a failure)");
check(strong.every((t) => curve(t).length === STEPS), "every step of the other trials was recorded");
if (!ok) process.exit(1);
