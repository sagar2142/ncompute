// Scenario 20 — fair sharing: a waiting job pauses a lower-priority one (ADR-0028).
//
// B shares 2 cores. A low-priority PyTorch training job that saves checkpoints takes 1.5 of
// them (not all 2: the owner's own apps leave the host less than 2 free cores now and then).
// Then a normal-priority job that can run only on B arrives. Nobody cancels or moves anything:
// once the normal job has waited `--preempt-after-s` (and the low job has run
// `--preempt-min-run-s`), the control plane asks B for a checkpoint of the low job, puts the
// low job back in the queue (its run on B is fenced), and places the normal job. When the
// normal job finishes, the low job is placed again, continues from its checkpoint (not from
// zero, without using up a retry), and ends bitwise identical to an uninterrupted run.
//
// With B on another computer (NC_E2E_B_REMOTE=1) the low job is sized by what its owner shares.
// Control plane: --preempt-after-s 5 --preempt-min-run-s 10 (run-all passes them).
// Usage: node 20-fair-share.mjs [<digest,loss> of an uninterrupted reference run]
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, B_REMOTE, follow, shareForTest, sleep, spec } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const bId = room.devices.find((d) => d.name === B_NAME).id;
const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const PAUSED = "Paused to make room for a higher-priority job";
const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"];

async function share(api, cores) {
  await shareForTest(api, cores, 4);
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", { ...p, workloads: { ...p.workloads, allowed_images: IMAGES } });
}

const trainSpec = (name, pin, extra = {}) =>
  spec(name, script, {
    image: "ncompute/worker-pytorch:2.14.1-cpu",
    resources: { cpu_millicores: 1000, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 2 },
    placement: { prefer_device: null, avoid_devices: [], pin_device: pin },
    ...extra,
  });

