/**
 * What a job runs in (its runtime) and what shape it has (its kind), with starter code for
 * each combination. Pure data: the composer, the job list and the tests share it.
 *
 * Bash jobs run in the Python worker image (Debian, bash 5.2, coreutils, awk, Python 3.12):
 * the image's supervisor runs any command, and a script reports progress with a `##NC` line
 * on stdout and its result by writing /nc/out/result.json, as the Python SDK does.
 * Node.js jobs follow the same protocol in their own image (Node.js LTS plus the supervisor).
 */
import type { JobSpec } from "./types";

export const PYTHON_IMAGE = "ncompute/worker-python:3.12-cpu";
export const PYTORCH_CPU_IMAGE = "ncompute/worker-pytorch:2.14.1-cpu";
export const CUDA_IMAGE = "ncompute/worker-pytorch:2.14.1-cu130";
export const NODE_IMAGE = "ncompute/worker-node:26";

/** Friendly names for the standard job environments. */
export function imageLabel(ref: string): { name: string; detail: string } {
  if (ref.includes("cu1")) return { name: "PyTorch with CUDA", detail: "GPU jobs" };
  if (ref.includes("worker-pytorch")) return { name: "PyTorch", detail: "AI models and machine learning on the processor" };
  if (ref.includes("worker-python")) return { name: "Python", detail: "Python and Bash jobs" };
  if (ref.includes("worker-node")) return { name: "Node.js", detail: "JavaScript jobs" };
  if (ref.includes("egress-proxy")) return { name: "Network gate", detail: "Filters internet access for jobs" };
  return { name: ref, detail: "" };
}

export type RuntimeId = "python" | "node" | "bash" | "pytorch" | "cuda";
export type JobKind = "script" | "project" | "batch" | "sweep" | "training";

export interface Runtime {
  id: RuntimeId;
  name: string;
  version: string;
  image: string;
  /** The inline file the editor holds. */
  file: "main.py" | "main.mjs" | "run.sh";
  language: "Python" | "JavaScript" | "Bash";
  /** Extensions a project folder's entry script may have; none: no project folders. */
  entries: string[];
  gpu: boolean;
  note: string;
}

export const RUNTIMES: Runtime[] = [
  { id: "python", name: "Python", version: "3.12", image: PYTHON_IMAGE, file: "main.py", language: "Python", entries: [".py"], gpu: false, note: "Standard library, Pillow and the Ncompute SDK" },
  { id: "node", name: "Node.js", version: "26 LTS", image: NODE_IMAGE, file: "main.mjs", language: "JavaScript", entries: [".mjs", ".js", ".cjs"], gpu: false, note: "JavaScript with Node's built-in modules" },
  { id: "bash", name: "Bash", version: "5.2", image: PYTHON_IMAGE, file: "run.sh", language: "Bash", entries: [], gpu: false, note: "Shell commands with coreutils, awk and python3" },
  { id: "pytorch", name: "PyTorch", version: "2.14 CPU", image: PYTORCH_CPU_IMAGE, file: "main.py", language: "Python", entries: [".py"], gpu: false, note: "PyTorch and NumPy on the processor" },
  { id: "cuda", name: "PyTorch CUDA", version: "2.14 · CUDA 13", image: CUDA_IMAGE, file: "main.py", language: "Python", entries: [".py"], gpu: true, note: "NVIDIA Turing or newer with a CUDA 13 driver" },
];

export const runtime = (id: RuntimeId): Runtime => RUNTIMES.find((r) => r.id === id)!;

export interface Kind {
  id: JobKind;
  label: string;
  description: string;
  runtimes: RuntimeId[];
}

export const KINDS: Kind[] = [
  { id: "script", label: "Script", description: "One script on the best available computer.", runtimes: ["python", "node", "bash", "pytorch", "cuda"] },
  { id: "project", label: "Project folder", description: "Share a folder and run its entry script.", runtimes: ["python", "node", "pytorch", "cuda"] },
  { id: "batch", label: "Batch", description: "One run per file or CSV row, spread across computers.", runtimes: ["python", "node", "bash", "pytorch", "cuda"] },
  { id: "sweep", label: "Parameter sweep", description: "One trial per combination of parameter values.", runtimes: ["python", "node", "bash", "pytorch", "cuda"] },
  { id: "training", label: "Multi-PC training", description: "Train one PyTorch model across 2–8 GPU computers.", runtimes: ["cuda"] },
];

