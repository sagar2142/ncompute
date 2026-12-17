// Scenario 30: the first computer of a group has nobody to get job images from (ADR-0017):
//   a) a Node.js job waits and says that its environment is missing, instead of being given to
//      the computer and turned down;
//   b) its owner downloads the environment: the connection breaks half way, the download goes on
//      where it stopped, the image is checked against the pinned id, and the job runs;
//   c) a file that is not a pinned environment is refused, the right one is imported;
//   d) an app version that no longer pins an environment removes it from the engine, and only it.
// The "release page" is a server of this scenario. The engine is a WSL system of its own, removed
// at the end.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { pipeline } from "node:stream/promises";
import { E2E_ROOT, follow, sleep, spec } from "./agent.mjs";
import { followImages, freshAgent, lockOf, shareIn } from "./fresh-engine.mjs";

const NODE = "ncompute/worker-node:26";
const PYTHON = "ncompute/worker-python:3.12-cpu";
const check = (ok, what) => {
  console.log(`${ok ? "VERIFIED" : "MISMATCH"}: ${what}`);
  if (!ok) process.exitCode = 1;
};

const files = mkdtempSync(join(E2E_ROOT, "release-page-"));
const ranges = [];
const server = createServer((req, res) => {
  const size = statSync(archive(NODE)).size;
  const from = Number(/^bytes=(\d+)-$/.exec(req.headers.range ?? "")?.[1] ?? 0);
  ranges.push(from);
  res.writeHead(from ? 206 : 200, { "content-length": size - from });
  // The first answer breaks off in the middle.
  const part = createReadStream(archive(NODE), ranges.length === 1 ? { end: Math.floor(size / 2) } : { start: from });
  part.on("data", (d) => res.write(d));
  part.on("end", () => (ranges.length === 1 ? setTimeout(() => res.destroy(), 500) : res.end()));
});
const archive = (ref) => join(files, `${ref.replace(/\W+/g, "-")}.tar`);

let fresh;
try {
  const lock = lockOf([PYTHON, NODE]);
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  for (const image of lock.images) {
    execFileSync("docker", ["image", "save", "--output", archive(image.reference), image.reference]);
    image.size = statSync(archive(image.reference)).size;
    const sha = createHash("sha256");
    await pipeline(createReadStream(archive(image.reference)), sha);
    image.archive_sha256 = sha.digest("hex");
    delete image.url;
    if (image.reference === NODE) image.url = `http://127.0.0.1:${server.address().port}/node.tar`;
  }
  fresh = await freshAgent({ name: "agent-e", lock });
  const E = fresh.api;
  const room = await E.post("/v1/rooms", { name: "alone" });
  await shareIn(E, room.id);
  const state = (images, ref) => images.find((i) => i.reference === ref);

  // a)
  await followImages(E, (images) => images.length === 2 && images.every((i) => i.state === "waiting" && !/engine|checking/.test(i.detail)));
  const { images } = await E.get("/v1/engine");
  check(state(images, NODE).download && !state(images, PYTHON).download, "the app offers the download of the one that is on the release page");
  const job = await E.post(`/v1/rooms/${room.id}/jobs`, spec("node-alone", "", {
    image: NODE, command: ["node", "/nc/in/main.mjs"],
    inline_files: { "main.mjs": "console.log('node ' + process.version);\n" },
    resources: { cpu_millicores: 250, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
  }));
  let waiting;
  for (const t = Date.now(); !/job environment/.test(waiting?.waiting_reason) && Date.now() - t < 60000; await sleep(1000)) waiting = await E.get(`/v1/jobs/${job.id}`);
  check(waiting.state === "PENDING" && waiting.waiting_reason?.includes(`job environment ${NODE} is not ready`), `the job says what is missing (${waiting.state}: ${waiting.waiting_reason})`);

  // b)
  await E.post("/v1/images/get", { reference: NODE });
  const seen = await followImages(E, (images) => state(images, NODE).state === "ready");
  check(seen.get(NODE).includes("downloading") && ranges.length === 2 && ranges[1] > 0, `the download went on where it broke off (asked from byte ${ranges.join(", then ")})`);
  const done = await follow(E, job.id, { timeoutMs: 120000 });
  check(done.state === "SUCCEEDED" && done.epoch === 1, `the waiting job ran, at its first start (${done.state}, epoch ${done.epoch})`);

  // c)
  const other = join(files, "other.tar");
  writeFileSync(other, "not an image");
  const refused = await E.post("/v1/images/import", { path: other }).then(() => "accepted", (e) => e.message);
  check(/not a job environment of this app version/.test(refused), `another file is refused (${refused})`);
  await E.post("/v1/images/import", { path: archive(PYTHON) });
  await followImages(E, (images) => state(images, PYTHON).state === "ready");
  check(true, "Python was imported from its file");

  // d)
  const ready = (ref) => (images) => state(images, ref)?.state === "ready";
  await followImages(await fresh.update({ ...lock, images: lock.images.filter((i) => i.reference === PYTHON) }), ready(PYTHON));
  const back = await fresh.update(lock);
  await followImages(back, ready(PYTHON));
  const node = state((await back.get("/v1/engine")).images, NODE);
  check(node.state !== "ready", `the update removed Node.js and kept Python (Node.js: ${node.state})`);
} finally {
  server.close();
  await fresh?.remove();
  rmSync(files, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}
