// Tiny client for the local agent API (same path the desktop uses).
import { execSync, spawn } from "node:child_process";
import { openSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const WINDOWS = process.platform === "win32";
export const REPO = fileURLToPath(new URL("../..", import.meta.url));
/** Where scripts/e2e-up.* put the test agents' data and logs (never the real agent's). */
export const E2E_ROOT = process.env.NC_E2E_ROOT ?? (WINDOWS ? "C:/dev/ncompute-e2e" : "/tmp/ncompute-e2e");
export const A_DIR = process.env.NC_E2E_A_DIR ?? join(E2E_ROOT, "agent-a");
export const B_DIR = process.env.NC_E2E_B_DIR ?? join(E2E_ROOT, "agent-b");
export const C_DIR = process.env.NC_E2E_C_DIR ?? join(E2E_ROOT, "agent-c");
/**
 * Two-device runs (docs/runbooks/two-device-test.md): B is another computer. Its local API
 * is reachable only on that computer (loopback, by design), so its owner shares it with the
 * device kit, and scenarios see B through the control plane (via A).
 */
export const B_REMOTE = process.env.NC_E2E_B_REMOTE === "1";
export const B_NAME = process.env.NC_E2E_B_NAME ?? "agent-b";

const OVERRIDE = "/v1/test/telemetry-override";
/**
 * CI virtual machines expose no CPU thermal sensors, and an agent that cannot read its CPU's
 * heat takes only checkpointable or short work (by design: missing telemetry is never read as
 * healthy). With NC_E2E_STEADY_CPU_C set, the test agents (started with fault injection)
 * report that steady CPU temperature instead, labelled SIMULATED. A fault a scenario injects
 * is added on top of it, and clearing the fault returns to it.
 */
export const STEADY = process.env.NC_E2E_STEADY_CPU_C ? { cpu_temperature_c: Number(process.env.NC_E2E_STEADY_CPU_C) } : null;

/** Kill a process at once (simulates a crash or power loss). */
export function killPid(pid) {
  if (WINDOWS) execSync(`taskkill /F /PID ${pid}`, { stdio: "ignore" });
  else process.kill(pid, "SIGKILL");
}

/** B on another computer: sharing is set there (device kit); health comes from the control plane. */
function remoteDevice(via, name) {
  const local = (p) => {
    throw new Error(`${p}: ${name} runs on another computer; its local API is reachable only there`);
  };
  return {
    remote: true,
    async get(p) {
      if (p === "/v1/sharing") return {};
      if (p === "/v1/telemetry/latest") {
        const d = (await via.get("/v1/devices")).find((x) => x.name === name);
        return { health: { overall: d?.online ? d.health ?? "UNAVAILABLE" : "UNAVAILABLE" } };
      }
      return local(p);
    },
    async put(p) {
      return p === "/v1/sharing" ? { version: "set on the remote device" } : local(p);
    },
    post: async (p) => local(p),
    del: async (p) => local(p),
  };
}

export function agent(dir) {
  if (B_REMOTE && dir === B_DIR) return remoteDevice(agent(A_DIR), B_NAME);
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
    post: (p, b) => call("POST", p, p === OVERRIDE && STEADY ? { ...STEADY, ...b } : b ?? {}),
    put: (p, b) => call("PUT", p, b),
    del: (p) => (p === OVERRIDE && STEADY ? call("POST", p, STEADY) : call("DELETE", p)),
  };
}