export const kind = (id: JobKind): Kind => KINDS.find((k) => k.id === id)!;

/** The runtime a submitted job used (for reruns). */
export function runtimeOf(spec: Pick<JobSpec, "image" | "command" | "resources">): RuntimeId {
  if (spec.command[0] === "bash") return "bash";
  if (spec.command[0] === "node" || spec.image.startsWith("ncompute/worker-node:")) return "node";
  if (spec.image === CUDA_IMAGE || (spec.image.startsWith("ncompute/worker-pytorch:") && spec.resources.gpu)) return "cuda";
  if (spec.image.startsWith("ncompute/worker-pytorch:")) return "pytorch";
  return "python";
}

/** The container command for a runtime: the image runs /nc/in/main.py by default. */
export function commandFor(id: RuntimeId): string[] {
  return id === "bash" ? ["bash", "/nc/in/run.sh"] : id === "node" ? ["node", "/nc/in/main.mjs"] : [];
}

/** The files in a project that can be its entry script in a runtime. */
export function entryScripts(paths: string[], id: RuntimeId): string[] {
  const ext = runtime(id).entries;
  return paths.filter((path) => ext.some((e) => path.endsWith(e)));
}

/** The entry script to preselect: a conventional name at the top, else the first script. */
export function defaultEntry(paths: string[], id: RuntimeId): string {
  const scripts = entryScripts(paths, id);
  const named = id === "node" ? ["index.mjs", "index.js", "main.mjs", "main.js", "index.cjs"] : ["main.py"];
  return named.find((name) => scripts.includes(name)) ?? scripts[0] ?? "";
}

const pythonScript = `import hashlib
import ncompute

n = 2_000_000
h = hashlib.sha256()
for i in range(n):
    h.update(i.to_bytes(8, "little"))
    if i % 200_000 == 0:
        ncompute.progress(i / n, step=i)

ncompute.progress(1.0)
ncompute.result({"sha256": h.hexdigest(), "n": n})
`;

const pythonBatch = `import hashlib, json, os
from pathlib import Path
import ncompute

item = json.loads(os.environ["NC_BATCH_ITEM"])
if item["kind"] == "file":
    path = Path("/nc/in/project") / item["path"]
    with path.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    ncompute.result({"file": item["path"], "sha256": digest})
else:
    ncompute.result({"row": item["values"]})
`;

const pythonSweep = `import json, os
import ncompute

params = json.loads(os.environ["NC_PARAMETERS"])
n = params["n"]
ncompute.result({"sum": sum(range(n))})
`;

const pytorchScript = `import torch
import ncompute

torch.manual_seed(0)
x = torch.randn(2048, 16)
y = x[:, :4].sum(dim=1, keepdim=True)
model = torch.nn.Linear(16, 1)
optimizer = torch.optim.SGD(model.parameters(), lr=0.05)

steps = 200
for step in range(steps):
    optimizer.zero_grad()
    loss = torch.nn.functional.mse_loss(model(x), y)
    loss.backward()
    optimizer.step()
    if (step + 1) % 20 == 0:
        ncompute.progress((step + 1) / steps, step=step + 1)

ncompute.result({"loss": loss.item()})
`;

const pytorchSweep = `import json, os
import torch
import ncompute

params = json.loads(os.environ["NC_PARAMETERS"])
torch.manual_seed(0)
x = torch.randn(2048, 16)
y = x[:, :4].sum(dim=1, keepdim=True)
model = torch.nn.Linear(16, 1)
optimizer = torch.optim.AdamW(model.parameters(), lr=params["learning_rate"])

steps = 200
for step in range(1, steps + 1):
    optimizer.zero_grad()
    loss = torch.nn.functional.mse_loss(model(x), y)
    loss.backward()
    optimizer.step()
    if step % 10 == 0:
        ncompute.progress(step / steps, step=step)

ncompute.result({"loss": loss.item(), "parameters": params})
`;

/** The values a new sweep starts with, for its starter code. */
export const sweepStart = (r: RuntimeId) =>
  r === "cuda" || r === "pytorch" ? { name: "learning_rate", values: "[0.003, 0.01, 0.03]" } : { name: "n", values: "[10000, 50000, 100000]" };

