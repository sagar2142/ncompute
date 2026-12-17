// Scenario 9: migration rollback. The destination's owner disables sharing right after the
// migration starts, so the destination refuses (while pre-warming, or after the source
// paused). Expect FAILED → ROLLED_BACK, the source keeps ownership and continues (resumed
// if it had paused), no epoch change, and a bitwise-identical result.
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, follow, sleep, spec } from "./agent.mjs";

const REF = process.argv[2].split(",");
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const bId = room.devices.find((d) => d.name === B_NAME).id;
const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("train-rollback", script, {
  image: "ncompute/worker-pytorch:2.14.1-cpu",
  resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 1 },
  placement: { prefer_device: aId, avoid_devices: [], pin_device: null },
}));
let requested = false;
const done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!requested && j.state === "RUNNING" && (j.progress?.fraction ?? 0) >= 0.3) {
      requested = true;
      await A.post(`/v1/jobs/${j.id}/migrate`, { dest_device: bId, reason: "e2e: rollback test" });
      const p = await B.get("/v1/sharing");
      await B.put("/v1/sharing", { ...p, enabled: false }); // destination owner withdraws
      console.log(`  migration requested at step ${j.progress.step}; destination owner disabled sharing`);
    }
  },
});
const v = await A.get(`/v1/jobs/${job.id}`);
const m = v.migrations[0];
console.log(`migration ${m.state}: ${m.error}`);
console.log("  states:", m.events.map((e) => e.to_state).join(" → "));
console.log("executions:", v.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", "));
const r = done.result;
console.log("result:", JSON.stringify(r));
console.log(m.state === "ROLLED_BACK" && r?.execution_epoch === 1 ? "VERIFIED: rolled back; source kept ownership (epoch 1) and resumed" : "unexpected outcome");
console.log(r?.model_digest === REF[0] && r?.final_loss === Number(REF[1]) ? "VERIFIED: no progress lost — bitwise identical to reference" : "MISMATCH vs reference");
// restore B's sharing for later tests
const p = await B.get("/v1/sharing");
await B.put("/v1/sharing", { ...p, enabled: true });
