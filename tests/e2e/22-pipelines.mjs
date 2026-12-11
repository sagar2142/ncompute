// Scenario 22: pipelines. One request submits four steps that name each other:
//
//   prep ──► train ──► report        broken ──► never
//
// prep publishes a 1 MiB object and returns a result; train runs only after prep succeeded,
// reads prep's result from /nc/in/after/<prep id>.json (and $NC_AFTER_PREP) and the object
// from /nc/in/objects/data; report runs after train. broken exits non-zero, so never (which
// runs after it) fails without running. Verifies the order from the executions' times, the
// bytes and result that reached train, and that never has no execution.
import { A_DIR, agent, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
await shareForTest(A);
await sleep(5000);
await waitSchedulable(A, "agent-a");

const prep = `
import hashlib, os, ncompute
from ncompute import objects
data = hashlib.sha256(b"pipeline").digest() * (1 << 15)
with open(os.path.join(objects.output_dir("data"), "rows.bin"), "wb") as f:
    f.write(data)
ncompute.result({"rows": 4096, "sha256": hashlib.sha256(data).hexdigest()})
`;
const train = `
import hashlib, json, os, ncompute
from ncompute import objects
after = os.environ["NC_AFTER_PREP"]
earlier = json.load(open(after))
data = open(os.path.join(objects.input_dir("data"), "rows.bin"), "rb").read()
ncompute.result({"rows": earlier["rows"], "expected": earlier["sha256"], "got": hashlib.sha256(data).hexdigest(),
                 "listed": sorted(os.listdir("/nc/in/after"))})
`;
const report = `
import json, os, ncompute
ncompute.result({"trained_on": json.load(open(os.environ["NC_AFTER_TRAIN"]))["rows"]})
`;
const step = (key, script, extra = {}) => ({ key, spec: spec(`pipeline: ${key}`, script, { max_retries: 0 }), ...extra });
const submitted = await A.post(`/v1/rooms/${room.id}/pipelines`, {
  name: "e2e",
  steps: [
    step("report", report, { after: ["train"] }),
    step("train", train, { after: ["prep"], objects: [{ step: "prep", name: "data" }] }),
    step("prep", prep),
    step("broken", "raise SystemExit(3)\n"),
    step("never", "print('should not run')\n", { after: ["broken"] }),
  ],
});
const id = Object.fromEntries(submitted.steps.map((s) => [s.key, s.job.id]));
console.log(`  submitted in order: ${submitted.steps.map((s) => s.key).join(", ")}`);
const t = {};
for (const key of ["prep", "train", "report", "broken", "never"]) {
  console.log(`  ${key}:`);
  t[key] = await follow(A, id[key], { timeoutMs: 300000 });
}
const started = (j) => Date.parse(j.executions.find((e) => e.state === "SUCCEEDED")?.started_at ?? "");
const ended = (j) => Date.parse(j.finished_at ?? "");

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= cond;
};
check(["prep", "train", "report"].every((k) => t[k].state === "SUCCEEDED"), "prep, train and report succeeded");
check(started(t.train) >= ended(t.prep) && started(t.report) >= ended(t.train), "each step started after the one it runs after ended");
check(t.train.result?.rows === 4096 && t.train.result?.listed?.[0] === `${id.prep}.json`, "train read prep's result from /nc/in/after");
check(t.train.result?.got === t.train.result?.expected, "train read the exact bytes of prep's object");
check(t.report.result?.trained_on === 4096, "report read train's result");
check(t.broken.state === "FAILED", "broken failed");
check(t.never.state === "FAILED" && t.never.executions.length === 0 && /Did not run/.test(t.never.error ?? ""),
  `never failed without running (${t.never.error})`);
check(t.prep.next_steps?.map((s) => s.name).join() === "pipeline: train", "prep lists train as its next step");
if (!ok) process.exit(1);
