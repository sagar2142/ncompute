// Tiny client for the local agent API (same path the desktop uses).
import { execFileSync, execSync, spawn } from "node:child_process";
import { createSocket } from "node:dgram";
import { openSync, readFileSync } from "node:fs";
import { createServer } from "node:net";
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
export const STEADY = steadyReading();

/**
 * NC_E2E_STEADY_CPU_C as above; NC_E2E_STEADY_MEMORY_GIB for a test machine whose other
 * programs keep its memory nearly full: the test agents report that much memory free
 * (SIMULATED), so their health admits long jobs. The containers' own memory limits still hold.
 */
function steadyReading() {
  const s = {};
  if (process.env.NC_E2E_STEADY_CPU_C) s.cpu_temperature_c = Number(process.env.NC_E2E_STEADY_CPU_C);
  if (process.env.NC_E2E_STEADY_MEMORY_GIB) s.memory_available_bytes = Math.round(Number(process.env.NC_E2E_STEADY_MEMORY_GIB) * 2 ** 30);
  return Object.keys(s).length ? s : null;
}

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
        return {
          health: {
            overall: d?.online ? d.health ?? "UNAVAILABLE" : "UNAVAILABLE",
            admission: d?.summary?.admission ?? null,
          },
        };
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

/**
 * B may be listed twice on a group that lives longer than one test: a laptop that was set up
 * again is a new device, and its old entry stays, offline. Scenarios find B by name, so they
 * see only the entry that is online.
 */
function withoutOldB(json) {
  const current = (list) => {
    const online = list.some((d) => d?.name === B_NAME && d.online);
    return online ? list.filter((d) => d?.name !== B_NAME || d.online) : list;
  };
  const room = (r) => (Array.isArray(r?.devices) ? { ...r, devices: current(r.devices) } : r);
  if (!Array.isArray(json)) return room(json);
  return current(json).map(room);
}

