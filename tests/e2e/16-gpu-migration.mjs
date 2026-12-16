// Scenario 16 (Phase 6): PyTorch training on the GPU inside the hardened sandbox, migrated
// mid-training. Both owners share the GPU (on one test machine both agents see the same
// physical GPU: this exercises the code paths, not two GPUs). A reference run trains on
// the GPU uninterrupted; a second run is migrated A → B at ~30%. CUDA RNG state and optimizer
// state travel in the checkpoint; with deterministic algorithms the migrated run must end
// bitwise identical to the reference on the same GPU model. Between different GPU models
// (two laptops, e.g. RTX 3050 → RTX 4060) CUDA libraries pick different kernels, so bitwise
// identity is not expected: the final loss must then agree to a relative 1e-4.
// Then the release CUDA runtime (ncompute/worker-pytorch:2.14.1-cu130) runs the outer product
// that rotary embeddings use, which PyTorch 2.14 would otherwise compile with Triton: the
// sandbox cannot (read-only root, noexec /tmp), so chat models failed on the GPU.
// Needs an NVIDIA GPU, ncompute/worker-pytorch:2.5-cu121 and, from
// scripts/build-ai-runtime.ps1, ncompute/worker-pytorch:2.14.1-cu130. With B on another
// computer (NC_E2E_B_REMOTE=1) all of it uses the release runtime, the one the app installs.
import { readFileSync } from "node:fs";
import { A_DIR, agent, B_DIR, B_NAME, B_REMOTE, follow, sleep, spec, sharedCores } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aId = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").id;
const bId = room.devices.find((d) => d.name === B_NAME).id;
const gpu = (await A.get("/v1/hardware")).inventory.gpus[0];
if (!gpu) {
  console.log("NOT EXERCISED: no NVIDIA GPU on this machine");
  process.exit(1);
}
console.log(`GPU: ${gpu.name} (${gpu.uuid}), ${(gpu.vram_total_bytes / 2 ** 30).toFixed(1)} GiB`);
for (const api of [A, B]) {
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 6 * 2 ** 30 },
    storage: { max_bytes: Math.max(p.storage?.max_bytes ?? 0, 4 * 2 ** 30) },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    gpus: [{ uuid: gpu.uuid, shared: true, max_vram_bytes: 2 * 2 ** 30, max_power_w: null }],
    workloads: { ...p.workloads, allow_gpu: true, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] },
  });
}
await sleep(7000);

const script = readFileSync(new URL("./train.py", import.meta.url), "utf8");
const gpuSpec = (name, pin) =>
  spec(name, script, {
    image: B_REMOTE ? "ncompute/worker-pytorch:2.14.1-cu130" : "ncompute/worker-pytorch:2.5-cu121",
    // Pacing (no effect on computed values): a CUDA destination needs time to warm up.
    env: { TRAIN_DEVICE: "cuda", TRAIN_STEP_SLEEP_S: "0.3" },
    resources: {
      cpu_millicores: 1000,
      memory_bytes: 2 * 2 ** 30, // CUDA context + tiny model; both test agents share one laptop's RAM
      storage_bytes: 0,
      gpu: { vram_bytes: 512 * 2 ** 20, min_compute_capability: null, min_cuda_driver: null },
    },
    checkpoint: { adapter: "pytorch", interval_seconds: null, replicas: 2 },
    placement: { prefer_device: null, avoid_devices: [], pin_device: pin },
  });

console.log("— reference run on the GPU (uninterrupted, on A)");
let ref = await A.post(`/v1/rooms/${room.id}/jobs`, gpuSpec("gpu-reference", aId));
ref = await follow(A, ref.id, { timeoutMs: 600000 });
console.log("  reference:", JSON.stringify(ref.result));

