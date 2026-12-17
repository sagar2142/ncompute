// Scenario 29: a computer that just joined has an empty engine of its own (the app's WSL engine,
// not the Docker the other test agents share) and gets the standard job images from the group:
//   a) Python, the egress proxy and Node.js arrive from its peers, are checked against the
//      pinned ids and loaded; nothing was bundled with this agent;
//   b) a Node.js job pinned to the new computer runs there;
//   c) the senders exported the images straight into their stores: no temporary copy is left.
// The engine is a WSL system of this scenario's own, removed at the end.
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { A_DIR, agent, E2E_ROOT, follow, sleep, spec } from "./agent.mjs";
import { followImages, freshAgent, lockOf, shareIn } from "./fresh-engine.mjs";

const WANTED = ["ncompute/worker-python:3.12-cpu", "ncompute/egress-proxy:1", "ncompute/worker-node:26"];
const check = (ok, what) => {
  console.log(`${ok ? "VERIFIED" : "MISMATCH"}: ${what}`);
  if (!ok) process.exitCode = 1;
};

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
let id;
const fresh = await freshAgent({ name: "agent-d", lock: lockOf(WANTED) });
const D = fresh.api;
try {
  if (!(await D.get("/v1/rooms")).some((r) => r.id === room.id)) {
    const { code } = await A.post(`/v1/rooms/${room.id}/invites`);
    await D.post("/v1/rooms/join", { invite_code: code });
  }
  await shareIn(D, room.id);

  // a)
  const seen = await followImages(D, (images) => images.length === WANTED.length && images.every((i) => i.state === "ready"));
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
  await fresh.remove();
}
