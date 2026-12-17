// Scenario 8: a fresh device C runs a checkpointed training job and dies. Expect the job to
// go straight to a healthy device (C is "suspected failed", not re-granted), resume from the
// replicated checkpoint, and finish bitwise identical.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { agent, A_DIR, follow, freePorts, sleep, spec, killPid, C_DIR, sharedCores, signIn, startAgent } from "./agent.mjs";

const REF = process.argv[2].split(",");
const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];

// C joins: started here, its own account, invited into the room, shared with test limits.
const ports = await freePorts();
await startAgent({ dir: C_DIR, name: "agent-c", apiPort: ports.api, quicPort: ports.quic });
const C = agent(C_DIR);
console.log(`agent-c: ${await signIn(C, "owner-c@e2e.test")}`);
if (!(await C.get("/v1/rooms")).some((r) => r.id === room.id)) {
  const { code } = await A.post(`/v1/rooms/${room.id}/invites`);
  await C.post("/v1/rooms/join", { invite_code: code });
}
const p = await C.get("/v1/sharing");
await C.put("/v1/sharing", { ...p, enabled: true, cpu: { max_cores: await sharedCores(C), max_utilization_pct: 100 }, memory: { max_bytes: 4 * 2 ** 30 }, storage: { max_bytes: 4 * 2 ** 30 }, power: { allow_on_battery: true, min_battery_pct: 40 }, workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] } });
await C.post(`/v1/rooms/${room.id}/share-this-device`);
let cId = null;
for (const t0 = Date.now(); !cId; await sleep(1000)) {
  cId = (await A.get("/v1/devices")).find((d) => d.name === "agent-c" && d.online)?.id;
  if (!cId && Date.now() - t0 > 60000) throw new Error("agent-c did not come online in the room");
}

const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const trainSpec = spec("train-failover-c", script, {
  image: "ncompute/worker-pytorch:2.14.1-cpu",
  resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "pytorch", interval_seconds: 5, replicas: 2 },
  placement: { prefer_device: cId, avoid_devices: [], pin_device: null },
});

// A device that just joined is placed only once its health and sharing reached the group:
// ask for a dry-run placement (as C) until C would be chosen, and say why if it never is.
for (const t0 = Date.now(); ; await sleep(2000)) {
  const { decision } = await C.post(`/v1/rooms/${room.id}/jobs/estimate`, trainSpec);
  if (decision.chosen === cId) break;
  if (Date.now() - t0 > 90000) {
    const c = decision.candidates.find((x) => x.device_id === cId);
    console.log(`NOT EXERCISED: agent-c was never chosen (${c ? c.rejections.join("; ") || "eligible, scored lower" : "not a candidate"})`);
    process.exit(1);
  }
}

// C submits it: its own job runs on it (local, nothing to transfer), as a job on A would run
// on A. After C dies, the group places it elsewhere; A follows it as a member of the room.
const job = await C.post(`/v1/rooms/${room.id}/jobs`, trainSpec);

let killedAt = null;
const done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!killedAt && j.state === "RUNNING" && j.lease_holder_name === "agent-c" && (j.progress?.fraction ?? 0) >= 0.45) {
      killPid(JSON.parse(readFileSync(join(C_DIR, "agent.json"), "utf8")).pid);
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
if (!killedAt) console.log(`NOT EXERCISED: the job never ran on agent-c (${v.executions.map((e) => e.device_name).join(", ")}), so nothing failed over`);
else console.log(v.executions.filter((e) => e.device_name === "agent-c").length === 1 ? "VERIFIED: the dead device was not re-granted the job" : "dead device was re-granted");
console.log(r?.model_digest === REF[0] && r?.final_loss === Number(REF[1]) ? "VERIFIED: bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
console.log(r?.resumed_from_step > 0 ? `VERIFIED: resumed from replicated checkpoint at step ${r.resumed_from_step}` : "NOT VERIFIED: restarted from zero");

// The dead C leaves the room (A manages it), so later scenarios see only A and B.
await A.del(`/v1/rooms/${room.id}/devices/${cId}`).catch((e) => console.log(`  could not remove agent-c from the room: ${e.message}`));