console.log("— migrated GPU run (A → B at ~15%)");
let requested = false;
let job = await A.post(`/v1/rooms/${room.id}/jobs`, gpuSpec("gpu-migrated", aId));
const done = await follow(A, job.id, {
  timeoutMs: 600000,
  onTick: async (j) => {
    if (!requested && j.state === "RUNNING" && (j.progress?.fraction ?? 0) >= 0.15) {
      requested = true;
      // The pin keeps the first run on A; migration ignores it for the explicit destination.
      try {
        await A.post(`/v1/jobs/${j.id}/migrate`, { dest_device: bId, reason: "e2e: GPU migration" });
        console.log(`  migration requested at step ${j.progress.step}`);
      } catch (e) {
        // Under memory pressure the rebalancer may already be moving it (safety trigger).
        if (!String(e).includes("already in progress")) throw e;
        console.log(`  the rebalancer is already migrating it (step ${j.progress.step})`);
      }
    }
  },
});
const m = (await A.get(`/v1/rooms/${room.id}/migrations`)).find((x) => x.job_id === job.id);
console.log(`  migration ${m?.state}; interruption ${m?.metrics?.interruption_upper_bound_ms} ms; error ${m?.error ?? "none"}`);
console.log("  migrated:", JSON.stringify(done.result));
const execs = done.executions.map((e) => `e${e.epoch}@${e.device_name}:${e.state} gpu${e.gpu_index}`).join(", ");
console.log(`  executions: ${execs}`);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(ref.state === "SUCCEEDED" && String(ref.result?.device).includes("NVIDIA"), `trained on the GPU (${ref.result?.device})`);
check(ref.executions.every((e) => e.gpu_index === 0), "the scheduler granted GPU 0");
check(m?.state === "COMPLETED" && done.result?.execution_epoch === 2, "migrated mid-training and finished on B");
check((done.result?.resumed_from_step ?? 0) > 0, `continued from step ${done.result?.resumed_from_step}, not from zero`);
const sameGpu = String(done.result?.device) === String(ref.result?.device);
if (sameGpu) {
  check(done.result?.model_digest === ref.result?.model_digest && done.result?.final_loss === ref.result?.final_loss,
    "bitwise identical to the uninterrupted GPU run");
} else {
  const rel = Math.abs(done.result?.final_loss - ref.result?.final_loss) / Math.abs(ref.result?.final_loss);
  console.log(`  different GPU models (${ref.result?.device} → ${done.result?.device}): CUDA picks different kernels per architecture, so bitwise identity is not expected`);
  check(Number.isFinite(rel) && rel < 1e-4, `final loss agrees across GPU models (relative difference ${rel.toExponential(1)})`);
}

console.log("— release CUDA runtime: an eager outer product on the GPU, in the sandbox");
const outer = `
import ncompute, torch
a = torch.rand(1, 32, 1, device="cuda")
b = torch.rand(1, 1, 64, device="cuda")
r = a @ b  # rotary embeddings' outer product (PyTorch 2.14 routes it to Triton unless told not to)
torch.cuda.synchronize()
ncompute.result({"torch": torch.__version__, "device": torch.cuda.get_device_name(0),
                 "matches_cpu": bool(torch.allclose(r.cpu(), a.cpu() @ b.cpu()))})
`;
let rt = await A.post(`/v1/rooms/${room.id}/jobs`, spec("gpu-runtime-outer-product", outer, {
  image: "ncompute/worker-pytorch:2.14.1-cu130",
  resources: {
    cpu_millicores: 1000,
    memory_bytes: 2 * 2 ** 30,
    storage_bytes: 0,
    gpu: { vram_bytes: 256 * 2 ** 20, min_compute_capability: null, min_cuda_driver: null },
  },
  placement: { prefer_device: null, avoid_devices: [], pin_device: aId },
}));
rt = await follow(A, rt.id, { timeoutMs: 600000 });
console.log(`  ${rt.state}: ${JSON.stringify(rt.result)}${rt.state === "SUCCEEDED" ? "" : ` (${rt.executions.at(-1)?.reason ?? "see the job's log"})`}`);
check(rt.state === "SUCCEEDED" && rt.result?.matches_cpu === true && String(rt.result?.device).includes("NVIDIA"),
  `the release CUDA runtime runs PyTorch ${rt.result?.torch ?? "?"} ops on the GPU in the sandbox`);
if (!ok) process.exit(1);
