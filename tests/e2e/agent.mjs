// Tiny client for the local agent API (same path the desktop uses).
import { readFileSync } from "node:fs";
import { join } from "node:path";

export const A_DIR = process.env.NC_E2E_A_DIR ?? join(process.env.LOCALAPPDATA ?? "", "Ncompute", "Ncompute", "data", "agent");
export const B_DIR = process.env.NC_E2E_B_DIR ?? "C:/dev/ncompute-e2e/agent-b";

export function agent(dir) {
  const call = async (method, path, body) => {
    const ep = JSON.parse(readFileSync(join(dir, "agent.json"), "utf8"));
    const r = await fetch(`http://127.0.0.1:${ep.port}${path}`, {
      method,
      headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await r.text();
    const json = text ? JSON.parse(text) : null;
    if (!r.ok) throw new Error(`${method} ${path} → ${r.status} ${text}`);
    return json;
  };
  return {
    get: (p) => call("GET", p),
    post: (p, b) => call("POST", p, b ?? {}),
    put: (p, b) => call("PUT", p, b),
    del: (p) => call("DELETE", p),
  };
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Owner opt-in used by the test devices (laptop may be on battery: allowed only ≥ 40%). */
export async function shareForTest(api, cores = 4, gib = 4) {
  const p = await api.get("/v1/sharing");
  return api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: cores, max_utilization_pct: 100 },
    memory: { max_bytes: gib * 2 ** 30 },
    storage: { max_bytes: 2 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
  });
}

export function spec(name, script, extra = {}) {
  return {
    name,
    image: "ncompute/worker-python:3.12-cpu",
    command: [],
    env: {},
    resources: { cpu_millicores: 1000, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
    checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
    inputs: [],
    mode: "AUTO",
    placement: { prefer_device: null, avoid_devices: [], pin_device: null },
    estimate: { class: "cpu-batch", reference_runtime_s: 30, work_units: null, long_running: false },
    max_retries: 2,
    network: false,
    partitions: null,
    inline_files: { "main.py": script },
    ...extra,
  };
}

/** Poll a job until terminal; print every state/holder/epoch transition with timing. */
export async function follow(api, jobId, { timeoutMs = 180000, onTick } = {}) {
  const t0 = Date.now();
  let last = "";
  for (;;) {
    const j = await api.get(`/v1/jobs/${jobId}`);
    const key = `${j.state}|${j.lease_holder_name ?? "-"}|e${j.epoch}`;
    if (key !== last) {
      const p = j.progress ? ` progress=${(j.progress.fraction * 100).toFixed(0)}%` : "";
      const w = j.waiting_reason ? ` (${j.waiting_reason})` : "";
      console.log(`  +${((Date.now() - t0) / 1000).toFixed(1)}s  ${j.state.padEnd(10)} holder=${j.lease_holder_name ?? "-"} epoch=${j.epoch}${p}${w}`);
      last = key;
    }
    if (onTick) await onTick(j);
    if (["SUCCEEDED", "FAILED", "CANCELLED"].includes(j.state)) return j;
    if (Date.now() - t0 > timeoutMs) throw new Error(`timeout; last state ${j.state}`);
    await sleep(500);
  }
}
