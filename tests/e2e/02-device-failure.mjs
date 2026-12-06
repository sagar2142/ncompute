// Scenario 2: the worker device dies mid-job (agent process killed, no goodbye).
// Expect: (1) the in-sandbox supervisor stops the orphaned container at the lease
// deadline; (2) the control plane marks the job LOST only after lease + grace;
// (3) the job is re-placed under a NEW epoch and completes; (4) the two executions never
// overlap, and the dead worker's execution never commits.
import { execSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, follow, killPid, restartB, sleep, spec } from "./agent.mjs";

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;

const script = `
import ncompute, time
for i in range(40):
    time.sleep(1)
    ncompute.progress((i + 1) / 40, step=i + 1)
ncompute.result({"steps": 40, "epoch": ncompute.epoch()})
`;
const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("long-running", script, { placement: { prefer_device: bId, avoid_devices: [], pin_device: null } }));
console.log(`submitted ${job.id}`);

const t0 = Date.now();
const rel = () => `+${((Date.now() - t0) / 1000).toFixed(1)}s`;
const containers = () =>
  execSync(`docker ps -a --filter "label=com.ncompute.job=${job.id}" --format "{{.Names}}|{{.Status}}"`).toString().trim().split("\n").filter(Boolean);

let killedAt = null;
let bContainerExitAt = null;
let overlap = false;
await follow(A, job.id, {
  timeoutMs: 240000,
  onTick: async (j) => {
    if (!killedAt && j.state === "RUNNING" && j.lease_holder_name === B_NAME && (j.progress?.fraction ?? 0) >= 0.2) {
      const pid = JSON.parse(readFileSync(join(B_DIR, "agent.json"), "utf8")).pid;
      killPid(pid);
      killedAt = Date.now();
      console.log(`  ${rel()}  KILLED agent-b (pid ${pid}) at progress ${(j.progress.fraction * 100).toFixed(0)}%`);
    }
    if (killedAt) {
      const cs = containers();
      const e1 = cs.find((c) => c.includes("-e1|"));
      if (!bContainerExitAt && e1 && !e1.includes("Up")) {
        bContainerExitAt = Date.now();
        console.log(`  ${rel()}  orphaned e1 container on agent-b stopped by itself: ${e1.split("|")[1]}`);
      }
      const running = cs.filter((c) => c.includes("|Up"));
      if (running.length > 1) overlap = true;
    }
  },
});
const done = await A.get(`/v1/jobs/${job.id}`);
console.log(`\nfinal: ${done.state}, result ${JSON.stringify(done.result)}`);
console.log("executions:", done.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));
const e2 = done.executions.find((e) => e.epoch === 2);
console.log(`supervisor stopped orphan ${((bContainerExitAt - killedAt) / 1000).toFixed(1)} s after the kill`);
if (e2) console.log(`re-granted to ${e2.device_name} ${((new Date(e2.granted_at) - killedAt) / 1000).toFixed(1)} s after the kill`);
console.log(overlap ? "VIOLATION: two executions ran concurrently" : "OK: executions never overlapped");
console.log(bContainerExitAt && e2 && bContainerExitAt < new Date(e2.granted_at) ? "OK: orphan stopped BEFORE the new grant (fencing order holds)" : "CHECK fencing order");
const lostLog = execSync(`docker logs nc-${job.id}-e1 2>&1`).toString().split("\n").filter((l) => l.includes("lease")).slice(-1);
console.log("orphan's last words:", lostLog);

// Bring B back for the scenarios after this one.
const restarted = await restartB();
console.log(`agent-b restarted (pid ${restarted})`);
