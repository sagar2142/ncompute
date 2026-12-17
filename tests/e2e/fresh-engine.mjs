// A test agent that just installed the app: an empty engine of its own (the app's WSL engine, not
// the Docker the other test agents share) and only the job images it can get from outside.
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { agent, E2E_ROOT, freePorts, REPO, sharedCores, signIn, sleep, startAgent } from "./agent.mjs";

const resources = join(REPO, "apps/desktop/src-tauri/resources");

/** The pinned images (`references`) the next installer would ship, for this agent's lock file. */
export function lockOf(references) {
  const lock = JSON.parse(readFileSync(join(resources, "images.lock.json"), "utf8"));
  lock.images = lock.images.filter((i) => references.includes(i.reference));
  if (lock.images.length !== references.length) throw new Error(`not pinned in images.lock.json: ${references} (scripts/image-lock.ps1)`);
  return lock;
}

export async function freshAgent({ name, lock }) {
  mkdirSync(E2E_ROOT, { recursive: true });
  const dir = mkdtempSync(join(E2E_ROOT, "ncompute-peer-test-"));
  const distro = basename(dir);
  const lockPath = join(dir, "images.lock.json");
  writeFileSync(lockPath, JSON.stringify(lock));
  let api;
  let ports;
  const start = () => startAgent({
    dir, name, apiPort: ports.api, quicPort: ports.quic,
    more: ["--engine", "ncompute", "--engine-distro", distro, "--engine-bundle", join(resources, "engine/engine-rootfs.tar.gz"), "--image-lock", lockPath],
  });
  /** Like an app update: the same computer, with another version's lock file. */
  const update = async (next) => {
    await api.post("/v1/agent/shutdown").catch(() => {});
    for (const t = Date.now(); await api.get("/v1/status").then(() => true, () => false); await sleep(500)) {
      if (Date.now() - t > 60000) throw new Error(`${name} did not stop`);
    }
    await sleep(3000);
    writeFileSync(lockPath, JSON.stringify(next));
    await start();
    api = agent(dir);
    return api;
  };
  const remove = async () => {
    if (api) await api.post("/v1/agent/shutdown").catch(() => {});
    await sleep(4000);
    if (!/^ncompute-peer-test-[a-z0-9]{6}$/i.test(distro)) throw new Error(`unexpected name ${distro}`);
    const gone = spawnSync("wsl.exe", ["--unregister", distro], { windowsHide: true, stdio: "ignore" });
    console.log(`its engine was removed (${gone.status})`);
    rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
  };
  try {
    ports = await freePorts();
    await start();
    api = agent(dir);
    await signIn(api, `owner-${name.at(-1)}@e2e.test`);
    return { api, dir, update, remove };
  } catch (e) {
    await remove();
    throw e;
  }
}

/** Share this computer in `room` for Python and Node.js jobs. */
export async function shareIn(api, room) {
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", {
    ...p, enabled: true,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 2 * 2 ** 30 }, storage: { max_bytes: 4 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-node:*"] },
  });
  await api.post(`/v1/rooms/${room}/share-this-device`);
}

/** Follow the images until `done`, printing each change; every state each image was in. */
export async function followImages(api, done, timeoutMs = 300000) {
  const seen = new Map();
  const t0 = Date.now();
  for (;;) {
    const { images, status } = await api.get("/v1/engine");
    for (const i of images) {
      const now = i.state === "waiting" || i.state === "failed" ? `${i.state}: ${i.detail}` : i.state;
      const list = seen.get(i.reference) ?? [];
      if (list.at(-1) !== now) {
        seen.set(i.reference, [...list, now]);
        console.log(`  +${((Date.now() - t0) / 1000).toFixed(0)}s ${i.reference}: ${now}${i.from ? ` (${[i.from].flat().join(", ")})` : ""}`);
      }
    }
    if (done(images)) return seen;
    if (Date.now() - t0 > timeoutMs) throw new Error(`images not as expected: ${JSON.stringify({ status, images })}`);
    await sleep(500);
  }
}
