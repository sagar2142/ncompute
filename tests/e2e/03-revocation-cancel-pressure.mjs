// Scenario 3:
//  a) owner revocation: B's owner disables sharing while B runs a job → container stopped
//     locally within seconds → job handed back (REJECTED) → re-placed on A.
//  b) user cancellation → worker fenced via the long-poll valid set.
//  c) memory pressure (controlled fault injection on A) → A's admission closes →
//     scheduler places new work on B instead, explaining why.
import { execSync } from "node:child_process";
import { agent, A_DIR, B_DIR, follow, sleep, spec, shareForTest } from "./agent.mjs";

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
const running = (id) => execSync(`docker ps --filter "label=com.ncompute.job=${id}" --format "{{.Names}}"`).toString().trim();

console.log("— a) owner revocation");
await shareForTest(B);
await sleep(6000);
let j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("revocation-test", loop(30), { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
const t0 = Date.now();
let revokedAt = null;
let stoppedAt = null;
await follow(A, j.id, {
  onTick: async (x) => {
    if (!revokedAt && x.state === "RUNNING" && x.lease_holder_name === "agent-b" && (x.progress?.fraction ?? 0) > 0.1) {
      const p = await B.get("/v1/sharing");
      await B.put("/v1/sharing", { ...p, enabled: false });
      revokedAt = Date.now();
      console.log(`  +${((revokedAt - t0) / 1000).toFixed(1)}s  B's owner DISABLED sharing`);
    }
    if (revokedAt && !stoppedAt && !running(j.id).includes("-e1")) {
      stoppedAt = Date.now();
      console.log(`  container on B gone ${((stoppedAt - revokedAt) / 1000).toFixed(1)} s after revocation`);
    }
  },
});
j = await A.get(`/v1/jobs/${j.id}`);
console.log("  executions:", j.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));

console.log("— b) user cancellation");
await shareForTest(B);
await sleep(6000);
j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("cancel-test", loop(60)));
for (;;) {
  const x = await A.get(`/v1/jobs/${j.id}`);
  if (x.state === "RUNNING") break;
  await sleep(300);
}
const tc = Date.now();
await A.post(`/v1/jobs/${j.id}/cancel`);
while (running(j.id)) await sleep(250);
j = await A.get(`/v1/jobs/${j.id}`);
console.log(`  cancelled; container gone ${((Date.now() - tc) / 1000).toFixed(1)} s after cancel; state ${j.state}; executions ${j.executions.map((e) => `e${e.epoch}:${e.state}`).join(",")}`);

console.log("— c) memory pressure on A (controlled override, labelled SIMULATED)");
const inv = await A.get("/v1/hardware");
await A.post("/v1/test/telemetry-override", { memory_available_bytes: Math.floor(inv.inventory.memory.total_bytes * 0.02) });
await sleep(7000); // let A's heartbeat report the closed admission
j = await A.post(`/v1/rooms/${room.id}/jobs`, spec("under-pressure", loop(3)));
const done = await follow(A, j.id);
const why = done.decision.candidates.find((c) => c.name !== "agent-b");
console.log(`  placed on ${done.executions.at(-1)?.device_name}; A filtered because: ${why?.rejections.join("; ")}`);
await A.del("/v1/test/telemetry-override");
const notes = await A.get("/v1/notifications");
console.log("  A notification:", notes.find((n) => n.message.includes("memory"))?.message);
