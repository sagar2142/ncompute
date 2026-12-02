import { useRef, useState, type ChangeEvent, type DragEvent, type FormEvent } from "react";
import { Button, Card, cx, Field, inputClass, Notice } from "../components/ui";
import { EstimatePanel } from "../components/EstimatePanel";
import { AgentError, api, PYTORCH_CUDA_IMAGE as CUDA_IMAGE } from "../lib/api";
import { bytes } from "../lib/format";
import { csvItems, droppedFiles, encodeFiles, folderFiles, MAX_FILES, MAX_FILE_BYTES, MAX_ITEMS, sweepPlan } from "../lib/jobWorkspace";
import type { DraftFile, ParameterDraft } from "../lib/jobWorkspace";
import { usePoll } from "../lib/store";
import type { BatchItem, Dataset, ExecutionMode, GpuCapacity, JobPlan, JobSpec, JobView, RoomView } from "../lib/types";

type RunMode = "script" | "project" | "batch" | "sweep" | "training";
const modes: { id: RunMode; label: string }[] = [
  { id: "script", label: "Python script" }, { id: "project", label: "Project folder" },
  { id: "batch", label: "Batch job" }, { id: "sweep", label: "Experiment sweep" },
  { id: "training", label: "Multi-PC training" },
];
const sample = `import hashlib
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

const templates: Record<RunMode, string> = {
  script: sample,
  project: "",
  batch: `import hashlib, json, os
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
`,
  sweep: `import json, os
import ncompute

params = json.loads(os.environ["NC_PARAMETERS"])
n = params["n"]
ncompute.result({"sum": sum(range(n))})
`,
  training: `import torch
from ncompute.training import run_round

torch.manual_seed(42)
x = torch.randn(4096, 16)
y = x[:, :4].sum(dim=1, keepdim=True)
model = torch.nn.Linear(16, 1).cuda()
optimizer = torch.optim.SGD(model.parameters(), lr=0.1, momentum=0.9)

def shard_loss(model, rank, workers):
    start, end = len(x) * rank // workers, len(x) * (rank + 1) // workers
    loss = torch.nn.functional.mse_loss(model(x[start:end].cuda()), y[start:end].cuda())
    return loss, end - start

run_round(model, optimizer, shard_loss)
`,
};

const datasetExample = `from pathlib import Path
import ncompute

files = [path for path in Path("/nc/in/project").rglob("*") if path.is_file()]
ncompute.result({"files": len(files), "bytes": sum(path.stat().st_size for path in files)})
`;

const cudaDriverMajor = 13;
const cudaRequirements = { min_compute_capability: { major: 7, minor: 5 }, min_cuda_driver: `${cudaDriverMajor}.0` };

const cudaExample = `from pathlib import Path
import json, os
import ncompute
import torch
from ncompute.checkpoint import Checkpointer
from ncompute.torch import load_training_state, save_training_state

params = json.loads(os.environ.get("NC_PARAMETERS", "{}"))
torch.manual_seed(31)
model = torch.nn.Linear(16, 1).cuda()
optimizer = torch.optim.AdamW(model.parameters(), lr=float(params.get("learning_rate", 0.01)))
x = torch.randn(4096, 16, device="cuda")
y = x[:, :4].sum(dim=1, keepdim=True)

checkpoint = Checkpointer()
previous = checkpoint.restore()
start = load_training_state(previous, model, optimizer)["step"] if previous else 0
for step in range(start, 100):
    optimizer.zero_grad()
    loss = torch.nn.functional.mse_loss(model(x), y)
    loss.backward()
    optimizer.step()
    if (step + 1) % 10 == 0:
        ncompute.progress((step + 1) / 100, step=step + 1)
    if checkpoint.should_checkpoint():
        checkpoint.save(lambda directory: save_training_state(directory, model, optimizer, step=step + 1), step=step + 1)

