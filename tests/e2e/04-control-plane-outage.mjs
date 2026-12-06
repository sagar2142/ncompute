// Scenario 4: network interruption / backend restart.
//  a) 5 s control-plane outage (< lease margin): running job is NOT disturbed (a failed
//     renewal is retried every second, so the worker renews as soon as it is back).
//  b) 25 s outage (> lease): worker self-fences at its local deadline; after the control
//     plane returns, the expired lease is reaped and the job is re-placed (new epoch).
import { execSync } from "node:child_process";
import { A_DIR, agent, B_DIR, B_NAME, controlPlane, follow, shareForTest, sleep, spec } from "./agent.mjs";

const stopCp = async () => {
  controlPlane.stop();
  await controlPlane.waitDown(A);
};
const startCp = () => controlPlane.start();
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;
const loop = (n) => `
import ncompute, time
for i in range(${n}):
    time.sleep(1)
    ncompute.progress((i + 1) / ${n}, step=i + 1)
ncompute.result({"done": True, "epoch": ncompute.epoch()})
`;
const waitRunning = async (id, timeoutMs = 180000) => {
  const t0 = Date.now();
  for (;;) {
    const x = await A.get(`/v1/jobs/${id}`);
    if (x.state === "RUNNING" && (x.progress?.fraction ?? 0) > 0.05) return x;
    if (Date.now() - t0 > timeoutMs) throw new Error(`job never ran: ${x.state} (${x.decision?.summary ?? "no decision"})`);
    await sleep(300);
  }
};
const waitCp = () => controlPlane.waitUp(A);

await shareForTest(B);
await sleep(6000);

console.log("— a) short outage (5 s)");
let j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("short-outage", loop(25), { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
await waitRunning(j.id);
const shortDown = Date.now();
await stopCp();
console.log("  control plane DOWN");
await sleep(5000);
startCp();
await waitCp();
console.log(`  control plane UP after ${((Date.now() - shortDown) / 1000).toFixed(1)} s`);
j = await follow(A, j.id);
console.log(`  → ${j.state}; executions ${j.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", ")}`);
console.log(j.state === "SUCCEEDED" && j.executions.length === 1 ? "VERIFIED: a short outage did not disturb the running job" : "unexpected outcome: the short outage disturbed the job");

console.log("— b) long outage (25 s)");
j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("long-outage", loop(60), { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
await waitRunning(j.id);
const down = Date.now();
await stopCp();
console.log("  control plane DOWN");
let selfFencedAt = null;
while (Date.now() - down < 25000) {
  const up = execSync(`docker ps --filter "label=com.ncompute.job=${j.id}" --format "{{.Names}}"`).toString().trim();
  if (!selfFencedAt && !up) {
    selfFencedAt = Date.now();
    console.log(`  worker container stopped ${((selfFencedAt - down) / 1000).toFixed(1)} s into the outage (self-fencing, lease could not be renewed)`);
  }
  await sleep(500);
}
startCp();
await waitCp();
console.log(`  control plane UP after ${((Date.now() - down) / 1000).toFixed(1)} s`);
j = await follow(A, j.id, { timeoutMs: 240000 });
console.log(`  → ${j.state}; result ${JSON.stringify(j.result)}`);
console.log(`  executions ${j.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", ")}`);
const notes = await B.get("/v1/notifications");
console.log("  B notification:", notes.find((n) => n.message.includes("self-fencing"))?.message);
console.log(selfFencedAt ? "VERIFIED: the worker stopped its workload during the outage (self-fencing)" : "NOT VERIFIED: the worker kept running through a 25 s outage");
console.log(j.state === "SUCCEEDED" && j.result?.epoch >= 2 ? `VERIFIED: re-placed and finished under epoch ${j.result.epoch}` : `NOT VERIFIED: expected a new epoch after the outage (${j.state}, epoch ${j.result?.epoch})`);
