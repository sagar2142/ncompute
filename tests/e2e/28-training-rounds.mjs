// Scenario 28: one PyTorch model trained by several computers (training rounds). The app's own
// starter for it ("Train one PyTorch model across PCs") runs unchanged: every round, A and B
// each train the model on their half of the data, and a reduce stage averages what they
// learned into the model the next round starts from. Both must train in every round, and the
// loss must fall from round to round: a round that started from anything but the averaged
// model would begin again near the first loss.
// On one test machine both agents see the same graphics card and take turns on it: this
// exercises the code paths, not two cards. With B on another computer (NC_E2E_B_REMOTE=1) each
// card trains at the same time; B's owner shares its card in the app (1 GiB is enough).
// Needs an NVIDIA GPU and ncompute/worker-pytorch:2.14.1-cu130 (scripts/build-ai-runtime.ps1).
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, sharedCores, sleep, spec } from "./agent.mjs";

const ROUNDS = 3;
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = (await A.get("/v1/status")).device_id;
const workers = room.devices.filter((d) => d.id === aId || d.name === B_NAME);
for (const api of [A, B]) {
  if (api.remote) continue;
  const gpu = (await api.get("/v1/hardware")).inventory.gpus[0];
  if (!gpu) {
    console.log("NOT EXERCISED: no NVIDIA GPU on this machine");
    process.exit(1);
  }
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 5 * 2 ** 30 },
    storage: { max_bytes: Math.max(p.storage?.max_bytes ?? 0, 4 * 2 ** 30) },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    gpus: [{ uuid: gpu.uuid, shared: true, max_vram_bytes: 1.75 * 2 ** 30, max_power_w: null }],
    workloads: { ...p.workloads, allow_gpu: true, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"] },
  });
}
await sleep(9000);

// The starter's text, as the app puts it into the editor.
const source = readFileSync(new URL("../../apps/desktop/src/lib/jobRuntimes.ts", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const from = source.indexOf("const training = `") + "const training = `".length;
const script = source.slice(from, source.indexOf("`;\n", from));

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};

const id = randomUUID();
const t0 = Date.now();
await A.post(`/v1/rooms/${room.id}/training`, {
  id,
  rounds: ROUNDS,
  workers: workers.map((d) => d.id),
  spec: spec("training-rounds", script, {
    image: "ncompute/worker-pytorch:2.14.1-cu130",
    resources: { cpu_millicores: 1000, memory_bytes: 2 * 2 ** 30, storage_bytes: 0, gpu: { vram_bytes: 2 ** 30 } },
    estimate: { class: "gpu-training", reference_runtime_s: 60, work_units: null, long_running: false },
  }),
});
let said = "";
let run;
for (;;) {
  run = (await A.get(`/v1/rooms/${room.id}/automations`)).find((a) => a.id === id);
  const now = `round ${Math.min(run.step + 1, ROUNDS)} of ${ROUNDS}: ${run.status}${run.message ? ` (${run.message})` : ""}`;
  if (now !== said) console.log(`  +${((Date.now() - t0) / 1000).toFixed(0)}s ${now}`);
  said = now;
  if (["succeeded", "failed", "cancelled"].includes(run.status) || Date.now() - t0 > 900_000) break;
  await sleep(1500);
}
check(run.status === "succeeded", `the run finished (${run.status}${run.message ? `: ${run.message}` : ""})`);

const losses = [];
const names = workers.map((d) => d.name).sort().join();
for (const [i, jobId] of run.jobs.filter(Boolean).entries()) {
  const round = await A.get(`/v1/jobs/${jobId}`);
  const stages = await Promise.all(round.children.map((c) => A.get(`/v1/jobs/${c.id}`)));
  const trained = stages.filter((s) => s.kind === "partition" && s.state === "SUCCEEDED");
  for (const s of stages.filter((x) => x.state === "FAILED")) console.log((s.log_tail ?? []).slice(-12).join("\n"));
  losses.push(round.result?.mean_loss);
  check(
    trained.map((s) => s.executions.find((e) => e.state === "SUCCEEDED").device_name).sort().join() === names,
    `round ${i + 1}: ${trained.map((s) => `${s.executions.at(-1).device_name} on ${s.result?.samples} samples`).join(", ")}; mean loss ${round.result?.mean_loss?.toFixed(4)}`,
  );
}
check(losses.length === ROUNDS && losses.every((l, i) => i === 0 || l < losses[i - 1]), `the loss falls every round (${losses.map((l) => l?.toFixed(4)).join(" → ")})`);
check(losses[1] < losses[0] / 2, "the second round goes on from the averaged model, not from the start");
console.log(`  ${names} took ${((Date.now() - t0) / 1000).toFixed(0)} s for ${ROUNDS} rounds`);

console.log(ok ? "\nall verified" : "\nSOME CHECKS FAILED");
process.exit(ok ? 0 : 1);