export const cudaScript = `from pathlib import Path
import json, os
import ncompute
import torch
from ncompute.checkpoint import Checkpointer
from ncompute.torch import load_training_state, save_training_state

params = json.loads(os.environ.get("NC_PARAMETERS", "{}"))
torch.manual_seed(31)
model = torch.nn.Linear(16, 1).cuda()
optimizer = torch.optim.AdamW(model.parameters(), lr=float(params.get("learning_rate", 0.01)))
# For a large model that trains for minutes: PyTorch first builds programs for this model and card.
# It takes about half a minute, and the steps are often a third faster after that.
# model.compile()
x = torch.randn(4096, 16, device="cuda")
y = x[:, :4].sum(dim=1, keepdim=True)

checkpoint = Checkpointer()
previous = checkpoint.restore()
start = load_training_state(previous, model, optimizer)["step"] if previous else 0
for step in range(start, 100):
    optimizer.zero_grad()
    # Half precision where it is safe: a large model takes less graphics memory and trains faster.
    with torch.autocast("cuda", dtype=torch.bfloat16):
        loss = torch.nn.functional.mse_loss(model(x), y)
    loss.backward()
    optimizer.step()
    if (step + 1) % 10 == 0:
        ncompute.metric(loss=loss.item(), step=step + 1)
        ncompute.progress((step + 1) / 100, step=step + 1)
    if checkpoint.should_checkpoint():
        checkpoint.save(lambda directory: save_training_state(directory, model, optimizer, step=step + 1), step=step + 1)

torch.save(model.state_dict(), Path("/nc/out/model.pt"))
ncompute.result({"loss": torch.nn.functional.mse_loss(model(x), y).item(), "gpu": torch.cuda.get_device_name(0), "parameters": params})
`;

const training = `import copy
import torch
from ncompute.training import run_round

STEPS = 200  # what each computer does on its own in a round, before the models are averaged

torch.manual_seed(42)
x = torch.randn(16384, 16)
y = torch.sin(x[:, :4]).sum(dim=1, keepdim=True)
model = torch.nn.Sequential(torch.nn.Linear(16, 64), torch.nn.Tanh(), torch.nn.Linear(64, 1)).cuda()
# With this one, a round moves the shared model to the average of what the computers learned.
optimizer = torch.optim.SGD(model.parameters(), lr=1.0)

def train_shard(model, rank, workers):
    data, target = x[rank::workers].cuda(), y[rank::workers].cuda()  # this computer's share
    local = copy.deepcopy(model)
    steps = torch.optim.AdamW(local.parameters(), lr=0.003)
    for _ in range(STEPS):
        batch = torch.randint(len(data), (256,), device="cuda")
        loss = torch.nn.functional.mse_loss(local(data[batch]), target[batch])
        steps.zero_grad()
        loss.backward()
        steps.step()
    # A round collects gradients. The gradient of this sum is what the steps above changed.
    learned = sum((p * (p - q).detach()).sum() for p, q in zip(model.parameters(), local.parameters()))
    return learned - learned.detach() + loss.detach(), len(data)

run_round(model, optimizer, train_shard)
`;

const bashScript = `#!/usr/bin/env bash
# Files written to /nc/out are kept with the job.
set -euo pipefail

progress() { echo "##NC {\\"event\\":\\"progress\\",\\"fraction\\":$1}"; }

steps=5
total=0
for i in $(seq 1 "$steps"); do
  total=$((total + i * i))
  progress "$(awk -v i="$i" -v n="$steps" 'BEGIN { print i / n }')"
done

echo "Sum of squares: $total"
printf '{"sum_of_squares": %d}\\n' "$total" > /nc/out/result.json
`;

const bashBatch = `#!/usr/bin/env bash
# NC_BATCH_ITEM is this run's input as JSON: a file under /nc/in/project or a CSV row.
set -euo pipefail

field() { python3 -c 'import json, os, sys; print(json.loads(os.environ["NC_BATCH_ITEM"]).get(sys.argv[1], ""))' "$1"; }

if [ "$(field kind)" = file ]; then
  path=$(field path)
  digest=$(sha256sum "/nc/in/project/$path" | cut -d' ' -f1)
  python3 -c 'import json, sys; print(json.dumps({"file": sys.argv[1], "sha256": sys.argv[2]}))' "$path" "$digest" > /nc/out/result.json
else
  printf '%s\\n' "$NC_BATCH_ITEM" > /nc/out/result.json
fi
`;

