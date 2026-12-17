// Scenario 13: network partition. The worker (B) loses the control plane, which stays up and
// keeps serving A. B reaches the control plane only through a TCP proxy this script
// controls; while B runs a job the proxy drops all of B's traffic for 40 s.
// Expect (ADR-0007): B stops the workload at its local lease deadline (self-fencing) BEFORE
// the control plane re-grants the job to A, so two executions never overlap; the job
// finishes on A under a new epoch; B rejoins after the partition heals.
import { execSync } from "node:child_process";
import net from "node:net";
import { A_DIR, agent, B_DIR, B_NAME, CP_URL, follow, shareForTest, sleep, spec } from "./agent.mjs";

const CP_PORT = Number(new URL(CP_URL).port);
const PROXY_PORT = 47790;
const PASSWORD = "e2e-correct-horse-battery";

let cut = false;
const live = new Set();
const proxy = net.createServer((c) => {
  if (cut) return c.destroy();
  const u = net.connect(CP_PORT, "127.0.0.1");
  live.add(c);
  live.add(u);
  const done = () => {
    c.destroy();
    u.destroy();
    live.delete(c);
    live.delete(u);
  };
  c.on("error", done).on("close", done);
  u.on("error", done).on("close", done);
  c.pipe(u);
  u.pipe(c);
});
await new Promise((r) => proxy.listen(PROXY_PORT, "127.0.0.1", r));
const partition = (on) => {
  cut = on;
  if (on) for (const s of live) s.destroy();
};

const A = agent(A_DIR);
const B = agent(B_DIR);
const signInB = async (port) => {
  await B.post("/v1/account/sign-out");
  await B.post("/v1/account/sign-in", {
    control_plane_url: `http://127.0.0.1:${port}`,
    email: "owner-b@e2e.test",
    password: PASSWORD,
    create_account: false,
  });
};
const before = (await B.get("/v1/status")).device_id;
await signInB(PROXY_PORT);
if ((await B.get("/v1/status")).device_id !== before) throw new Error("B must keep its device identity");
console.log("B now reaches the control plane through the proxy");

const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;
await shareForTest(A);
await shareForTest(B);
await sleep(7000);

const script = `
import ncompute, time
for i in range(40):
    time.sleep(1)
    ncompute.progress((i + 1) / 40, step=i + 1)
ncompute.result({"done": True, "epoch": ncompute.epoch()})
`;
let job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("partitioned", script, {
  placement: { prefer_device: bId, avoid_devices: [], pin_device: null },
}));
for (;;) {
  const j = await A.get(`/v1/jobs/${job.id}`);
  if (j.state === "RUNNING" && j.lease_holder === bId && (j.progress?.fraction ?? 0) > 0.05) break;
  if (j.state === "RUNNING" && j.lease_holder !== bId) throw new Error(`expected B, got ${j.lease_holder_name}`);
  await sleep(300);
}
const exists = (name) =>
  execSync(`docker ps -q --filter "name=^${name}$"`).toString().trim().length > 0;
const e1 = `nc-${job.id}-e1`;
const e2 = `nc-${job.id}-e2`;

const t0 = Date.now();
partition(true);
console.log("— partition: B cut off from the control plane (control plane stays up)");
let stoppedAt = null;
let regrantStartedAt = null;
while (Date.now() - t0 < 40000) {
  if (stoppedAt === null && !exists(e1)) stoppedAt = Date.now();
  if (regrantStartedAt === null && exists(e2)) regrantStartedAt = Date.now();
  await sleep(250);
}
partition(false);
console.log("— healed");
const s = (t) => (t === null ? "never" : `${((t - t0) / 1000).toFixed(1)} s`);
console.log(`  B's container (epoch 1) stopped after ${s(stoppedAt)}; A's container (epoch 2) started after ${s(regrantStartedAt)}`);

job = await follow(A, job.id, { timeoutMs: 180000 });
console.log(`  → ${job.state}; executions ${job.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", ")}`);
await signInB(CP_PORT); // leave B as setup made it
partition(true); // drop B's pooled connections to the proxy so the script can exit
proxy.close();

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(stoppedAt !== null, "the partitioned worker stopped its workload on its own");
check(regrantStartedAt !== null && stoppedAt !== null && stoppedAt < regrantStartedAt,
  "it stopped before the job was re-granted elsewhere (no two writers)");
check(job.state === "SUCCEEDED" && job.result?.epoch === 2, "finished under the new epoch");
if (!ok) process.exit(1);
