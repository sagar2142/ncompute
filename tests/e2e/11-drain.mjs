// Scenario 11 — work is saved before a device stops it (08-migration-and-recovery.md §3).
//
// a) Owner revocation: the job has NO periodic checkpoints. The owner of A turns sharing off
//    mid-run. A saves a final checkpoint within the 10 s window, then stops; the job resumes
//    on B from that checkpoint (not from zero) and finishes bitwise identical.
// b) CRITICAL (SIMULATED temperature on A): periodic checkpoints every 30 s. After the first
//    one, A is driven CRITICAL. Its last checkpoint was measured < 5 s, so it saves a final
//    one before stopping; the job resumes on B from a step later than the periodic one.
//
// Agent A: --enable-fault-injection. Usage: node 11-drain.mjs <digest,loss> [a|b]
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, follow, sleep, spec, sharedCores } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const [refDigest, refLoss] = (process.argv[2] ?? "").split(",");
if (!refDigest) throw new Error("usage: node 11-drain.mjs <digest,loss> [a|b]");
const only = process.argv[3];

async function share(api, enabled) {
  const p = await api.get("/v1/sharing");
  return api.put("/v1/sharing", {
    ...p,
    enabled,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 4 * 2 ** 30 },
    storage: { max_bytes: 4 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] },
  });
}
const trainSpec = (name, interval) =>
  spec(name, script, {
    image: "ncompute/worker-pytorch:2.14.1-cpu",
    env: { TRAIN_STEP_SLEEP_S: "0.25" },
    resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    checkpoint: { adapter: "pytorch", interval_seconds: interval, replicas: 2 },
    placement: { prefer_device: aId, avoid_devices: [], pin_device: null },
  });

/** A device that just throttled de-escalates only after its hysteresis (≈ 30–40 s). */
async function waitHealthy(api, name) {
  for (let i = 0; i < 120; i++) {
    const t = await api.get("/v1/telemetry/latest");
    if (t.health.overall === "HEALTHY") {
      await sleep(6000); // …and until the control plane has heard it (one heartbeat interval)
      return;
    }
    if (i % 10 === 0) console.log(`  waiting for ${name} to be HEALTHY (now ${t.health.overall})`);
    await sleep(1000);
  }
  throw new Error(`${name} did not become HEALTHY`);
}

function verdict(label, done, view) {
  const r = done.result;
  const same = r && r.model_digest === refDigest && r.final_loss === Number(refLoss);
  console.log("  executions:", view.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(" | "));
  console.log("  checkpoints (newest first):", view.checkpoints.map((c) => `seq ${c.seq} e${c.epoch} step ${c.step}`).join(", "));
  console.log(`  ${label}: resumed_from_step=${r?.resumed_from_step} steps_run_in_this_execution=${r?.steps_run_in_this_execution}`);
  console.log(same ? `  VERIFIED (${label}): bitwise identical to the uninterrupted reference` : `  MISMATCH (${label})`);
  return r;
}

await A.del("/v1/test/telemetry-override").catch(() => {});
await share(A, true);
await share(B, true);
await sleep(7000);
await waitHealthy(A, "A");

let job, done, view;
if (only !== "b") {
console.log("— a) owner revocation, no periodic checkpoints");
job = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("drain-revocation", null));
let revokedAt = null;
let stepAtRevocation = null;
done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!revokedAt && j.state === "RUNNING" && j.lease_holder === aId && (j.progress?.fraction ?? 0) >= 0.3) {
      stepAtRevocation = j.progress.step;
      console.log(`  owner of A disables sharing at step ~${stepAtRevocation}`);
      revokedAt = Date.now();
      await share(A, false);
    }
  },
});
view = await A.get(`/v1/jobs/${job.id}`);
if (!revokedAt) {
  console.log("  NOT EXERCISED: the job never ran on A");
} else {
  const ra = verdict("revocation", done, view);
  console.log(ra?.resumed_from_step > 0 ? `  VERIFIED: resumed from step ${ra.resumed_from_step} although the job had no periodic checkpoints` : "  restarted from zero");
}
await share(A, true);
await sleep(8000);
await waitHealthy(A, "A");
}
if (only === "a") process.exit(0);

console.log("— b) CRITICAL temperature (SIMULATED), periodic checkpoints every 30 s");
job = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("drain-critical", 30));
let criticalAt = null;
try {
  done = await follow(A, job.id, {
    timeoutMs: 400000,
    onTick: async (j) => {
      if (!criticalAt && j.state === "RUNNING" && j.lease_holder === aId && j.checkpoints?.length >= 1 && (j.progress?.fraction ?? 0) >= 0.4) {
        console.log(`  SIMULATED CPU temperature 120 °C on A at step ~${j.progress.step} (periodic checkpoint at step ${j.checkpoints[0].step})`);
        criticalAt = Date.now();
        await A.post("/v1/test/telemetry-override", { cpu_temperature_c: 120 });
      }
    },
  });
} finally {
  await A.del("/v1/test/telemetry-override").catch(() => {});
}
view = await A.get(`/v1/jobs/${job.id}`);
if (!criticalAt) {
  console.log("  NOT EXERCISED: the job never ran on A past its first periodic checkpoint");
  process.exit(1);
}
console.log(`  container on A stopped; job re-placed (see executions)`);
const rb = verdict("critical", done, view);
const periodic = view.checkpoints.filter((c) => c.epoch === 1).map((c) => c.step).sort((x, y) => x - y);
console.log(
  rb?.resumed_from_step > (periodic[0] ?? 0)
    ? `  VERIFIED: final checkpoint at step ${rb.resumed_from_step} is newer than the periodic one at step ${periodic[0]}`
    : "  resumed from the periodic checkpoint only",
);
