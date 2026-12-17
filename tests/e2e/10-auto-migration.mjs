// Scenario 10 — automatic migration from sustained throttling (Phases 10–11).
//
// A PyTorch training job runs on A. Fault injection makes A report firmware passive cooling
// at 50% (a SIMULATED CPU throttle; the hardware is not heated). Nobody requests a migration:
// the control plane's rebalancer must notice the sustained THROTTLING, check the destination
// and the cost model, and move the job to B. The job must finish bitwise identical to an
// uninterrupted run, continuing from its checkpoint.
//
// Control plane: --rebalance-interval-s 3 --throttle-sustain-s 15 --migration-budget-min-per-hour 10
// (shortened for the test; the default hourly budget allows one such move per hour here).
// Agent A: --enable-fault-injection.
// Usage: node 10-auto-migration.mjs [<digest,loss> of an uninterrupted reference run]
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, follow, sleep, spec, sharedCores } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");

for (const api of [A, B]) {
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 4 * 2 ** 30 },
    storage: { max_bytes: 4 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] },
  });
}
await A.del("/v1/test/telemetry-override").catch(() => {});
await sleep(7000);
// A device that just throttled de-escalates only after its hysteresis (≈ 30–40 s).
for (let i = 0; (await A.get("/v1/telemetry/latest")).health.overall !== "HEALTHY"; i++) {
  if (i > 120) throw new Error("A did not become HEALTHY");
  await sleep(1000);
}

const trainSpec = (name, extra = {}) =>
  spec(name, script, {
    image: "ncompute/worker-pytorch:2.14.1-cpu",
    env: { TRAIN_STEP_SLEEP_S: "0.25" },
    resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    // REPLICAS=1 makes the destination pull the checkpoint (exercises the measured-link cost).
    checkpoint: { adapter: "pytorch", interval_seconds: 10, replicas: Number(process.env.REPLICAS ?? 2) },
    estimate: { class: "train", reference_runtime_s: 110, work_units: null, long_running: false },
    ...extra,
  });

let reference;
if (process.argv[2]) {
  const [model_digest, loss] = process.argv[2].split(",");
  reference = { model_digest, final_loss: Number(loss) };
  console.log(`reference (given): ${model_digest.slice(0, 16)}… loss ${loss}`);
} else {
  console.log("— reference run (uninterrupted, on A)");
  let ref = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-reference", {
    placement: { prefer_device: null, avoid_devices: [], pin_device: aId },
  }));
  ref = await follow(A, ref.id, { timeoutMs: 400000 });
  reference = ref.result;
  console.log("  reference result:", JSON.stringify(reference));
}

console.log("— run that A will throttle under (prefers A; no manual migration)");
let job = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-auto", {
  placement: { prefer_device: aId, avoid_devices: [], pin_device: null },
}));
const t0 = Date.now();
let throttledAt = null;
let migrationSeenAt = null;
let done;
try {
  done = await follow(A, job.id, {
    timeoutMs: 400000,
    onTick: async (j) => {
      if (!throttledAt && j.state === "RUNNING" && j.lease_holder === aId && (j.progress?.fraction ?? 0) >= 0.1) {
        console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  SIMULATED throttle on A: firmware passive cooling 50% (step ${j.progress.step})`);
        await A.post("/v1/test/telemetry-override", { cpu_passive_limit_pct: 50 });
        throttledAt = Date.now();
      }
      if (throttledAt && !migrationSeenAt && j.migrations?.length) {
        migrationSeenAt = Date.now();
        const m = j.migrations[0];
        console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  migration started by ${m.automatic ? "the REBALANCER" : "a person"}: ${m.reason}`);
      }
    },
  });
} finally {
  await A.del("/v1/test/telemetry-override").catch(() => {});
}

const view = await A.get(`/v1/jobs/${job.id}`);
const m = view.migrations[0];
if (!m) {
  console.log("NO MIGRATION happened");
  process.exit(1);
}
console.log(`\nmigration ${m.state} (${m.automatic ? "automatic" : "manual"}): ${m.source_name} (epoch ${m.from_epoch}) → ${m.dest_name} (epoch ${m.to_epoch})`);
for (const e of m.events) console.log(`  ${new Date(e.at).toISOString().slice(11, 23)}  ${(e.from_state ?? "").padEnd(22)} → ${e.to_state}`);
const rb = m.metrics.rebalance ?? {};
console.log("why:", rb.trigger_detail, "|", rb.decision?.reason);
console.log("cost model inputs:", JSON.stringify(rb.inputs));
console.log("basis:", JSON.stringify(rb.basis));
console.log(`detection: throttle injected → migration started ${((migrationSeenAt - throttledAt) / 1000).toFixed(1)} s (sustain 15 s + confirmations + heartbeat/poll latency)`);
const rst = m.metrics.restore ?? {};
console.log(`transfer: ${JSON.stringify(rst.transfer)}; restore ${rst.restore_ms} ms; interruption (upper bound) ${m.metrics.interruption_upper_bound_ms} ms`);
console.log("executions:", view.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));

const log = await A.get(`/v1/rooms/${room.id}/rebalance`);
console.log("rebalancer decisions for this job (oldest first):");
for (const d of log.filter((x) => x.job_id === job.id).reverse()) {
  console.log(`  ${new Date(d.at).toISOString().slice(11, 19)}  ${d.trigger}  ${d.outcome.toUpperCase().padEnd(7)} ${d.reason}`);
}

const r = done.result;
console.log("result:", JSON.stringify(r));
const same = r && r.model_digest === reference.model_digest && r.final_loss === reference.final_loss;
console.log(same ? "VERIFIED: automatically migrated run is bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
console.log(m.automatic && m.state === "COMPLETED" ? "VERIFIED: the rebalancer started the migration; no person requested it" : "NOT automatic / not completed");
console.log(r && r.resumed_from_step > 0 ? `VERIFIED: continued from step ${r.resumed_from_step}, not from zero` : "did not resume");
