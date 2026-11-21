// Scenario 7: device failure WITH checkpoints. The worker dies mid-training; the job is
// re-placed on the surviving device and resumes from the latest checkpoint REPLICA
// (the dead device's copy is unreachable). Final weights must still be bitwise identical.
import { execSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { agent, A_DIR, B_DIR, follow, spec } from "./agent.mjs";

const REF = process.argv[2].split(",");
const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === "agent-b").id;
const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");

let job = await A.post(
  `/v1/rooms/${room.id}/jobs`,
  spec("train-failover", script, {
    image: "ncompute/worker-pytorch:2.5-cpu",
    resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    checkpoint: { adapter: "pytorch", interval_seconds: 5, replicas: 2 },
    placement: { prefer_device: bId, avoid_devices: [], pin_device: null },
  }),
);
let killedAt = null;
const done = await follow(A, job.id, {
  timeoutMs: 400000,
  onTick: async (j) => {
    if (!killedAt && j.state === "RUNNING" && j.lease_holder_name === "agent-b" && (j.progress?.fraction ?? 0) >= 0.45) {
      const pid = JSON.parse(readFileSync(join(B_DIR, "agent.json"), "utf8")).pid;
      execSync(`taskkill /F /PID ${pid}`);
      killedAt = Date.now();
      console.log(`  KILLED agent-b at step ${j.progress.step}`);
    }
  },
});
const v = await A.get(`/v1/jobs/${job.id}`);
console.log("executions:", v.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));
console.log("checkpoints:", v.checkpoints.slice(0, 4).map((c) => `seq ${c.seq} e${c.epoch} step ${c.step} holders [${c.holders.join(", ")}]`).join("; "));
const r = done.result;
console.log("result:", JSON.stringify(r));
console.log(r.model_digest === REF[0] && r.final_loss === Number(REF[1]) ? "VERIFIED: bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
console.log(r.resumed_from_step > 0 ? `VERIFIED: recovered from checkpoint at step ${r.resumed_from_step} (lost ${"≤"} one checkpoint interval of work), not from zero` : "restarted from zero");