let reference;
if (process.argv[2]) {
  const [model_digest, loss] = process.argv[2].split(",");
  reference = { model_digest, final_loss: Number(loss) };
  console.log(`reference (given): ${model_digest.slice(0, 16)}… loss ${loss}`);
} else {
  await share(A, 4);
  await sleep(7000);
  console.log("— reference run (uninterrupted, on A)");
  const ref = await follow(A, (await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-reference", aId))).id, { timeoutMs: 300000 });
  reference = ref.result;
  console.log("  reference result:", JSON.stringify(reference));
}

await share(B, 2);
await sleep(7000);
// Another computer keeps what its owner shares: the low job leaves half a core of it free.
const shared = B_REMOTE
  ? (await A.get("/v1/rooms"))[0].devices.find((d) => d.id === bId).capacity.cpu_millicores.contributed
  : 2000;
const lowCores = shared - 500;

const verdicts = [];
const check = (ok, yes, no) => {
  console.log(ok ? `VERIFIED: ${yes}` : `NOT VERIFIED: ${no}`);
  verdicts.push(ok);
};

try {
  console.log(`— low-priority training job takes ${lowCores / 1000} of B's ${shared / 1000} shared cores`);
  const low = await A.post(`/v1/rooms/${room.id}/jobs`, trainSpec("train-low-priority", bId, {
    priority: "low",
    env: { TRAIN_STEP_SLEEP_S: "0.2" },
    resources: { cpu_millicores: lowCores, memory_bytes: 1024 * 2 ** 20, storage_bytes: 0, gpu: null },
    estimate: { class: "train", reference_runtime_s: 90, work_units: null, long_running: false },
  }));

  let urgent = null;
  const seen = { lowPaused: false, makingRoom: null, urgentRunningAt: null, lowBackAt: null, lowPausedAt: null };
  const urgentScript = [
    "import time, ncompute",
    "for i in range(8):",
    "    time.sleep(1)",
    "    ncompute.progress((i + 1) / 8, message=f'second {i + 1}')",
    "ncompute.result({'ok': True})",
  ].join("\n");
  const t0 = Date.now();
  const lowDone = await follow(A, low.id, {
    timeoutMs: 400000,
    onTick: async (j) => {
      if (!urgent && j.state === "RUNNING" && (j.progress?.fraction ?? 0) >= 0.15) {
        console.log(`  low job at step ${j.progress.step} on ${j.lease_holder_name}: submitting a normal-priority job that needs B's cores`);
        urgent = await A.post(`/v1/rooms/${room.id}/jobs`, spec("needs-b-now", urgentScript, {
          resources: { cpu_millicores: 1000, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
          placement: { prefer_device: null, avoid_devices: [], pin_device: bId },
        }));
      }
      if (urgent) {
        const u = await A.get(`/v1/jobs/${urgent.id}`);
        if (!seen.makingRoom && /^Making room on /.test(u.waiting_reason ?? "")) {
          seen.makingRoom = u.waiting_reason;
          console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  normal job waits: ${u.waiting_reason}`);
        }
        if (!seen.urgentRunningAt && ["RUNNING", "SUCCEEDED"].includes(u.state)) {
          seen.urgentRunningAt = Date.now();
          console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  normal job ${u.state} on ${u.lease_holder_name ?? u.executions.at(-1)?.device_name}`);
        }
      }
      if (j.state === "PENDING" && (j.waiting_reason ?? "").startsWith(PAUSED) && !seen.lowPaused) {
        seen.lowPaused = true;
        seen.lowPausedAt = Date.now();
        console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  low job waits again: ${j.waiting_reason}`);
      }
      if (seen.lowPaused && !seen.lowBackAt && j.state === "RUNNING") seen.lowBackAt = Date.now();
    },
  });
  if (!urgent) throw new Error("the low job finished before the normal job was submitted");
  const u = await follow(A, urgent.id, { timeoutMs: 120000 });
  const lowView = await A.get(`/v1/jobs/${low.id}`);
  const uView = await A.get(`/v1/jobs/${urgent.id}`);

  console.log("\nlow job executions:", lowView.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}${e.reason ? ` (${e.reason})` : ""}`).join(", "));
  console.log("normal job executions:", uView.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state}`).join(", "));
  console.log("low job checkpoints:", lowView.checkpoints.map((c) => `seq ${c.seq} e${c.epoch} step ${c.step} holders [${c.holders.join(", ")}]`).join("; "));
  console.log("low job result:", JSON.stringify(lowDone.result), "attempts", lowView.attempts);

  const fenced = lowView.executions.find((e) => e.state === "FENCED");
  check(lowView.spec.priority === "low", "the job ran at low priority", `spec.priority is ${lowView.spec.priority}`);
  check(seen.makingRoom?.includes(B_NAME), `the waiting job said why it waited: "${seen.makingRoom}"`, `no "Making room on ${B_NAME}" reason was seen`);
  check(fenced?.device_name === B_NAME && fenced.reason === "paused for a higher-priority job",
    `the low job's run on ${B_NAME} was paused (e${fenced?.epoch} FENCED: ${fenced?.reason})`, "no paused execution of the low job");
  check(seen.lowPaused, "the paused job went back in the queue with the paused reason", "the low job never waited with the paused reason");
  check(u.state === "SUCCEEDED" && uView.executions.at(-1)?.device_name === B_NAME, `the normal job ran on ${B_NAME} and succeeded`, `normal job ended ${u.state}`);
  check(seen.urgentRunningAt && seen.lowBackAt && seen.urgentRunningAt < seen.lowBackAt,
    "the normal job ran before the low job was placed again", "the order of the two jobs is not as expected");
  const r = lowDone.result;
  check(lowDone.state === "SUCCEEDED" && r?.resumed_from_step > 0,
    `the low job continued from step ${r?.resumed_from_step}, not from zero (${r?.steps_run_in_this_execution} steps after the pause)`, "did not resume");
  check(lowView.attempts === 1, "the pause did not use up a retry (attempts 1)", `attempts ${lowView.attempts}`);
  const same = r?.model_digest === reference.model_digest && r?.final_loss === reference.final_loss;
  console.log(same ? "VERIFIED: the paused-and-resumed run is bitwise identical to the uninterrupted reference" : "MISMATCH vs reference");
  verdicts.push(same);
} finally {
  await share(B, 4);
}
console.log(`\n${verdicts.filter(Boolean).length}/${verdicts.length} verified`);
if (verdicts.some((v) => !v)) process.exit(1);
