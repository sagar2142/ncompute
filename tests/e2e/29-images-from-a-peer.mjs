// Scenario 29: a computer that just joined has an empty engine of its own (the app's WSL engine,
// not the Docker the other test agents share) and gets the standard job images from the group:
//   a) Python, the egress proxy and Node.js arrive from its peers, are checked against the
//      pinned ids and loaded; nothing was bundled with this agent;
//   b) a Node.js job pinned to the new computer runs there;
//   c) the senders exported the images straight into their stores: no temporary copy is left.
// The engine is a WSL system of this scenario's own, removed at the end.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { A_DIR, agent, E2E_ROOT, follow, freePorts, REPO, sharedCores, signIn, sleep, spec, startAgent } from "./agent.mjs";

const resources = join(REPO, "apps/desktop/src-tauri/resources");
const WANTED = ["ncompute/worker-python:3.12-cpu", "ncompute/egress-proxy:1", "ncompute/worker-node:26"];
const check = (ok, what) => {
  console.log(`${ok ? "VERIFIED" : "MISMATCH"}: ${what}`);
  if (!ok) process.exitCode = 1;
};

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
mkdirSync(E2E_ROOT, { recursive: true });
const dir = mkdtempSync(join(E2E_ROOT, "ncompute-peer-test-"));
const distro = basename(dir);
const lock = JSON.parse(readFileSync(join(resources, "images.lock.json"), "utf8"));
lock.images = lock.images.filter((i) => WANTED.includes(i.reference));
const lockPath = join(dir, "images.lock.json");
writeFileSync(lockPath, JSON.stringify(lock));

let D, id;
try {
  const ports = await freePorts();
  await startAgent({
    dir, name: "agent-d", apiPort: ports.api, quicPort: ports.quic,
    more: ["--engine", "ncompute", "--engine-distro", distro, "--engine-bundle", join(resources, "engine/engine-rootfs.tar.gz"), "--image-lock", lockPath],
  });
  D = agent(dir);
  await signIn(D, "owner-d@e2e.test");
  if (!(await D.get("/v1/rooms")).some((r) => r.id === room.id)) {
    const { code } = await A.post(`/v1/rooms/${room.id}/invites`);
    await D.post("/v1/rooms/join", { invite_code: code });
  }
  const p = await D.get("/v1/sharing");
  await D.put("/v1/sharing", {
    ...p, enabled: true,
    cpu: { max_cores: await sharedCores(D), max_utilization_pct: 100 },
    memory: { max_bytes: 2 * 2 ** 30 }, storage: { max_bytes: 4 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-node:*"] },
  });
  await D.post(`/v1/rooms/${room.id}/share-this-device`);

  // a)
  const seen = new Map();
  const t0 = Date.now();
  for (;;) {
    const { images, status } = await D.get("/v1/engine");
    for (const i of images) {
      const now = i.state === "waiting" || i.state === "failed" ? `${i.state}: ${i.detail}` : i.state;
      const list = seen.get(i.reference) ?? [];
      if (list.at(-1) !== now) {
        seen.set(i.reference, [...list, now]);
        console.log(`  +${((Date.now() - t0) / 1000).toFixed(0)}s ${i.reference}: ${now}${i.from ? ` (${[i.from].flat().join(", ")})` : ""}`);
      }
    }
    if (images.length === WANTED.length && images.every((i) => i.state === "ready")) break;
    if (Date.now() - t0 > 300000) throw new Error(`images not ready: ${JSON.stringify({ status, images })}`);
    await sleep(500);
  }
  check(WANTED.every((w) => seen.get(w)?.some((s) => s === "preparing" || s === "downloading")), "all three images came from computers in the group");

  // b)
  for (const t = Date.now(); !id; await sleep(1000)) {
    id = (await A.get("/v1/devices")).find((d) => d.name === "agent-d" && d.online)?.id;
    if (!id && Date.now() - t > 60000) throw new Error("agent-d did not come online in the room");
  }
  const job = await A.post(`/v1/rooms/${room.id}/jobs`, spec("node-on-a-new-computer", "", {
    image: "ncompute/worker-node:26", command: ["node", "/nc/in/main.mjs"],
    inline_files: { "main.mjs": "console.log('node ' + process.version);\n" },
    resources: { cpu_millicores: 250, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
    placement: { prefer_device: null, avoid_devices: [], pin_device: id },
  }));
  const done = await follow(A, job.id, { timeoutMs: 120000 });
  const ran = (await A.get(`/v1/jobs/${job.id}`)).executions.map((e) => e.device_name);
  check(done.state === "SUCCEEDED" && ran.at(-1) === "agent-d", `a Node.js job ran on the new computer (${done.state} on ${ran.join(", ") || "none"})`);

  // c)
  const left = ["agent-a", "agent-b"].flatMap((n) => {
    const tmp = join(E2E_ROOT, n, "tmp");
    return existsSync(tmp) ? readdirSync(tmp).filter((f) => f.startsWith("image-")) : [];
  });
  check(left.length === 0, `no temporary image files left on the senders (${left.length})`);
} finally {
  if (id) await A.del(`/v1/rooms/${room.id}/devices/${id}`).catch((e) => console.log(`  could not remove agent-d from the room: ${e.message}`));
  if (D) await D.post("/v1/agent/shutdown").catch(() => {});
  await sleep(4000);
  if (!/^ncompute-peer-test-[a-z0-9]{6}$/i.test(distro)) throw new Error(`unexpected name ${distro}`);
  const gone = spawnSync("wsl.exe", ["--unregister", distro], { windowsHide: true, stdio: "ignore" });
  console.log(`its engine was removed (${gone.status})`);
  rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}
