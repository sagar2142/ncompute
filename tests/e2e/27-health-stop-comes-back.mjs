// Scenario 27 — a job stopped by a passing condition can come back to the same computer.
//
// A job pinned to A (so A is the only computer that may run it) is running when A turns
// CRITICAL (SIMULATED CPU temperature). A stops it at once and hands it back. Once A has
// cooled down, the job runs on A again and finishes. Before 2026-12-10 a stop for health
// excluded A from that job for good, so a job only A could run (pinned, or the install of a
// group's packages on the only computer that allows installs) waited forever.
//
// Agent A: --enable-fault-injection (scripts/e2e-up.*).
import { A_DIR, agent, follow, holdSteady, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms")).find((r) => r.name === "e2e") ?? (await A.get("/v1/rooms"))[0];
const aDev = room.devices.find((d) => d.name === "agent-a");

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};

const script = [
  "import time, ncompute",
  "for i in range(40):",
  "    ncompute.progress(i / 40, step=i)",
  "    time.sleep(0.5)",
  "ncompute.result({'done': True})",
].join("\n");

await shareForTest(A);
await holdSteady(A);
await waitSchedulable(A, "agent-a");

const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("pinned-through-a-hot-moment", script, {
  placement: { prefer_device: null, avoid_devices: [], pin_device: aDev.id },
  estimate: { class: "cpu-batch", reference_runtime_s: 20, work_units: null, long_running: false },
}));
console.log(`  job ${job.id} pinned to agent-a`);

let hotAt = null;
let cooledAt = null;
let done;
try {
  done = await follow(A, job.id, {
    timeoutMs: 300000,
    onTick: async (j) => {
      if (!hotAt && j.state === "RUNNING" && j.lease_holder_name === "agent-a" && (j.progress?.fraction ?? 0) >= 0.2) {
        console.log("  SIMULATED CPU temperature 120 °C on agent-a");
        hotAt = Date.now();
        await A.post("/v1/test/telemetry-override", { cpu_temperature_c: 120 });
      }
      if (hotAt && !cooledAt && j.state === "PENDING") {
        console.log("  stopped and handed back; cooling agent-a down in 5 s");
        await sleep(5000);
        cooledAt = Date.now();
        await A.del("/v1/test/telemetry-override");
        await holdSteady(A);
      }
    },
  });
} finally {
  await A.del("/v1/test/telemetry-override").catch(() => {});
  await holdSteady(A).catch(() => {});
}

const view = await A.get(`/v1/jobs/${job.id}`);
const runs = view.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`);
console.log(`  executions: ${runs.join(" | ")}`);
check(hotAt !== null, "agent-a turned CRITICAL while the job ran there");
check(view.executions.some((e) => e.device_name === "agent-a" && e.state === "REJECTED" && /hardware health/.test(e.reason ?? "")),
  "agent-a stopped the job for its health and handed it back");
check(done.state === "SUCCEEDED" && view.executions.at(-1)?.device_name === "agent-a",
  `the job came back to agent-a once it cooled down and finished (${done.state}${done.error ? `: ${done.error}` : ""})`);
if (cooledAt) console.log(`  back and finished ${((Date.now() - cooledAt) / 1000).toFixed(0)} s after cooling down`);
process.exit(ok ? 0 : 1);
