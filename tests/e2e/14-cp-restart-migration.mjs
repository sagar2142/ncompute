// Scenario 14: control-plane restart in the middle of a migration. A PyTorch job migrates
// A → B; two seconds into the migration (destination pre-warming) the control plane is
// killed and restarted 4 s later. Commands and acknowledgements sent during the outage must
// get through afterwards (durable commands, ack retries), so the migration completes rather
// than timing out, and the result stays bitwise identical to an uninterrupted run.
//   node tests/e2e/14-cp-restart-migration.mjs <digest,loss>     (reference from 05)
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, controlPlane, follow, sleep, spec, sharedCores } from "./agent.mjs";

const REF = process.argv[2]?.split(",");
if (!REF) throw new Error("usage: 14-cp-restart-migration.mjs <digest,loss>");
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const bId = room.devices.find((d) => d.name === B_NAME).id;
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

const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("train-cp-restart", readFileSync(new URL("./train.py", import.meta.url), "utf8"), {
  image: "ncompute/worker-pytorch:2.14.1-cpu",
  resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 1 },
  placement: { prefer_device: null, avoid_devices: [], pin_device: aId },
}));
let restarted = false;
const done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!restarted && j.state === "RUNNING" && (j.progress?.fraction ?? 0) >= 0.3) {
      restarted = true;
      await A.post(`/v1/jobs/${j.id}/migrate`, { dest_device: bId, reason: "e2e: control-plane restart" });
      await sleep(2000);
      controlPlane.stop();
      await controlPlane.waitDown(A);
      console.log("  control plane killed mid-migration");
      await sleep(4000);
      controlPlane.start();
      await controlPlane.waitUp(A);
      console.log("  control plane restarted");
    }
  },
});
const m = (await A.get(`/v1/rooms/${room.id}/migrations`)).find((x) => x.job_id === job.id);
console.log(`migration ${m?.state}: ${m?.events.map((e) => e.to_state).join(" → ")}`);
console.log(`  interruption (pause → resume): ${m?.metrics?.interruption_upper_bound_ms} ms; error: ${m?.error ?? "none"}`);
const ok1 = m?.state === "COMPLETED";
const ok2 = done.result?.model_digest === REF[0] && String(done.result?.final_loss) === REF[1];
console.log(`${ok1 ? "VERIFIED" : "FAILED"}: migration completed across the restart`);
console.log(`${ok2 ? "VERIFIED" : "FAILED"}: bitwise identical to the reference`);
if (!(ok1 && ok2)) process.exit(1);