const bashSweep = `#!/usr/bin/env bash
# NC_PARAMETERS is this trial's values as JSON, for example {"n": 10000}.
set -euo pipefail

n=$(python3 -c 'import json, os; print(json.loads(os.environ["NC_PARAMETERS"])["n"])')
sum=$(seq 0 $((n - 1)) | awk '{ s += $1 } END { printf "%d", s }')
printf '{"n": %d, "sum": %s}\\n' "$n" "$sum" > /nc/out/result.json
`;

const nodeScript = `// Files written to /nc/out are kept with the job.
import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";

// A "##NC" line on stdout reports progress; /nc/out/result.json is the result.
const progress = (fraction) => console.log("##NC " + JSON.stringify({ event: "progress", fraction }));
const result = (value) => writeFileSync("/nc/out/result.json", JSON.stringify(value));

const n = 2_000_000;
const hash = createHash("sha256");
const word = Buffer.alloc(8);
for (let i = 0; i < n; i++) {
  word.writeBigUInt64LE(BigInt(i));
  hash.update(word);
  if (i % 200_000 === 0) progress(i / n);
}

progress(1);
result({ sha256: hash.digest("hex"), n });
`;

const nodeBatch = `// NC_BATCH_ITEM is this run's input as JSON: a file under /nc/in/project or a CSV row.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const item = JSON.parse(process.env.NC_BATCH_ITEM);
const result = (value) => writeFileSync("/nc/out/result.json", JSON.stringify(value));

if (item.kind === "file") {
  const data = readFileSync("/nc/in/project/" + item.path);
  result({ file: item.path, sha256: createHash("sha256").update(data).digest("hex") });
} else {
  result({ row: item.values });
}
`;

const nodeSweep = `// NC_PARAMETERS is this trial's values as JSON, for example {"n": 10000}.
import { writeFileSync } from "node:fs";

const { n } = JSON.parse(process.env.NC_PARAMETERS);
let sum = 0;
for (let i = 0; i < n; i++) sum += i;
writeFileSync("/nc/out/result.json", JSON.stringify({ n, sum }));
`;

export const datasetNode = `import { readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const files = readdirSync("/nc/in/project", { recursive: true })
  .map((name) => join("/nc/in/project", name))
  .filter((path) => statSync(path).isFile());
const bytes = files.reduce((total, path) => total + statSync(path).size, 0);
writeFileSync("/nc/out/result.json", JSON.stringify({ files: files.length, bytes }));
`;

export const datasetPython = `from pathlib import Path
import ncompute

files = [path for path in Path("/nc/in/project").rglob("*") if path.is_file()]
ncompute.result({"files": len(files), "bytes": sum(path.stat().st_size for path in files)})
`;

export const datasetBash = `#!/usr/bin/env bash
set -euo pipefail

files=$(find /nc/in/project -type f | wc -l)
bytes=$(du -sb /nc/in/project | cut -f1)
printf '{"files": %d, "bytes": %d}\\n' "$files" "$bytes" > /nc/out/result.json
`;

/** Starter code for a kind in a runtime. Project folders bring their own code: empty. */
export function starter(k: JobKind, r: RuntimeId): string {
  if (k === "project") return "";
  if (k === "training") return training;
  if (r === "bash") return k === "batch" ? bashBatch : k === "sweep" ? bashSweep : bashScript;
  if (r === "node") return k === "batch" ? nodeBatch : k === "sweep" ? nodeSweep : nodeScript;
  if (k === "batch") return pythonBatch;
  if (k === "sweep") return r === "cuda" ? cudaScript : r === "pytorch" ? pytorchSweep : pythonSweep;
  return r === "cuda" ? cudaScript : r === "pytorch" ? pytorchScript : pythonScript;
}

/** The dataset example in a runtime's language. */
export function datasetStarter(r: RuntimeId): string {
  return r === "bash" ? datasetBash : r === "node" ? datasetNode : datasetPython;
}

/** Every starter, so the composer knows when the editor still holds unchanged example code. */
export function isStarter(code: string): boolean {
  if (code === datasetPython || code === datasetBash || code === datasetNode) return true;
  return KINDS.some((k) => k.runtimes.some((r) => starter(k.id, r) === code));
}