torch.save(model.state_dict(), Path("/nc/out/model.pt"))
ncompute.result({"loss": torch.nn.functional.mse_loss(model(x), y).item(), "gpu": torch.cuda.get_device_name(0), "parameters": params})
`;

export const defaultJob: JobSpec = {
  name: "sha256-batch", image: "ncompute/worker-python:3.12-cpu", command: [], env: {},
  resources: { cpu_millicores: 250, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
  inputs: [], mode: "AUTO", placement: { prefer_device: null, avoid_devices: [], pin_device: null },
  estimate: { class: "cpu-batch", reference_runtime_s: 60, work_units: null, long_running: false },
  max_retries: 2, network: false, partitions: null, reduce: false, inline_files: {},
};

type PickedFolder = { reviewed: DraftFile[]; skipped: number };

export function JobComposer({ room, replay, dataset, onCancel, onSubmitted, onTrainingSubmitted }: {
  room: RoomView; replay: JobView | null; dataset?: Dataset | null; onCancel: () => void; onSubmitted: (id: string) => void; onTrainingSubmitted: () => void;
}) {
  const original = replay?.spec;
  const base = original ?? defaultJob;
  const initialMode: RunMode = original?.plan?.kind ?? (original?.project?.entry ? "project" : "script");
  const [mode, setMode] = useState<RunMode>(initialMode);
  const [name, setName] = useState(dataset ? "Inspect dataset" : base.name);
  const [script, setScript] = useState(original?.inline_files["main.py"] ?? (dataset ? datasetExample : templates[initialMode]));
  const [image, setImage] = useState(base.image);
  const [vramMiB, setVramMiB] = useState((base.resources.gpu?.vram_bytes ?? 1024 * 2 ** 20) / 2 ** 20);
  const [checkpoint, setCheckpoint] = useState(base.checkpoint.adapter);
  const [workers, setWorkers] = useState<string[]>([]);
  const [rounds, setRounds] = useState(8);
  const [cores, setCores] = useState(base.resources.cpu_millicores / 1000);
  const [memMiB, setMemMiB] = useState(base.resources.memory_bytes / 2 ** 20);
  const [placement, setPlacement] = useState<ExecutionMode>(base.mode);
  const [pin, setPin] = useState(base.placement.pin_device ?? "");
  const [estimate, setEstimate] = useState(base.estimate.reference_runtime_s?.toString() ?? "");
  const [retries, setRetries] = useState(base.max_retries);
  const [parts, setParts] = useState(base.plan ? 1 : (base.partitions ?? 1));
  const [reduce, setReduce] = useState(base.reduce ?? false);
  const initialItems = original?.plan?.kind === "batch" ? original.plan.items : null;
  const [source, setSource] = useState<"images" | "csv">(initialItems?.[0]?.kind === "row" ? "csv" : "images");
  const [items, setItems] = useState<BatchItem[] | null>(initialItems);
  const [csvName, setCsvName] = useState(initialItems?.[0]?.kind === "row" ? "Saved CSV rows" : "");
  const [batchPrefix, setBatchPrefix] = useState("");
  const [params, setParams] = useState<ParameterDraft[]>(original?.plan?.kind === "sweep"
    ? Object.entries(original.plan.parameters).map(([name, values]) => ({ name, values: JSON.stringify(values) }))
    : [{ name: "n", values: "[10000, 50000, 100000]" }]);
  const [folder, setFolder] = useState<PickedFolder | null>(null);
  const [exclude, setExclude] = useState<Set<string>>(new Set());
  const [entry, setEntry] = useState(original?.project?.entry ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reading, setReading] = useState(false);
  const request = useRef<{ payload: string; id: string } | null>(null);
  const saved = usePoll(() => replay && original?.project?.snapshot ? api.workspaceFiles(replay.id) : Promise.resolve(null), 0);

  const needsFolder = mode === "project" || (mode === "batch" && source === "images");
  const selected = folder?.reviewed.filter(file => !exclude.has(file.path)) ?? [];
  const selectedBytes = selected.reduce((sum, { file }) => sum + file.size, 0);
  const paths = folder ? selected.map(file => file.path) : dataset?.files.map(file => file.path) ?? saved.data?.project.map(file => file.path) ?? [];
  const scripts = paths.filter(path => path.endsWith(".py"));
  const overLimit = selected.length > MAX_FILES || selectedBytes > MAX_FILE_BYTES;
  const fileReview = folder?.reviewed ?? [];
  const usesCuda = image === CUDA_IMAGE || (image === base.image && !!base.resources.gpu);
  const sharesEnoughVram = (gpu: GpuCapacity) =>
    gpu.shared && Math.min(gpu.vram_bytes.contributed, gpu.vram_bytes.available + gpu.vram_bytes.utilized) - gpu.vram_bytes.reserved >= vramMiB * 2 ** 20;
  const gpuCandidates = room.devices.filter(device => !device.revoked && device.online && device.capacity?.gpus.some(sharesEnoughVram));
  const compatibleGpus = image === CUDA_IMAGE ? gpuCandidates.filter(device => device.capacity?.gpus.some(gpu => {
    const cc = gpu.compute_capability;
    const minimum = cudaRequirements.min_compute_capability;
    return sharesEnoughVram(gpu)
      && !!cc && (cc.major > minimum.major || (cc.major === minimum.major && cc.minor >= minimum.minor))
      && Number(gpu.cuda_driver_version?.split(".")[0]) >= cudaDriverMajor;
  })) : gpuCandidates;
  const preparedGpus = compatibleGpus.filter(device => device.summary?.cached_images?.includes(image));
  const unavailableWorkers = workers.filter(id => !preparedGpus.some(device => device.id === id));

  function changeImage(next: string) {
    setImage(next);
    if (next === CUDA_IMAGE) {
      if (script === templates[mode] && (mode === "script" || mode === "sweep")) {
        setScript(cudaExample);
        setCheckpoint("pytorch");
      }
      if (mode === "sweep" && params.length === 1 && params[0]?.name === "n") setParams([{ name: "learning_rate", values: "[0.003, 0.01, 0.03]" }]);
      if (memMiB === 256) setMemMiB(2048);
      if (cores === 0.25) setCores(1);
    }
    if (next !== CUDA_IMAGE && script === cudaExample) setScript(templates[mode]);
    if (next !== CUDA_IMAGE && next !== original?.image) setCheckpoint("none");
  }

  function changeMode(next: RunMode) {
    if (script === templates[mode] || script === cudaExample) {
      setScript(image === CUDA_IMAGE && (next === "script" || next === "sweep") ? cudaExample : templates[next]);
    }
    setMode(next);
    if (next === "sweep" && image === CUDA_IMAGE && params.length === 1 && params[0]?.name === "n") {
      setParams([{ name: "learning_rate", values: "[0.003, 0.01, 0.03]" }]);
    }
    if (next === "training") {
      setImage(CUDA_IMAGE);
      setScript(templates.training);
      if (memMiB === 256) setMemMiB(2048);
      if (cores === 0.25) setCores(1);
      if (name === base.name) setName("PyTorch training");
    }
    setError(null);
    setFolder(null);
    setExclude(new Set());
    setEntry(next === "project" && dataset ? scripts.find(path => path === "main.py") ?? scripts[0] ?? "" : next === initialMode ? original?.project?.entry ?? "" : "");
  }

  function showFolder(next: PickedFolder) {
    if (!next.reviewed.length) throw new Error("No shareable files were found.");
    if (next.reviewed.length > 4096) throw new Error("Choose a folder with fewer files.");
    setFolder(next);
    setExclude(new Set());
    const python = next.reviewed.filter(file => file.path.endsWith(".py"));
    setEntry(python.find(file => file.path === "main.py")?.path ?? python[0]?.path ?? "");
  }

  function pickFolder(event: ChangeEvent<HTMLInputElement>) {
    const files = event.currentTarget.files;
    if (!files?.length) return;
    setError(null);
    try { showFolder(folderFiles(files, false)); }
    catch (e) { setError(String(e instanceof Error ? e.message : e)); }
    event.currentTarget.value = "";
  }

  async function dropFolder(event: DragEvent) {
    event.preventDefault();
    if (busy || reading) return;
    setError(null);
    setReading(true);
    try { showFolder(await droppedFiles(event.dataTransfer.items, event.dataTransfer.files, false)); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setReading(false); }
  }

  async function pickCsv(event: ChangeEvent<HTMLInputElement>) {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (!file) return;
    setError(null);
    setItems(null);
    setCsvName("");
    setReading(true);
    try {
      if (file.size > 128 * 1024) throw new Error("Choose a CSV of up to 128 KiB.");
      setItems(csvItems(await file.text()));
      setCsvName(file.name);
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setReading(false); }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      if (overLimit) throw new Error("Reduce the selected inputs to the displayed limits.");
      let plan: JobPlan | null = null;
      let count = parts;
      let project: JobSpec["project"] = !folder && dataset ? { snapshot: dataset.id, entry: null }
        : mode === initialMode && !folder ? original?.project ?? null : null;
      if (needsFolder) {
        const snapshot = folder ? null : dataset?.id ?? original?.project?.snapshot ?? null;
        if (!snapshot && !selected.length) throw new Error("Choose the project or batch folder first.");
        if (mode === "project" && !scripts.includes(entry)) throw new Error("Select an included Python entry script.");
        project = { snapshot, entry: mode === "project" ? entry : null };
      }
      if (mode === "batch") {
        const batch = source === "images"
          ? (folder || dataset ? paths.filter(path => path.startsWith(batchPrefix.trim())).map(path => ({ kind: "file", path }) as const) : initialItems?.filter(item => item.kind === "file"))
          : items?.filter(item => item.kind === "row");
        if (!batch?.length) throw new Error(source === "images" ? "Choose at least one file." : "Choose a CSV with data rows.");
        if (batch.length > MAX_ITEMS) throw new Error(`A batch supports up to ${MAX_ITEMS} items.`);
        plan = { kind: "batch", items: batch };
        count = batch.length;
      } else if (mode === "sweep") {
        ({ plan, count } = sweepPlan(params));
      }
      if (plan && new TextEncoder().encode(JSON.stringify(plan)).length > 128 * 1024) throw new Error("Reduce the batch or sweep settings to 128 KiB.");
      if (mode === "training" && dataset && entry) project = { snapshot: dataset.id, entry };
      const partitioned = !!plan || count > 1;
      const spec: JobSpec = {
        ...base, name: name.trim(), image, project, plan, collect_outputs: true,
        command: original?.project?.entry && mode !== "project" ? [] : base.command,
        resources: {
          ...base.resources, cpu_millicores: Math.round(cores * 1000), memory_bytes: Math.round(memMiB * 2 ** 20),
          gpu: usesCuda ? {
            ...base.resources.gpu,
            vram_bytes: Math.round(vramMiB * 2 ** 20),
            ...(image === CUDA_IMAGE ? cudaRequirements : {}),
          } : null,
        },
        checkpoint: { ...base.checkpoint, adapter: checkpoint, interval_seconds: checkpoint === "pytorch" ? base.checkpoint.interval_seconds ?? 60 : base.checkpoint.interval_seconds },
        placement: { ...base.placement, pin_device: pin || null },
        estimate: { ...base.estimate, class: usesCuda ? "pytorch-cuda" : base.estimate.class, reference_runtime_s: estimate === "" ? null : +estimate },
        mode: partitioned ? "DISTRIBUTED" : placement === "DISTRIBUTED" ? "AUTO" : placement,
        max_retries: retries, partitions: partitioned ? count : null, reduce: !plan && count > 1 && reduce,
        inline_files: mode === "project" || (mode === "training" && project?.entry) ? base.inline_files : { ...base.inline_files, "main.py": script },
      };
      if (!spec.name || new TextEncoder().encode(spec.name).length > 120) throw new Error("Enter a job name of up to 120 UTF-8 bytes.");
      if (mode === "training") {
        if (workers.length < 2 || workers.length > 8) throw new Error("Select 2–8 GPU computers.");
        if (unavailableWorkers.length) throw new Error("Check that all selected workers are ready.");
        const training = { spec, workers, rounds };
        const payload = JSON.stringify(training);
        if (request.current?.payload !== payload) request.current = { payload, id: crypto.randomUUID() };
        await api.startTraining(room.id, { ...training, id: request.current.id });
        request.current = null;
        onTrainingSubmitted();
        return;
      }
      const files = needsFolder && folder ? await encodeFiles(selected) : {};
      const payload = JSON.stringify({ spec, files });
      if (request.current?.payload !== payload) request.current = { payload, id: crypto.randomUUID() };
      let job: JobView;
      try { job = await api.submitWorkspace(room.id, spec, files, request.current.id); }
      catch (err) {
        if (err instanceof AgentError && err.status === 404 && !project && !plan) {
          job = await api.submitJob(room.id, { ...spec, collect_outputs: false });
        } else { throw err; }
      }
      request.current = null;
      onSubmitted(job.id);
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }

  // Placement-relevant fields only, for the dry-run estimate (files and plans are not needed to
  // decide where the job runs).
  const tasks = mode === "batch"
    ? (source === "csv" ? items?.filter(item => item.kind === "row").length ?? 0 : paths.filter(path => path.startsWith(batchPrefix.trim())).length)
    : mode === "sweep" ? (() => { try { return sweepPlan(params).count; } catch { return 0; } })()
    : parts;
  const fanOut = Math.min(tasks, 256);
  const estimateSpec: JobSpec | null = mode === "training" || !Number.isFinite(cores) || cores <= 0 || memMiB < 32 ? null : {
    ...base, name: name.trim() || "Estimate", image, project: null, plan: null, collect_outputs: false, objects: [],
    inline_files: { "main.py": "" },
    resources: {
      ...base.resources, cpu_millicores: Math.round(cores * 1000), memory_bytes: Math.round(memMiB * 2 ** 20),
      gpu: usesCuda ? { ...base.resources.gpu, vram_bytes: Math.round(vramMiB * 2 ** 20), ...(image === CUDA_IMAGE ? cudaRequirements : {}) } : null,
    },
    placement: { ...base.placement, pin_device: pin || null },
    estimate: { ...base.estimate, class: usesCuda ? "pytorch-cuda" : base.estimate.class, reference_runtime_s: estimate === "" ? null : +estimate },
    mode: fanOut >= 2 ? "DISTRIBUTED" : placement === "DISTRIBUTED" ? "AUTO" : placement,
    partitions: fanOut >= 2 ? fanOut : null, reduce: false, max_retries: retries,
  };

  return (
    <Card title={replay ? `Rerun ${replay.name}` : "Submit a job"} aside={replay && <Button variant="ghost" onClick={onCancel} disabled={busy}>Cancel rerun</Button>}>
      <form onSubmit={submit}>
        <fieldset disabled={busy || reading} className="min-w-0 space-y-3">
          <div className="flex flex-wrap gap-1" aria-label="Job type">
            {modes.map(item => <Button key={item.id} aria-pressed={mode === item.id} variant={mode === item.id ? "primary" : "ghost"} onClick={() => { if (mode !== item.id) changeMode(item.id); }}>{item.label}</Button>)}
          </div>
          <Field label="Job name"><input className={inputClass} value={name} onChange={e => setName(e.target.value)} maxLength={120} required /></Field>
          <Field label="Job environment">
            <select className={inputClass} value={image} disabled={mode === "training"} onChange={e => changeImage(e.target.value)}>
              <option value={defaultJob.image}>Python · CPU</option>
              <option value={CUDA_IMAGE}>PyTorch · NVIDIA GPU</option>
              {original && ![defaultJob.image, CUDA_IMAGE].includes(original.image) && <option value={original.image}>{original.image}</option>}
            </select>
          </Field>
          {usesCuda && <>
            <Field label="GPU memory per worker (MiB)" hint="Each worker needs its own GPU with enough shared memory.">
              <input className={inputClass} type="number" min={1} max={1048576} value={vramMiB} onChange={e => setVramMiB(+e.target.value)} required />
            </Field>
            <p className="text-xs text-ink-2">{preparedGpus.length > 0
              ? `PyTorch available on ${preparedGpus.map(device => device.name).join(", ")}`
              : compatibleGpus.length > 0
                ? "Waiting for the PyTorch environment. Check Engine on the GPU computers."
                : gpuCandidates.length > 0
                  ? "Use an NVIDIA Turing or newer GPU with a driver that supports CUDA 13.0."
                  : "Waiting for a computer with enough shared GPU memory."}</p>
          </>}
          {mode === "training" && <>
            <Field label="Training rounds" hint="Each round waits for all workers and saves one updated model.">
              <input className={inputClass} type="number" min={1} max={32} value={rounds} onChange={e => setRounds(+e.target.value)} required />
            </Field>
            <fieldset className="space-y-2 rounded-md border border-line p-3">
              <legend className="px-1 text-xs font-semibold">GPU workers</legend>
              {preparedGpus.map(device => <label key={device.id} className="flex gap-2 text-sm">
                <input type="checkbox" checked={workers.includes(device.id)} onChange={e => {
                  setWorkers(old => e.target.checked ? [...old, device.id] : old.filter(id => id !== device.id));
                }} />{device.name}
              </label>)}
              {unavailableWorkers.map(id => <label key={id} className="flex gap-2 text-sm text-ink-2">
                <input type="checkbox" checked onChange={() => setWorkers(old => old.filter(worker => worker !== id))} />
                {room.devices.find(device => device.id === id)?.name ?? "Previously selected computer"} (unavailable)
              </label>)}
              <p className="text-xs text-ink-2">Choose 2–8 computers. The first selected computer also combines each round's updates.</p>
            </fieldset>
            {dataset && scripts.length > 0 && <Field label="Training script">
              <select className={inputClass} value={entry} onChange={e => setEntry(e.target.value)}>
                <option value="">Use inline script</option>
                {scripts.map(path => <option key={path} value={path}>{path}</option>)}
              </select>
            </Field>}
          </>}
          {dataset && !folder && <Notice tone="info">
            {dataset.name} · {dataset.files.length} files available under <code>/nc/in/project</code>
          </Notice>}
          {mode === "batch" && <Field label="Batch input">
            <select className={inputClass} value={source} onChange={e => {
              setSource(e.target.value === "csv" ? "csv" : "images");
              setFolder(null);
              setExclude(new Set());
              setError(null);
            }}>
              <option value="images">Files in a folder</option><option value="csv">Rows in a CSV</option>
            </select>
          </Field>}
          {mode === "batch" && source === "csv" && <>
            <Field label="CSV file" hint="The first row names the fields. Each data row runs as one job.">
              <input className="block w-full py-1 text-sm" type="file" accept=".csv,text/csv" onChange={pickCsv} />
            </Field>
            {csvName && <p className="text-xs text-ink-2">{csvName} · {items?.length ?? 0} rows</p>}
          </>}
          {mode === "batch" && source === "images" && (dataset || folder) && <Field label="Batch path prefix" hint="Optional. Run only files under a prefix such as data/. All reviewed files remain available to the script.">
            <input className={inputClass} value={batchPrefix} onChange={e => setBatchPrefix(e.target.value)} placeholder="data/" />
          </Field>}
          {needsFolder && <div onDragOver={e => e.preventDefault()} onDrop={dropFolder} className="space-y-3 rounded-md border border-line p-3">
            <Field label={mode === "project" ? "Project folder" : "Batch folder"} hint="Choose or drop a folder. Review the files that will be shared with your group.">
              <input className="block w-full py-1 text-sm" type="file" multiple {...{ webkitdirectory: "" }} onChange={pickFolder} />
            </Field>
            {folder && <>
              <p className={cx("text-xs", overLimit ? "text-critical" : "text-ink-2")}>
                {selected.length} selected · {bytes(selectedBytes)} · limit 512 files and 8 MiB
                {folder.skipped > 0 && ` · ${folder.skipped} skipped`}
              </p>
              <div className="max-h-40 space-y-1 overflow-auto">
                {fileReview.map(({ path, file }, i) => <label key={`${path}/${i}`} className="flex gap-2 text-xs">
                  <input type="checkbox" checked={!exclude.has(path)} onChange={e => setExclude(old => {
                    const next = new Set(old);
                    if (e.target.checked) next.delete(path); else next.add(path);
                    return next;
                  })} />
                  <span className="min-w-0 flex-1 break-all">{path}</span><span className="shrink-0 text-ink-2">{bytes(file.size)}</span>
                </label>)}
              </div>
            </>}
            {!folder && original?.project?.snapshot && <div className="text-xs">
              <p className="text-ink-2">Saved project snapshot{saved.data ? ` · ${saved.data.project.length} files` : ""}</p>
              {saved.error && <Notice tone="error">{saved.error.message}</Notice>}
              {saved.data && <ul className="mt-2 max-h-32 space-y-1 overflow-auto">{saved.data.project.map(file => <li key={file.path} className="break-all">{file.path}</li>)}</ul>}
            </div>}
            {mode === "project" && <Field label="Python entry script" hint="Files are available to the script under /nc/in/project.">
              <select className={inputClass} value={entry} onChange={e => setEntry(e.target.value)} required>
                <option value="">Choose a .py file</option>
                {scripts.map(path => <option key={path} value={path}>{path}</option>)}
              </select>
            </Field>}
          </div>}
          {mode === "sweep" && <div className="space-y-2">
            <p className="text-xs text-ink-2">Ncompute runs one trial for every combination. The script reads the current values from NC_PARAMETERS.</p>
            {params.map((line, i) => <div key={i} className="grid grid-cols-[1fr_1.5fr_auto] items-end gap-2">
              <Field label="Parameter"><input className={inputClass} value={line.name} onChange={e => setParams(p => p.map((x, j) => j === i ? { ...x, name: e.target.value } : x))} required /></Field>
              <Field label="Values (JSON list)"><input className={inputClass} value={line.values} onChange={e => setParams(p => p.map((x, j) => j === i ? { ...x, values: e.target.value } : x))} required /></Field>
              <Button variant="ghost" onClick={() => setParams(p => p.filter((_, j) => j !== i))} disabled={params.length <= 1}>Remove</Button>
            </div>)}
            <Button variant="ghost" onClick={() => setParams(p => [...p, { name: "", values: "[1, 2]" }])} disabled={params.length >= 16}>Add parameter</Button>
          </div>}
          {mode !== "project" && !(mode === "training" && dataset && entry) && <Field label="main.py" hint={mode === "batch" ? "NC_BATCH_ITEM contains the input for this run. Files are in /nc/in/project." : mode === "training" ? "Use ncompute.training.run_round to combine updates and save the shared model." : "Write files under /nc/out to keep them with this run."}>
            <textarea className={`${inputClass} h-36 py-1.5 font-mono text-xs leading-relaxed`} value={script} onChange={e => setScript(e.target.value)} spellCheck={false} required />
          </Field>}
          <details className="rounded-md border border-line p-3 text-[13px]">
            <summary className="cursor-pointer font-medium">Run settings</summary>
            <div className="mt-3 grid grid-cols-2 gap-3">
              <Field label="CPU cores"><input type="number" min={0.001} step="any" className={inputClass} value={cores} onChange={e => setCores(+e.target.value)} required /></Field>
              <Field label="Memory (MiB)"><input type="number" min={32} step="any" className={inputClass} value={memMiB} onChange={e => setMemMiB(+e.target.value)} required /></Field>
              <Field label="Expected runtime (s)"><input type="number" min={1} className={inputClass} value={estimate} onChange={e => setEstimate(e.target.value)} /></Field>
              <Field label="Retries"><input type="number" min={0} max={10} className={inputClass} value={retries} onChange={e => setRetries(+e.target.value)} required /></Field>
              {usesCuda && mode !== "training" && <Field label="Checkpoint adapter" hint="Use PyTorch if your script saves and restores training state with the Ncompute SDK.">
                <select className={inputClass} value={checkpoint} onChange={e => setCheckpoint(e.target.value as JobSpec["checkpoint"]["adapter"])}>
                  <option value="none">None</option>
                  <option value="pytorch">PyTorch · every 60 seconds</option>
                  {original && !["none", "pytorch"].includes(original.checkpoint.adapter) && <option value={original.checkpoint.adapter}>{original.checkpoint.adapter}</option>}
                </select>
              </Field>}
              {mode !== "batch" && mode !== "sweep" && mode !== "training" && <>
                <Field label="Placement"><select className={inputClass} value={placement === "DISTRIBUTED" ? "AUTO" : placement} onChange={e => setPlacement(e.target.value as ExecutionMode)}>
                  <option value="AUTO">Automatic</option><option value="LOCAL">This computer only</option><option value="REMOTE">Another computer only</option>
                </select></Field>
                <Field label="Partitions"><input type="number" min={1} max={256} className={inputClass} value={parts} onChange={e => setParts(+e.target.value)} required /></Field>
                <label className="flex items-center gap-2"><input type="checkbox" checked={reduce && parts > 1} onChange={e => setReduce(e.target.checked)} disabled={parts < 2} /> Reduce stage</label>
              </>}
              {mode !== "training" && <Field label="Pin to computer"><select className={inputClass} value={pin} onChange={e => setPin(e.target.value)}>
                <option value="">Any eligible computer</option>
                {room.devices.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
              </select></Field>}
            </div>
          </details>
          {error && <Notice tone="error">{error}</Notice>}
          <EstimatePanel roomId={room.id} spec={estimateSpec} tasks={fanOut} />
          <Button type="submit" variant="primary" disabled={busy || reading || overLimit || (mode === "training" && workers.length < 2)}>{busy ? "Submitting…" : reading ? "Reading files…" : mode === "training" ? "Start training" : replay ? "Submit rerun" : "Submit job"}</Button>
        </fieldset>
      </form>
    </Card>
  );
}