/** Give a local test agent the steady CPU temperature (NC_E2E_STEADY_CPU_C); no-op otherwise. */
export async function holdSteady(api) {
  if (STEADY && !api.remote) await api.del(OVERRIDE);
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * Wait until the device can take new work (health not THROTTLING/CRITICAL). A scenario that
 * injected SIMULATED throttling leaves the device recovering for its hysteresis (≈ 30–40 s).
 */
export async function waitSchedulable(api, name = "device", timeoutMs = 120000) {
  const t0 = Date.now();
  for (;;) {
    const h = (await api.get("/v1/telemetry/latest")).health.overall;
    if (h === "HEALTHY" || h === "WARM") return;
    if (Date.now() - t0 > timeoutMs) throw new Error(`${name} stayed ${h}`);
    await sleep(1000);
  }
}

/**
 * Cores a test device shares: `wanted`, but at most what the machine has. The agent refuses a
 * policy above its logical cores, and CI runners have only 2.
 */
export async function sharedCores(api, wanted = 4) {
  if (api.remote) return wanted;
  const { inventory } = await api.get("/v1/hardware");
  const cores = inventory?.cpu?.logical_cores;
  if (!Number.isInteger(cores)) throw new Error("GET /v1/hardware: no inventory.cpu.logical_cores");
  return Math.max(1, Math.min(wanted, cores));
}

/** Owner opt-in used by the test devices (laptop may be on battery: allowed only ≥ 40%). */
export async function shareForTest(api, cores = 4, gib = 4) {
  const p = await api.get("/v1/sharing");
  return api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: await sharedCores(api, cores), max_utilization_pct: 100 },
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

/**
 * Start agent B again as scripts/e2e-up.* do (same data directory, ports and name), after a
 * scenario killed it, and wait until the group sees it online again (a fresh heartbeat).
 * Later scenarios in `run-all` need B.
 */
export async function restartB(timeoutMs = 90000) {
  const bin = process.env.NC_E2E_AGENT_BIN ?? join(REPO, "target", "debug", WINDOWS ? "nc-agent.exe" : "nc-agent");
  const fd = openSync(join(E2E_ROOT, "logs", `${B_NAME}.log`), "a");
  const args = ["--data-dir", B_DIR, "--api-port", "47613", "--quic-bind", "127.0.0.1:47623", "--device-name", B_NAME, "--enable-fault-injection"];
  const child = spawn(bin, args, {
    detached: true,
    stdio: ["ignore", fd, fd],
    windowsHide: true,
    env: { ...process.env, RUST_LOG: process.env.RUST_LOG ?? "info" },
  });
  child.unref();
  const t0 = Date.now();
  const started = t0;
  for (;;) {
    try {
      const ep = JSON.parse(readFileSync(join(B_DIR, "agent.json"), "utf8"));
      if (ep.pid === child.pid) {
        await holdSteady(agent(B_DIR));
        // Online in the group's view: its heartbeat clears "suspected failed" after the kill.
        const b = (await agent(A_DIR).get("/v1/devices")).find((d) => d.name === B_NAME);
        if (b?.online && Date.parse(b.last_seen_at ?? 0) > started) return child.pid;
      }
    } catch {
      // not up yet
    }
    if (Date.now() - t0 > timeoutMs) throw new Error(`agent B did not come back; see ${join(E2E_ROOT, "logs")}`);
    await sleep(500);
  }
}

/**
 * The control plane as a process the scenario can stop and start (outages, restarts).
 * Defaults match scripts/e2e-up.ps1: NC_DATABASE_URL from that shell (else the nc_e2e
 * database), the debug binary, and NC_E2E_CP_ARGS (default: 15 s leases, 5 s grace).
 */
export const controlPlane = {
  bin: process.env.NC_E2E_CP_BIN ?? join(REPO, "target", "debug", WINDOWS ? "nc-control-plane.exe" : "nc-control-plane"),
  log: process.env.NC_E2E_CP_LOG ?? join(E2E_ROOT, "logs", "cp.log"),
  db: process.env.NC_DATABASE_URL ?? "postgres://ncompute:ncompute@127.0.0.1:55432/nc_e2e",
  args: (process.env.NC_E2E_CP_ARGS ?? "--lease-ttl-s 15 --lease-grace-s 5").split(" ").filter(Boolean),
  stop() {
    try {
      if (WINDOWS) execSync("taskkill /F /IM nc-control-plane.exe", { stdio: "ignore" });
      else execSync("pkill -9 -x nc-control-plane", { stdio: "ignore" });
    } catch {
      // not running
    }
  },
  start() {
    const fd = openSync(this.log, "a");
    // Two-device runs bind the LAN address (NC_E2E_CP_BIND=0.0.0.0:47700).
    spawn(this.bin, ["--bind", process.env.NC_E2E_CP_BIND ?? "127.0.0.1:47700", ...this.args], {
      detached: true,
      stdio: ["ignore", fd, fd],
      env: { ...process.env, NC_DATABASE_URL: this.db, RUST_LOG: "info" },
    }).unref();
  },
  /** Wait until `api` (a local agent) reaches the control plane again. */
  async waitUp(api) {
    for (;;) {
      try {
        await api.get("/v1/rooms");
        return;
      } catch {
        await sleep(300);
      }
    }
  },
};
