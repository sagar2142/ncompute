import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { follow, REPO, sleep, spec } from "./agent.mjs";
import { join } from "node:path";

const datasetChunk = 2 * 1024 * 1024;

export async function advancedJobs(api, room) {
  const root = `/v1/rooms/${room.id}`;
  const workspace = (name, script, extra = {}, files = {}) => api.post(root + "/workspace-jobs", {
    spec: spec(name, script, { mode: "LOCAL", collect_outputs: true, ...extra }), files,
  });
  const completed = async (job) => {
    const result = await follow(api, job.id, { timeoutMs: 65000 });
    assert.equal(result.state, "SUCCEEDED", JSON.stringify(result.error ?? result.waiting_reason));
    return result;
  };
  const recipeSource = await readFile(join(REPO, "apps/desktop/src/pages/JobRecipes.tsx"), "utf8");
  const summarize = recipeSource.match(/const summarize = `([^\x60]+)`;/)?.[1];
  const resize = recipeSource.match(/const resize = `([^\x60]+)`;/)?.[1];
  assert.ok(summarize && resize, "Could not find the two shipped recipes");

  const csv = await completed(await workspace("Summarize a CSV", summarize, { project: { entry: null, snapshot: null } }, {
    "input.csv": Buffer.from("product,in_stock,category\nFrame,12,Studio\nTripod,,Gear\nLight,4,Studio\n").toString("base64"),
  }));
  assert.equal(csv.result.rows, 3);
  assert.equal(csv.result.empty_cells, 1);
  const file = "sample.png";
  const images = await workspace("Resize images", resize, {
    mode: "DISTRIBUTED", env: { NC_IMAGE_SIZE: "64" }, collect_outputs: true,
    project: { entry: null, snapshot: null },
    partitions: 1, plan: { kind: "batch", items: [{ kind: "file", path: file }] },
  }, { [file]: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==" });
  const resized = await completed(images);
  const child = resized.children?.[0] ?? resized.stages?.[0];
  assert.ok(child, "The resize job did not create a stage");
  assert.ok((await api.get(`/v1/jobs/${child.id}/files`)).outputs.some(output => output.path === "resized.jpg"));
  console.log("Both shipped recipes produced real outputs in the job engine.");

  const bytes = Buffer.alloc(datasetChunk * 5, 42);
  const block = bytes.subarray(0, datasetChunk);
  const hash = createHash("sha256").update(block).digest("hex");
  const manifest = [{ path: "sample.bin", bytes: bytes.length, chunks: Array(5).fill(hash) }];
  const first = randomUUID();
  assert.deepEqual(await api.post(root + "/datasets", { id: first, name: "Studio dataset", files: manifest }), [hash]);
  await assert.rejects(api.post(root + `/datasets/${first}/publish`));
  await assert.rejects(api.post(root + `/datasets/${first}/chunks/${hash}`, { data: Buffer.alloc(block.length).toString("base64") }));
  await api.post(root + `/datasets/${first}/chunks/${hash}`, { data: block.toString("base64") });
  await api.post(root + `/datasets/${first}/publish`);
  const second = randomUUID();
  assert.deepEqual(await api.post(root + "/datasets", { id: second, name: "Studio dataset v2", files: manifest }), []);
  await api.post(root + `/datasets/${second}/publish`);
  const usesDataset = await completed(await workspace("Read the shared dataset",
    "import ncompute, pathlib\nncompute.result({'bytes': pathlib.Path('/nc/in/project/sample.bin').stat().st_size})",
    { project: { entry: null, snapshot: first } }));
  assert.equal(usesDataset.result.bytes, bytes.length);
  await assert.rejects(api.del(root + `/datasets/${first}`), /409.*attached to job history/);
  await api.del(root + `/datasets/${second}`);
  console.log("A 10 MiB dataset ran in the engine, reused chunks, and kept references from job history.");

  const firstStep = await completed(await workspace("01 Prepare rows",
    "from pathlib import Path\nPath('/nc/out/ready.txt').write_text('42')"));
  const secondStep = await completed(await workspace("02 Build report",
    "from pathlib import Path\nimport ncompute\np=Path('/nc/in/project/previous/ready.txt')\nncompute.result({'total': int(p.read_text()) if p.exists() else 0})"));
  const create = (name, templates, next_at) => api.post(root + "/automations", {
    id: randomUUID(), name, templates, next_at, repeat_minutes: null,
  });
  const workflow = await create("Studio report pipeline", [firstStep.id, secondStep.id], new Date().toISOString());
  async function waitFor(id, state) {
    const deadline = Date.now() + 65000;
    while (Date.now() < deadline) {
      const next = (await api.get(root + "/automations")).find(item => item.id === id);
      if (next.status === state) return next;
      if (next.status === "failed") throw new Error(next.message);
      await sleep(1000);
    }
    throw new Error(`Automation did not reach ${state}`);
  }
  const executed = await waitFor(workflow.id, "succeeded");
  assert.equal(executed.jobs.length, 2);
  assert.equal((await api.get(`/v1/jobs/${executed.jobs[1]}`)).result.total, 42);
  const future = await create("Overnight CSV", [csv.id], new Date(Date.now() + 3600_000).toISOString());
  assert.equal(future.status, "waiting");
  await api.post(root + `/automations/${future.id}/run`);
  assert.equal((await waitFor(future.id, "succeeded")).jobs.length, 1);
  const daily = await api.post(root + "/automations", {
    id: randomUUID(), name: "Daily stock summary", templates: [csv.id],
    next_at: new Date(Date.now() + 2 * 3600_000).toISOString(), repeat_minutes: 1440,
  });
  assert.equal(daily.status, "waiting");
  console.log("A two-step workflow passed a file to the next job, and a scheduled job ran on demand.");
}
