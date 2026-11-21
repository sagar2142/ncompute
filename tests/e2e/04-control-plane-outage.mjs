// Scenario 4: network interruption / backend restart.
//  a) 5 s control-plane outage (< lease margin): running job is NOT disturbed.
//  b) 25 s outage (> lease): worker self-fences at its local deadline; after the control
//     plane returns, the expired lease is reaped and the job is re-placed (new epoch).
import { execSync, spawn } from "node:child_process";
import { openSync } from "node:fs";
import { agent, A_DIR, B_DIR, follow, sleep, spec, shareForTest } from "./agent.mjs";

const CP = process.env.NC_E2E_CP_BIN ?? "C:/dev/ncompute/target/debug/nc-control-plane.exe";
const LOG = process.env.NC_E2E_CP_LOG ?? "C:/dev/ncompute-e2e/cp.log";
const stopCp = () => execSync("taskkill /F /IM nc-control-plane.exe");
const startCp = () => {
  const fd = openSync(LOG, "a");
  spawn(CP, ["--bind", "127.0.0.1:47700", "--lease-ttl-s", "15", "--lease-grace-s", "5"], {
    detached: true,
    stdio: ["ignore", fd, fd],
    env: { ...process.env, NC_DATABASE_URL: "postgres://ncompute:ncompute@127.0.0.1:55432/ncompute", RUST_LOG: "info" },
  }).unref();
};
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === "agent-b").id;
const loop = (n) => `
import ncompute, time
for i in range(${n}):
    time.sleep(1)
    ncompute.progress((i + 1) / ${n}, step=i + 1)
ncompute.result({"done": True, "epoch": ncompute.epoch()})
`;
const waitRunning = async (id) => {
  for (;;) {
    const x = await A.get(`/v1/jobs/${id}`);
    if (x.state === "RUNNING" && (x.progress?.fraction ?? 0) > 0.05) return x;
    await sleep(300);
  }
};
const waitCp = async () => {
  for (;;) {
    try {
      await A.get("/v1/rooms");
      return;
    } catch {
      await sleep(300);
    }
  }
};

await shareForTest(B);
await sleep(6000);

console.log("— a) short outage (5 s)");
let j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("short-outage", loop(25), { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
await waitRunning(j.id);
stopCp();
console.log("  control plane DOWN");
await sleep(5000);
startCp();
await waitCp();
console.log("  control plane UP");
j = await follow(A, j.id);
console.log(`  → ${j.state}; executions ${j.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", ")}`);

console.log("— b) long outage (25 s)");
j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("long-outage", loop(60), { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
await waitRunning(j.id);
const down = Date.now();
stopCp();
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