export function agent(dir) {
  if (B_REMOTE && dir === B_DIR) return remoteDevice(agent(A_DIR), B_NAME);
  const call = async (method, path, body, retries = 3) => {
    const ep = JSON.parse(readFileSync(join(dir, "agent.json"), "utf8"));
    const send = () => fetch(`http://127.0.0.1:${ep.port}${path}`, {
      method,
      headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    let r = await send();
    // A busy test machine can stall the control plane for a few seconds (the agent answers 502):
    // reading again is harmless, so a GET tries up to three more times.
    for (let i = 0; method === "GET" && (r.status === 502 || r.status === 503) && i < retries; i++) {
      await sleep(2000);
      r = await send();
    }
    const text = await r.text();
    const json = text ? JSON.parse(text) : null;
    if (!r.ok) throw new Error(`${method} ${path} → ${r.status} ${text}`);
    return B_REMOTE && method === "GET" ? withoutOldB(json) : json;
  };
  return {
    get: (p) => call("GET", p),
    // One try, no retry on 502: for asking whether the control plane is down right now.
    probe: (p) => call("GET", p, undefined, 0),
    post: (p, b) => call("POST", p, p === OVERRIDE && STEADY ? { ...STEADY, ...b } : b ?? {}),
    put: (p, b) => call("PUT", p, b),
    del: (p) => (p === OVERRIDE && STEADY ? call("POST", p, STEADY) : call("DELETE", p)),
  };
}

/** Give a local test agent the steady reading (NC_E2E_STEADY_CPU_C, NC_E2E_STEADY_MEMORY_GIB); no-op otherwise. */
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
    const { overall: h, admission } = (await api.get("/v1/telemetry/latest")).health;
    // A graphics card that takes no work (`blocked_gpus`) does not keep CPU work away.
    if (h === "HEALTHY" || h === "WARM" || admission?.allow_new_work) return;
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
    // Never less than it has: a group in use keeps models and job environments there.
    storage: { max_bytes: Math.max(p.storage?.max_bytes ?? 0, 2 * 2 ** 30) },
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
 * Start a test agent as scripts/e2e-up.* do: the debug build (NC_E2E_AGENT_BIN), fault
 * injection on, its log in logs/<name>.log. Resolves with its pid once its local API answers
 * (with the steady reading applied, see STEADY). `more`: further arguments.
 */
export async function startAgent({ dir, name, apiPort, quicPort, timeoutMs = 60000, more = [] }) {
  const bin = process.env.NC_E2E_AGENT_BIN ?? join(REPO, "target", "debug", WINDOWS ? "nc-agent.exe" : "nc-agent");
  const fd = openSync(join(E2E_ROOT, "logs", `${name}.log`), "a");
  const args = ["--data-dir", dir, "--api-port", String(apiPort), "--quic-bind", `127.0.0.1:${quicPort}`, "--device-name", name, "--enable-fault-injection", ...more];
  const child = spawn(bin, args, {
    detached: true,
    stdio: ["ignore", fd, fd],
    windowsHide: true,
    env: { ...process.env, RUST_LOG: process.env.RUST_LOG ?? "info" },
  });
  child.unref();
  const t0 = Date.now();
  for (;;) {
    try {
      const ep = JSON.parse(readFileSync(join(dir, "agent.json"), "utf8"));
      if (ep.pid === child.pid) {
        await agent(dir).get("/v1/status");
        await holdSteady(agent(dir));
        return child.pid;
      }
    } catch {
      // not up yet
    }
    if (Date.now() - t0 > timeoutMs) throw new Error(`${name} did not start; see ${join(E2E_ROOT, "logs")}`);
    await sleep(500);
  }
}

/**
 * A free TCP port for an agent's local API and a free UDP port for its QUIC socket. Fixed
 * ports in the ephemeral range (Linux: 32768–60999) can be taken by any outgoing connection,
 * so an agent started mid-run asks the system for ports instead.
 */
export async function freePorts() {
  const api = await new Promise((resolve, reject) => {
    const srv = createServer().once("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
  const quic = await new Promise((resolve, reject) => {
    const sock = createSocket("udp4").once("error", reject);
    sock.bind(0, "127.0.0.1", () => {
      const { port } = sock.address();
      sock.close(() => resolve(port));
    });
  });
  return { api, quic };
}

/**
 * Start agent B again (same data directory, ports and name), after a scenario killed it, and
 * wait until the group sees it online again (a fresh heartbeat). Later scenarios in `run-all`
 * need B.
 */
export async function restartB(timeoutMs = 90000) {
  const started = Date.now();
  const pid = await startAgent({ dir: B_DIR, name: B_NAME, apiPort: 47613, quicPort: 47623, timeoutMs });
  for (;;) {
    try {
      // Online in the group's view: its heartbeat clears "suspected failed" after the kill.
      const b = (await agent(A_DIR).get("/v1/devices")).find((d) => d.name === B_NAME);
      if (b?.online && Date.parse(b.last_seen_at ?? 0) > started) return pid;
    } catch {
      // the control plane may be restarting
    }
    if (Date.now() - started > timeoutMs) throw new Error(`agent B did not come back; see ${join(E2E_ROOT, "logs")}`);
    await sleep(500);
  }
}

/** The test control plane, as scripts/e2e-up.* start it. */
export const CP_URL = process.env.NC_E2E_CP_URL ?? "http://127.0.0.1:47700";

/** Sign a local test agent in with its own account (created on first use); kept if signed in. */
export async function signIn(api, email) {
  const st = await api.get("/v1/status");
  if (st.control_plane?.signed_in_as && st.control_plane?.registered) return "already signed in";
  const req = { control_plane_url: CP_URL, email, password: "e2e-correct-horse-battery", display_name: email.split("@")[0] };
  try {
    await api.post("/v1/account/sign-in", { ...req, create_account: true });
  } catch (e) {
    if (!String(e).includes("409")) throw e; // account exists: sign in instead
    await api.post("/v1/account/sign-in", { ...req, create_account: false });
  }
  return "signed in";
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
      // Only the one on the test's port: another group may be hosted on this computer.
      if (WINDOWS) {
        const pid = execSync("netstat -ano -p TCP", { encoding: "utf8" })
          .match(new RegExp(`:${new URL(CP_URL).port}\\s+\\S+\\s+LISTENING\\s+(\\d+)`))?.[1];
        if (pid) execSync(`taskkill /F /FI "IMAGENAME eq nc-control-plane.exe" /FI "PID eq ${pid}"`, { stdio: "ignore" });
      }
      // By command line: Linux cuts process names to 15 characters ("nc-control-plan"), so
      // `pkill -x nc-control-plane` matched nothing and the control plane kept running.
      else execFileSync("pkill", ["-9", "-f", "/nc-control-plane( |$)"], { stdio: "ignore" });
    } catch {
      // not running
    }
  },
  /**
   * Wait until `api` (a local agent) can no longer reach the control plane: it really stopped.
   * One try per read (`probe`): get() reads a 502 three more times, 2 s apart, and on Windows
   * each refused connect takes another ~2 s, so a "5 s" outage lasted ~20 s and leases expired.
   */
  async waitDown(api, timeoutMs = 10000) {
    const t0 = Date.now();
    for (;;) {
      try {
        await (api.probe ?? api.get)("/v1/rooms");
      } catch {
        return;
      }
      if (Date.now() - t0 > timeoutMs) throw new Error("FAILED: the control plane is still answering after it was stopped");
      await sleep(200);
    }
  },
  start() {
    const fd = openSync(this.log, "a");
    // Two-device runs bind the LAN address (NC_E2E_CP_BIND=0.0.0.0:47700).
    spawn(this.bin, ["--bind", process.env.NC_E2E_CP_BIND ?? new URL(CP_URL).host, ...this.args], {
      detached: true,
      stdio: ["ignore", fd, fd],
      env: { ...process.env, NC_DATABASE_URL: this.db, RUST_LOG: "info" },
    }).unref();
  },
  /** Wait until `api` (a local agent) reaches the control plane again. */
  async waitUp(api) {
    for (;;) {
      try {
        await (api.probe ?? api.get)("/v1/rooms");
        return;
      } catch {
        await sleep(300);
      }
    }
  },
};
