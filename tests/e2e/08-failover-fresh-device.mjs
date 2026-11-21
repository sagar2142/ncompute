// Scenario 8: a fresh device C runs a checkpointed training job and dies. Expect the job to
// go straight to a healthy device (C is "suspected failed", not re-granted), resume from the
// replicated checkpoint, and finish bitwise identical.
import { execSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { agent, A_DIR, follow, sleep, spec } from "./agent.mjs";

const REF = process.argv[2].split(",");
const C_DIR = process.env.NC_E2E_C_DIR ?? "C:/dev/ncompute-e2e/agent-c";
const A = agent(A_DIR);
const C = agent(C_DIR);
const room = (await A.get("/v1/rooms"))[0];

// C joins: signed in as bob (room member), shares itself with test limits.
await C.post("/v1/account/sign-in", { control_plane_url: "http://127.0.0.1:47700", email: "bob@ncompute.local", password: "device-b-dev-password", create_account: false });
const p = await C.get("/v1/sharing");
await C.put("/v1/sharing", { ...p, enabled: true, cpu: { max_cores: 4, max_utilization_pct: 100 }, memory: { max_bytes: 4 * 2 ** 30 }, storage: { max_bytes: 4 * 2 ** 30 }, power: { allow_on_battery: true, min_battery_pct: 40 }, workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] } });
await C.post(`/v1/rooms/${room.id}/share-this-device`);
await sleep(8000);
const cId = (await A.get(`/v1/rooms`))[0].devices.find((d) => d.name === "agent-c").id;

const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("train-failover-c", script, {
  image: "ncompute/worker-pytorch:2.5-cpu",
  resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "pytorch", interval_seconds: 5, replicas: 2 },
  placement: { prefer_device: cId, avoid_devices: [], pin_device: null },
}));
let killedAt = null;
const done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!killedAt && j.state === "RUNNING" && j.lease_holder_name === "agent-c" && (j.progress?.fraction ?? 0) >= 0.45) {
      execSync(`taskkill /F /PID ${JSON.parse(readFileSync(join(C_DIR, "agent.json"), "utf8")).pid}`);
      killedAt = Date.now();
      console.log(`  KILLED agent-c at step ${j.progress.step}`);
    }
  },
});
const v = await A.get(`/v1/jobs/${job.id}`);
console.log("executions:", v.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));
const e2 = v.executions.find((e) => e.epoch === 2);
if (e2 && killedAt) console.log(`re-granted to ${e2.device_name} ${((new Date(e2.granted_at) - killedAt) / 1000).toFixed(1)} s after the kill`);
const r = done.result;
console.log("result:", JSON.stringify(r));
console.log(v.executions.filter((e) => e.device_name === "agent-c").length === 1 ? "VERIFIED: the dead device was not re-granted the job" : "dead device was re-granted");
console.log(r?.model_digest === REF[0] && r?.final_loss === Number(REF[1]) ? "VERIFIED: bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
console.log(r?.resumed_from_step > 0 ? `VERIFIED: resumed from replicated checkpoint at step ${r.resumed_from_step}` : "restarted from zero");
