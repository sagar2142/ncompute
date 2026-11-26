import { useRef, useState, type ChangeEvent, type DragEvent, type FormEvent } from "react";
import { Button, Card, cx, Field, inputClass, Notice } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { bytes } from "../lib/format";
import { csvItems, droppedFiles, encodeFiles, folderFiles, MAX_FILES, MAX_FILE_BYTES, MAX_ITEMS, sweepPlan } from "../lib/jobWorkspace";
import type { DraftFile, ParameterDraft } from "../lib/jobWorkspace";
import { usePoll } from "../lib/store";
import type { BatchItem, Dataset, ExecutionMode, JobPlan, JobSpec, JobView, RoomView } from "../lib/types";

type RunMode = "script" | "project" | "batch" | "sweep";
const modes: { id: RunMode; label: string }[] = [
  { id: "script", label: "Python script" }, { id: "project", label: "Project folder" },
  { id: "batch", label: "Batch job" }, { id: "sweep", label: "Experiment sweep" },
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
    ncompute.result({"file": item["path"], "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
else:
    ncompute.result({"row": item["values"]})
`,
  sweep: `import json, os
import ncompute

params = json.loads(os.environ["NC_PARAMETERS"])
n = params["n"]
ncompute.result({"sum": sum(range(n))})
`,
};

const datasetExample = `from pathlib import Path
import ncompute

files = [path for path in Path("/nc/in/project").rglob("*") if path.is_file()]
ncompute.result({"files": len(files), "bytes": sum(path.stat().st_size for path in files)})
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

export function JobComposer({ room, replay, dataset, onCancel, onSubmitted }: {
  room: RoomView; replay: JobView | null; dataset?: Dataset | null; onCancel: () => void; onSubmitted: (id: string) => void;
}) {
  const original = replay?.spec;
  const base = original ?? defaultJob;
  const initialMode: RunMode = original?.plan?.kind ?? (original?.project?.entry ? "project" : "script");
  const [mode, setMode] = useState<RunMode>(initialMode);
  const [name, setName] = useState(dataset ? "Inspect dataset" : base.name);
  const [script, setScript] = useState(original?.inline_files["main.py"] ?? (dataset ? datasetExample : templates[initialMode]));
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
  const paths = folder ? selected.map(file => file.path) : saved.data?.project.map(file => file.path) ?? [];
  const scripts = paths.filter(path => path.endsWith(".py"));
  const overLimit = selected.length > MAX_FILES || selectedBytes > MAX_FILE_BYTES
    || (mode === "batch" && source === "images" && selected.length > MAX_ITEMS);
  const fileReview = folder?.reviewed ?? [];

  function changeMode(next: RunMode) {
    if (script === templates[mode]) setScript(templates[next]);
    setMode(next);
    setError(null);
    setFolder(null);
    setExclude(new Set());
    setEntry(next === initialMode ? original?.project?.entry ?? "" : "");
  }

  function showFolder(next: PickedFolder) {
    if (!next.reviewed.length) throw new Error(mode === "batch" ? "Choose a folder with images." : "No shareable files were found.");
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
    try { showFolder(folderFiles(files, mode === "batch")); }
    catch (e) { setError(String(e instanceof Error ? e.message : e)); }
    event.currentTarget.value = "";
  }

  async function dropFolder(event: DragEvent) {
    event.preventDefault();
    if (busy || reading) return;
    setError(null);
    setReading(true);
    try { showFolder(await droppedFiles(event.dataTransfer.items, event.dataTransfer.files, mode === "batch")); }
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
      let project: JobSpec["project"] = mode === initialMode && !folder
        ? original?.project ?? (dataset ? { snapshot: dataset.id, entry: null } : null) : null;
      if (needsFolder) {
        const snapshot = folder ? null : original?.project?.snapshot ?? null;
        if (!snapshot && !selected.length) throw new Error("Choose the project or images folder first.");
        if (mode === "project" && !scripts.includes(entry)) throw new Error("Select an included Python entry script.");
        project = { snapshot, entry: mode === "project" ? entry : null };
      }
      if (mode === "batch") {
        const batch = source === "images"
          ? (folder ? selected.map(({ path }) => ({ kind: "file", path }) as const) : initialItems?.filter(item => item.kind === "file"))
          : items?.filter(item => item.kind === "row");
        if (!batch?.length) throw new Error(source === "images" ? "Choose at least one image." : "Choose a CSV with data rows.");
        plan = { kind: "batch", items: batch };
        count = batch.length;
      } else if (mode === "sweep") {
        ({ plan, count } = sweepPlan(params));
      }
      if (plan && new TextEncoder().encode(JSON.stringify(plan)).length > 128 * 1024) throw new Error("Reduce the batch or sweep settings to 128 KiB.");
      const partitioned = !!plan || count > 1;
      const spec: JobSpec = {
        ...base, name: name.trim(), project, plan, collect_outputs: true,
        command: original?.project?.entry && mode !== "project" ? [] : base.command,
        resources: { ...base.resources, cpu_millicores: Math.round(cores * 1000), memory_bytes: Math.round(memMiB * 2 ** 20) },
        placement: { ...base.placement, pin_device: pin || null },
        estimate: { ...base.estimate, reference_runtime_s: estimate === "" ? null : +estimate },
        mode: partitioned ? "DISTRIBUTED" : placement === "DISTRIBUTED" ? "AUTO" : placement,
        max_retries: retries, partitions: partitioned ? count : null, reduce: !plan && count > 1 && reduce,
        inline_files: mode === "project" ? base.inline_files : { ...base.inline_files, "main.py": script },
      };
      if (!spec.name || new TextEncoder().encode(spec.name).length > 120) throw new Error("Enter a job name of up to 120 UTF-8 bytes.");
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

  return (
    <Card title={replay ? `Rerun ${replay.name}` : "Submit a job"} aside={replay && <Button variant="ghost" onClick={onCancel} disabled={busy}>Cancel rerun</Button>}>
      <form onSubmit={submit}>
        <fieldset disabled={busy || reading} className="min-w-0 space-y-3">
          <div className="flex flex-wrap gap-1" aria-label="Job type">
            {modes.map(item => <Button key={item.id} aria-pressed={mode === item.id} variant={mode === item.id ? "primary" : "ghost"} onClick={() => { if (mode !== item.id) changeMode(item.id); }}>{item.label}</Button>)}
          </div>
          <Field label="Job name"><input className={inputClass} value={name} onChange={e => setName(e.target.value)} maxLength={120} required /></Field>
          {dataset && mode === "script" && <Notice tone="info">
            {dataset.name} · {dataset.files.length} files available under <code>/nc/in/project</code>
          </Notice>}
          {mode === "batch" && <Field label="Batch input">
            <select className={inputClass} value={source} onChange={e => {
              setSource(e.target.value === "csv" ? "csv" : "images");
              setFolder(null);
              setExclude(new Set());
              setError(null);
            }}>
              <option value="images">Images in a folder</option><option value="csv">Rows in a CSV</option>
            </select>
          </Field>}
          {mode === "batch" && source === "csv" && <>
            <Field label="CSV file" hint="The first row names the fields. Each data row runs as one job.">
              <input className="block w-full py-1 text-sm" type="file" accept=".csv,text/csv" onChange={pickCsv} />
            </Field>
            {csvName && <p className="text-xs text-ink-2">{csvName} · {items?.length ?? 0} rows</p>}
          </>}
          {needsFolder && <div onDragOver={e => e.preventDefault()} onDrop={dropFolder} className="space-y-3 rounded-md border border-line p-3">
            <Field label={mode === "project" ? "Project folder" : "Images folder"} hint="Choose or drop a folder. Review the files that will be shared with your group.">
              <input className="block w-full py-1 text-sm" type="file" multiple {...{ webkitdirectory: "" }} onChange={pickFolder} />
            </Field>
            {folder && <>
              <p className={cx("text-xs", overLimit ? "text-critical" : "text-ink-2")}>
                {selected.length} selected · {bytes(selectedBytes)} · limit {mode === "batch" ? "256" : "512"} files and 8 MiB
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
          {mode !== "project" && <Field label="main.py" hint={mode === "batch" ? "NC_BATCH_ITEM contains the input for this run. Images are in /nc/in/project." : "Write files under /nc/out to keep them with this run."}>
            <textarea className={`${inputClass} h-36 py-1.5 font-mono text-xs leading-relaxed`} value={script} onChange={e => setScript(e.target.value)} spellCheck={false} required />
          </Field>}
          <details className="rounded-md border border-line p-3 text-[13px]">
            <summary className="cursor-pointer font-medium">Run settings</summary>
            <div className="mt-3 grid grid-cols-2 gap-3">
              <Field label="CPU cores"><input type="number" min={0.001} step="any" className={inputClass} value={cores} onChange={e => setCores(+e.target.value)} required /></Field>
              <Field label="Memory (MiB)"><input type="number" min={32} step="any" className={inputClass} value={memMiB} onChange={e => setMemMiB(+e.target.value)} required /></Field>
              <Field label="Expected runtime (s)"><input type="number" min={1} className={inputClass} value={estimate} onChange={e => setEstimate(e.target.value)} /></Field>
              <Field label="Retries"><input type="number" min={0} max={10} className={inputClass} value={retries} onChange={e => setRetries(+e.target.value)} required /></Field>
              {mode !== "batch" && mode !== "sweep" && <>
                <Field label="Placement"><select className={inputClass} value={placement === "DISTRIBUTED" ? "AUTO" : placement} onChange={e => setPlacement(e.target.value as ExecutionMode)}>
                  <option value="AUTO">Automatic</option><option value="LOCAL">This computer only</option><option value="REMOTE">Another computer only</option>
                </select></Field>
                <Field label="Partitions"><input type="number" min={1} max={256} className={inputClass} value={parts} onChange={e => setParts(+e.target.value)} required /></Field>
                <label className="flex items-center gap-2"><input type="checkbox" checked={reduce && parts > 1} onChange={e => setReduce(e.target.checked)} disabled={parts < 2} /> Reduce stage</label>
              </>}
              <Field label="Pin to computer"><select className={inputClass} value={pin} onChange={e => setPin(e.target.value)}>
                <option value="">Any eligible computer</option>
                {room.devices.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
              </select></Field>
            </div>
          </details>
          {error && <Notice tone="error">{error}</Notice>}
          <Button type="submit" variant="primary" disabled={busy || reading || overLimit}>{busy ? "Submitting…" : reading ? "Reading files…" : replay ? "Submit rerun" : "Submit job"}</Button>
        </fieldset>
      </form>
    </Card>
  );
}
