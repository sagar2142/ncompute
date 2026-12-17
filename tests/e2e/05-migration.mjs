// Scenario 5 — the spec's "first real-world test", on one machine:
// start a PyTorch training job on A, checkpoint after partial completion, migrate to B,
// transfer the checkpoint peer-to-peer, restore on B, continue WITHOUT restarting from
// zero, complete, and verify integrity + ownership. Correctness check: the migrated run's
// final weights are bitwise identical to an uninterrupted reference run.
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, follow, sleep, spec, sharedCores } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME).id;
const bId = room.devices.find((d) => d.name === B_NAME).id;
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
await sleep(7000);

const trainSpec = (name, pin) =>
  spec(name, script, {
    image: "ncompute/worker-pytorch:2.14.1-cpu",
    resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 2 },
    placement: { prefer_device: null, avoid_devices: [], pin_device: pin },
  });

console.log("— reference run (uninterrupted, on A)");
let ref = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-reference", aId));
ref = await follow(A, ref.id, { timeoutMs: 300000 });
console.log("  reference result:", JSON.stringify(ref.result));

console.log("— migrated run (starts on A, migrates to B at ~30%)");
let job = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-migrated", null));
// Ensure it starts on A: pin-free job prefers least-loaded; wait for RUNNING and note holder.
let requested = false;
let migration = null;
const done = await follow(A, job.id, {
  timeoutMs: 300000,
  onTick: async (j) => {
    if (!requested && j.state === "RUNNING" && (j.progress?.fraction ?? 0) >= 0.3) {
      const dest = j.lease_holder === aId ? bId : aId;
      const destName = j.lease_holder === aId ? B_NAME : "agent A";
      console.log(`  requesting migration ${j.lease_holder_name} → ${destName} at step ${j.progress.step}`);
      migration = await A.post(`/v1/jobs/${j.id}/migrate`, { dest_device: dest, reason: "e2e: manual migration" });
      requested = true;
    }
  },
});
const view = await A.get(`/v1/jobs/${job.id}`);
const m = view.migrations[0];
console.log(`\nmigration ${m.state}: ${m.source_name} (epoch ${m.from_epoch}) → ${m.dest_name} (epoch ${m.to_epoch})`);
for (const e of m.events) console.log(`  ${new Date(e.at).toISOString().slice(11, 23)}  ${(e.from_state ?? "").padEnd(22)} → ${e.to_state}`);
const ckm = m.metrics.checkpoint ?? {};
const rst = m.metrics.restore ?? {};
console.log("metrics:");
console.log(`  checkpoint: seq ${ckm.seq}, ${ckm.size_bytes} B logical, ${ckm.new_bytes} B new, create ${ckm.create_ms} ms`);
console.log(`  transfer:   ${JSON.stringify(rst.transfer)}`);
console.log(`  restore:    ${rst.restore_ms} ms (launch → verified restored state)`);
console.log(`  interruption (upper bound, pause → resume): ${m.metrics.interruption_upper_bound_ms} ms`);
console.log("executions:", view.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));
console.log("checkpoints:", view.checkpoints.map((c) => `seq ${c.seq} e${c.epoch} ${c.size_bytes} B holders [${c.holders.join(", ")}]`).join("; "));
console.log("result:", JSON.stringify(done.result));
const r = done.result;
const ok = r && r.model_digest === ref.result.model_digest && r.final_loss === ref.result.final_loss;
console.log(ok ? "VERIFIED: migrated run is bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
console.log(r && r.resumed_from_step > 0 ? `VERIFIED: continued from step ${r.resumed_from_step}, not from zero (${r.steps_run_in_this_execution} steps run after migration)` : "did not resume");
