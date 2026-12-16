import { useRef, useState, type ChangeEvent, type DragEvent, type FormEvent, type ReactNode } from "react";
import { CodeEditor } from "../components/CodeEditor";
import { EstimatePanel } from "../components/EstimatePanel";
import { FilePick } from "../components/FilePick";
import { Icon } from "../components/icons";
import { Button, Card, cx, Field, inputClass, Notice } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { bytes } from "../lib/format";
import {
  commandFor, CUDA_IMAGE, cudaScript, datasetStarter, defaultEntry, entryScripts, isStarter, kind as kindOf, KINDS, PYTHON_IMAGE,
  runtime as runtimeById, runtimeOf, RUNTIMES, starter, sweepStart, type JobKind, type RuntimeId,
} from "../lib/jobRuntimes";
import { csvItems, droppedFiles, encodeFiles, folderFiles, MAX_FILES, MAX_FILE_BYTES, MAX_ITEMS, sweepPlan } from "../lib/jobWorkspace";
import type { DraftFile, ParameterDraft } from "../lib/jobWorkspace";
import { MANIFEST, namesFromPackages, packageNames, packageProblem, packagesFromNames } from "../lib/packages";
import { useAgent, usePoll } from "../lib/store";
import type { BatchItem, Dataset, EarlyStop, GpuCapacity, JobHistoryItem, JobPlan, JobSpec, JobView, Packages, Priority, RoomView, ServiceShare } from "../lib/types";

const cudaDriverMajor = 13;
const PRIORITY_HINT: Record<Priority, string> = {
  low: "Gives way to other work. If it saves checkpoints, it pauses while others need the computers and resumes later.",
  normal: "When computers are busy, members' waiting jobs take turns.",
  high: "Goes ahead of other waiting work and may pause low-priority jobs that save checkpoints.",
};
const cudaRequirements = { min_compute_capability: { major: 7, minor: 5 }, min_cuda_driver: `${cudaDriverMajor}.0` };

export const defaultJob: JobSpec = {
  name: "sha256-batch", image: PYTHON_IMAGE, command: [], env: {},
  resources: { cpu_millicores: 250, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
  checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
  inputs: [], mode: "AUTO", placement: { prefer_device: null, avoid_devices: [], pin_device: null },
  estimate: { class: "cpu-batch", reference_runtime_s: 60, work_units: null, long_running: false },
  max_retries: 2, network: false, partitions: null, reduce: false, inline_files: {},
};

const KIND_ICON: Record<JobKind, (size: number) => ReactNode> = {
  script: (s) => <Icon.Code size={s} />,
  project: (s) => <Icon.Folder size={s} />,
  batch: (s) => <Icon.Layers size={s} />,
  sweep: (s) => <Icon.Grid size={s} />,
  training: (s) => <Icon.Network size={s} />,
};

export const RUNTIME_ICON: Record<RuntimeId, (size: number) => ReactNode> = {
  python: (s) => <Icon.Code size={s} />,
  node: (s) => <Icon.Braces size={s} />,
  bash: (s) => <Icon.Terminal size={s} />,
  pytorch: (s) => <Icon.Chip size={s} />,
  cuda: (s) => <Icon.Gpu size={s} />,
};

type PickedFolder = { reviewed: DraftFile[]; skipped: number };

/** Most jobs one job may start after (as the group host allows). */
const MAX_AFTER = 32;

/** Pipelines: the jobs of the group this one waits for, chosen from the recent ones that can
 *  still succeed. */
function RunAfter({ after, onChange, recent }: {
  after: { id: string; name: string }[]; onChange: (next: { id: string; name: string }[]) => void; recent: JobHistoryItem[];
}) {
  const choices = recent.filter(job => job.state !== "FAILED" && job.state !== "CANCELLED" && !after.some(a => a.id === job.id));
  const label = (job: JobHistoryItem) => `${job.name} · ${job.state === "SUCCEEDED" ? "finished" : job.state.toLowerCase()}`;
  return (
    <Field label="Run after" hint={after.length
      ? "Starts once these jobs succeed, with their results in /nc/in/after/<job ID>.json. If one fails, this job does not run."
      : "Start now, or wait for jobs of the group to succeed first."}>
      <div className="flex flex-col gap-1.5">
        {after.map(job => (
          <div key={job.id} className="flex items-center justify-between gap-2 rounded-[6px] bg-surface-2 px-2.5 py-1.5 text-xs">
            <span className="truncate text-ink">{job.name}</span>
            <button type="button" className="shrink-0 text-ink-3 hover:text-ink" aria-label={`Do not wait for ${job.name}`}
              onClick={() => onChange(after.filter(a => a.id !== job.id))}>Remove</button>
          </div>
        ))}
        {after.length < MAX_AFTER && <select className={inputClass} value="" aria-label="Add a job to run after"
          onChange={e => { const job = recent.find(j => j.id === e.target.value); if (job) onChange([...after, { id: job.id, name: job.name }]); }}>
          <option value="">{after.length ? "Add another job…" : "No · start now"}</option>
          {choices.map(job => <option key={job.id} value={job.id}>{label(job)}</option>)}
        </select>}
      </div>
    </Field>
  );
}

/** Service jobs: the script keeps running and serves a port the app can open (or empty: a job). */
function ServesPort({ port, share, onPort, onShare, disabled }: {
  port: string; share: ServiceShare; onPort: (v: string) => void; onShare: (v: ServiceShare) => void; disabled: boolean;
}) {
  return (
    <Field label="Serves a port" hint={disabled ? "Batches, sweeps and split jobs cannot serve a port."
      : port ? "Keeps running until you stop it; open it from the job's page. Listen on 127.0.0.1 at this port."
      : "Optional: a web app or API the script serves, opened from this computer."}>
      <div className="flex gap-2">
        <div className="w-20 shrink-0"><input className={inputClass} inputMode="numeric" placeholder="8080" value={port} disabled={disabled}
          aria-label="Port the script listens on" onChange={e => onPort(e.target.value.replace(/[^0-9]/g, "").slice(0, 5))} /></div>
        <div className="min-w-0 flex-1"><select className={inputClass} value={share} disabled={disabled || !port} aria-label="Who may open it" onChange={e => onShare(e.target.value as ServiceShare)}>
          <option value="me">Only my computers</option>
          <option value="group">Everyone in the group</option>
        </select></div>
      </div>
    </Field>
  );
}

/** The job editor: what to run (kind, code, inputs) on the left, how and where on the right. */
/** A rerun of only the items or trials of a batch or sweep that did not succeed. */
export type RerunSubset = { count: number; total: number; noun: "item" | "trial" };

export function JobComposer({ room, replay, subset, dataset, initialKind, initialRuntime, onCancel, onSubmitted, onTrainingSubmitted }: {
  room: RoomView; replay: JobView | null; subset?: RerunSubset | null; dataset?: Dataset | null; initialKind?: JobKind; initialRuntime?: RuntimeId;
  onCancel: () => void; onSubmitted: (id: string) => void; onTrainingSubmitted: () => void;
}) {
  const original = replay?.spec;
  const base = original ?? defaultJob;
  const originalRuntime = original ? runtimeOf(original) : null;
  const firstMode: JobKind = original ? (original.plan?.kind ?? (original.project?.entry ? "project" : "script")) : initialKind ?? "script";
  const firstRuntime: RuntimeId = originalRuntime ?? (firstMode === "training" ? "cuda" : initialRuntime && kindOf(firstMode).runtimes.includes(initialRuntime) ? initialRuntime : "python");
  const exampleFor = (k: JobKind, r: RuntimeId) => (dataset && k !== "training" ? datasetStarter(r) : starter(k, r));
  const [mode, setMode] = useState<JobKind>(firstMode);
  const [rt, setRt] = useState<RuntimeId>(firstRuntime);
  const [name, setName] = useState(original ? base.name : dataset ? "Inspect dataset" : defaultName(firstMode, firstRuntime));
  const [script, setScript] = useState(original?.inline_files[runtimeById(firstRuntime).file] ?? exampleFor(firstMode, firstRuntime));
  const [vramMiB, setVramMiB] = useState((base.resources.gpu?.vram_bytes ?? 1024 * 2 ** 20) / 2 ** 20);
  const [checkpoint, setCheckpoint] = useState(original ? base.checkpoint.adapter : firstRuntime === "cuda" && firstMode !== "training" ? "pytorch" : "none");
  const [workers, setWorkers] = useState<string[]>([]);
  const [rounds, setRounds] = useState(8);
  const [cores, setCores] = useState(original ? base.resources.cpu_millicores / 1000 : firstRuntime === "cuda" || firstRuntime === "pytorch" ? 1 : 0.25);
  const [memMiB, setMemMiB] = useState(original ? base.resources.memory_bytes / 2 ** 20 : firstRuntime === "cuda" ? 2048 : firstRuntime === "pytorch" ? 1024 : 256);
  const me = useAgent().status?.device_id ?? null;
  const members = room.devices.filter(device => !device.revoked);
  // The computers this job may run on: a rerun keeps its earlier choice, including the older
  // "pinned", "this computer only" and "another computer only" settings.
  const [only, setOnly] = useState<string[]>(() => {
    const p = base.placement;
    if (p.only_devices?.length) return p.only_devices;
    if (p.pin_device) return [p.pin_device];
    if (base.mode === "LOCAL" && me) return [me];
    if (base.mode === "REMOTE" && me) return members.filter(device => device.id !== me).map(device => device.id);
    return [];
  });
  const [choose, setChoose] = useState(only.length > 0);
  const chosen = choose ? only.filter(id => members.some(device => device.id === id)) : [];
  const [estimate, setEstimate] = useState(base.estimate.reference_runtime_s?.toString() ?? "");
  const [retries, setRetries] = useState(base.max_retries);
  const manager = room.my_role === "owner" || room.my_role === "admin";
  const [priority, setPriority] = useState<Priority>(base.priority === "high" && !manager ? "normal" : base.priority ?? "normal");
  // Pipelines: jobs this one starts after. A rerun keeps the ones that can still succeed.
  const [after, setAfter] = useState<{ id: string; name: string }[]>(() =>
    (replay?.after_steps ?? []).filter(st => st.state !== "FAILED" && st.state !== "CANCELLED").map(st => ({ id: st.id, name: st.name })));
  const recent = usePoll(() => api.jobHistory(room.id), 0, [room.id]);
  // Service: the port the script serves until stopped.
  const [servePort, setServePort] = useState(base.service ? String(base.service.port) : "");
  const [serveShare, setServeShare] = useState<ServiceShare>(base.service?.share ?? "me");
  // Sweeps: stop trials that fall behind on a metric (median stopping rule).
  const [stopEarly, setStopEarly] = useState<EarlyStop | null>(base.plan?.kind === "sweep" ? base.plan.stop_early ?? null : null);
  // Packages: typed names, or the folder's requirements.txt / package.json. A rerun keeps its
  // own packages (with any lock file) until they are edited.
  const [pkgText, setPkgText] = useState(() => namesFromPackages(base.packages));
  const [pkgTouched, setPkgTouched] = useState(false);
  const [useFolderPkgs, setUseFolderPkgs] = useState(true);
  const [parts, setParts] = useState(base.plan ? 1 : (base.max_partitions ?? base.partitions ?? 1));
  // Automatic split: `parts` is then the most partitions the group host may choose.
  const [autoSplit, setAutoSplit] = useState(!base.plan && base.max_partitions != null);
  const [reduce, setReduce] = useState(base.reduce ?? false);
  const initialItems = original?.plan?.kind === "batch" ? original.plan.items : null;
  const [source, setSource] = useState<"images" | "csv">(initialItems?.[0]?.kind === "row" ? "csv" : "images");
  const [items, setItems] = useState<BatchItem[] | null>(initialItems);
  const [csvName, setCsvName] = useState(initialItems?.[0]?.kind === "row" ? "Saved CSV rows" : "");
  const [batchPrefix, setBatchPrefix] = useState("");
  const initialParams: ParameterDraft[] = original?.plan?.kind === "sweep"
    ? Object.entries(original.plan.parameters).map(([name, values]) => ({ name, values: JSON.stringify(values) }))
    : [sweepStart(firstRuntime)];
  const [params, setParams] = useState<ParameterDraft[]>(initialParams);
  // A rerun of some trials keeps to them until a value changes.
  const originalTrials = original?.plan?.kind === "sweep" ? original.plan.trials ?? null : null;
  const trialsSubset = originalTrials && JSON.stringify(params) === JSON.stringify(initialParams) ? originalTrials : null;
  const [folder, setFolder] = useState<PickedFolder | null>(null);
  const [exclude, setExclude] = useState<Set<string>>(new Set());
  const [entry, setEntry] = useState(original?.project?.entry ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reading, setReading] = useState(false);
  const request = useRef<{ payload: string; id: string } | null>(null);
  const saved = usePoll(() => replay && original?.project?.snapshot ? api.workspaceFiles(replay.id) : Promise.resolve(null), 0);

  const r = runtimeById(rt);
  const image = original && rt === originalRuntime ? original.image : r.image;
  const usesCuda = rt === "cuda";
  const needsFolder = mode === "project" || (mode === "batch" && source === "images");
  const selected = folder?.reviewed.filter(file => !exclude.has(file.path)) ?? [];
  const selectedBytes = selected.reduce((sum, { file }) => sum + file.size, 0);
  const paths = folder ? selected.map(file => file.path) : dataset?.files.map(file => file.path) ?? saved.data?.project.map(file => file.path) ?? [];
  const scripts = entryScripts(paths, rt);
  const overLimit = selected.length > MAX_FILES || selectedBytes > MAX_FILE_BYTES;
  const fileReview = folder?.reviewed ?? [];
  const sharesEnoughVram = (gpu: GpuCapacity) =>
    gpu.shared && Math.min(gpu.vram_bytes.contributed, gpu.vram_bytes.available + gpu.vram_bytes.utilized) - gpu.vram_bytes.reserved >= vramMiB * 2 ** 20;
  const online = room.devices.filter(device => !device.revoked && device.online);
  const gpuCandidates = online.filter(device => device.capacity?.gpus.some(sharesEnoughVram));
  const compatibleGpus = image === CUDA_IMAGE ? gpuCandidates.filter(device => device.capacity?.gpus.some(gpu => {
    const cc = gpu.compute_capability;
    const minimum = cudaRequirements.min_compute_capability;
    return sharesEnoughVram(gpu)
      && !!cc && (cc.major > minimum.major || (cc.major === minimum.major && cc.minor >= minimum.minor))
      && Number(gpu.cuda_driver_version?.split(".")[0]) >= cudaDriverMajor;
  })) : gpuCandidates;
  const preparedGpus = compatibleGpus.filter(device => device.summary?.cached_images?.includes(image));
  const unavailableWorkers = workers.filter(id => !preparedGpus.some(device => device.id === id));
  const showEditor = mode !== "project" && !(mode === "training" && dataset && entry);
  const readyOn = (img: string) => online.filter(device => device.summary?.cached_images?.includes(img)).length;
  const pkgKind = rt === "node" ? "node" : "python";
  const folderManifest = mode === "project" ? selected.find(file => file.path === MANIFEST[pkgKind]) : undefined;

  async function packagesSetting(): Promise<Packages | null> {
    if (mode === "training") return null;
    if (folderManifest && useFolderPkgs) {
      const manifest = (await folderManifest.file.text()).replace(/\r\n/g, "\n");
      if (pkgKind === "node") {
        let deps: unknown;
        try { deps = (JSON.parse(manifest) as { dependencies?: unknown }).dependencies; }
        catch { throw new Error("The folder's package.json is not valid JSON."); }
        if (!deps || typeof deps !== "object" || !Object.keys(deps).length) return null;
        const lock = selected.find(file => file.path === "package-lock.json");
        return { kind: pkgKind, manifest, ...(lock ? { lock: (await lock.file.text()).replace(/\r\n/g, "\n") } : {}) };
      }
      return { kind: pkgKind, manifest };
    }
    if (!pkgTouched && original?.packages?.kind === pkgKind) return original.packages;
    const names = packageNames(pkgText);
    const problem = packageProblem(pkgKind, names);
    if (problem) throw new Error(problem);
    return packagesFromNames(pkgKind, names);
  }

  /** Resources, checkpoints and sweep parameters that suit a runtime, when the user kept the defaults. */
  function fitRuntime(next: RuntimeId, k: JobKind) {
    if (next === "cuda") {
      if (k === "script" || k === "sweep") setCheckpoint("pytorch");
      if (memMiB < 2048) setMemMiB(2048);
      if (cores < 1) setCores(1);
    } else {
      if (!(original && next === originalRuntime)) setCheckpoint("none");
      if (next === "pytorch" && memMiB < 1024) setMemMiB(1024);
      if (next === "pytorch" && cores < 1) setCores(1);
    }
    if (k === "sweep" && params.length === 1) {
      const first = sweepStart(next);
      if (params[0]?.name !== first.name && ["n", "learning_rate"].includes(params[0]?.name ?? "")) setParams([first]);
    }
  }

  function changeRuntime(next: RuntimeId) {
    if (next === rt) return;
    if (isStarter(script) || !script.trim()) setScript(exampleFor(mode, next));
    fitRuntime(next, mode);
    if (mode === "project" && !runtimeById(next).entries.some(ext => entry.endsWith(ext))) setEntry(defaultEntry(paths, next));
    if (name === defaultName(mode, rt)) setName(defaultName(mode, next));
    // Python and Node.js packages come from different registries.
    if ((next === "node") !== (rt === "node")) { setPkgText(""); setPkgTouched(true); }
    setRt(next);
  }

  function changeMode(next: JobKind) {
    if (next === mode) return;
    const nextRt = kindOf(next).runtimes.includes(rt) ? rt : kindOf(next).runtimes[0]!;
    if (isStarter(script) || !script.trim() || script === cudaScript) setScript(exampleFor(next, nextRt));
    fitRuntime(nextRt, next);
    if (next === "training" && memMiB < 2048) setMemMiB(2048);
    if (name === defaultName(mode, rt)) setName(defaultName(next, nextRt));
    if ((nextRt === "node") !== (rt === "node")) { setPkgText(""); setPkgTouched(true); }
    setMode(next);
    setRt(nextRt);
    setError(null);
    setFolder(null);
    setExclude(new Set());
    setEntry(next === "project" && dataset ? defaultEntry(paths, nextRt) : next === firstMode ? original?.project?.entry ?? "" : "");
  }

  function showFolder(next: PickedFolder) {
    if (!next.reviewed.length) throw new Error("No shareable files were found.");
    if (next.reviewed.length > 4096) throw new Error("Choose a folder with fewer files.");
    setFolder(next);
    setExclude(new Set());
    setEntry(defaultEntry(next.reviewed.map(file => file.path), rt));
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

  /** Where the job may run. One chosen computer is also pinned, and the others avoided, so a
   *  group host older than this app (which ignores `only_devices`) keeps to the choice too. */
  const placementHints = (): JobSpec["placement"] => ({
    ...base.placement,
    only_devices: mode === "training" ? [] : chosen,
    pin_device: mode !== "training" && chosen.length === 1 ? chosen[0]! : null,
    avoid_devices: mode !== "training" && chosen.length ? members.filter(device => !chosen.includes(device.id)).map(device => device.id) : [],
  });

  const gpuResources = () => usesCuda ? {
    ...base.resources.gpu,
    vram_bytes: Math.round(vramMiB * 2 ** 20),
    ...(image === CUDA_IMAGE ? cudaRequirements : {}),
  } : null;
  const estimateClass = usesCuda ? "pytorch-cuda" : rt === "pytorch" ? "pytorch-cpu" : original && rt === originalRuntime ? base.estimate.class : "cpu-batch";
  // A rerun keeps its own command (extra arguments) unless its runtime changed.
  const command = mode === "project" ? [] : original && rt === originalRuntime && rt !== "bash" && !original.project?.entry ? base.command : commandFor(rt);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      if (overLimit) throw new Error("Reduce the selected inputs to the displayed limits.");
      if (choose && !chosen.length && mode !== "training") throw new Error("Choose at least one computer, or let any computer run the job.");
      const auto = mode === "script" && autoSplit;
      if (auto && estimate === "") throw new Error("Enter the expected time on one computer: an automatic split is chosen from it.");
      if (auto && (parts < 2 || parts > 256)) throw new Error("Allow from 2 to 256 partitions.");
      let plan: JobPlan | null = null;
      let count = parts;
      let project: JobSpec["project"] = !folder && dataset ? { snapshot: dataset.id, entry: null }
        : mode === firstMode && !folder ? original?.project ?? null : null;
      if (needsFolder) {
        const snapshot = folder ? null : dataset?.id ?? original?.project?.snapshot ?? null;
        if (!snapshot && !selected.length) throw new Error("Choose the project or batch folder first.");
        if (mode === "project" && !scripts.includes(entry)) throw new Error(`Select an included ${r.language} entry script.`);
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
        if (trialsSubset && plan.kind === "sweep") {
          plan = { ...plan, trials: trialsSubset };
          count = trialsSubset.length;
        }
        if (stopEarly && plan.kind === "sweep") {
          if (!/^[A-Za-z0-9][A-Za-z0-9_./-]{0,63}$/.test(stopEarly.metric)) throw new Error("Name the metric to compare trials on, as the script records it with ncompute.metric.");
          if (!((stopEarly.after_steps ?? 0) >= 1)) throw new Error("Compare trials from step 1 or later.");
          plan = { ...plan, stop_early: stopEarly };
        }
      }
      if (plan && new TextEncoder().encode(JSON.stringify(plan)).length > 128 * 1024) throw new Error("Reduce the batch or sweep settings to 128 KiB.");
      if (mode === "training" && dataset && entry) project = { snapshot: dataset.id, entry };
      const partitioned = !!plan || count > 1 || auto;
      let service: JobSpec["service"] = null;
      if (servePort && mode !== "training") {
        const port = Number(servePort);
        if (partitioned) throw new Error("A job that serves a port runs as one job: clear the port, or do not split it.");
        if (!(port >= 1024 && port <= 65535)) throw new Error("The script's port must be from 1024 to 65535.");
        service = { port, share: serveShare };
      }
      // The editor's file replaces any runtime's script from the job being rerun.
      const otherFiles = Object.fromEntries(Object.entries(base.inline_files).filter(([path]) => !RUNTIMES.some(item => item.file === path)));
      const packages = await packagesSetting();
      const spec: JobSpec = {
        ...base, name: name.trim(), image, project, plan, collect_outputs: true, command, packages, installs: null,
        resources: { ...base.resources, cpu_millicores: Math.round(cores * 1000), memory_bytes: Math.round(memMiB * 2 ** 20), gpu: gpuResources() },
        checkpoint: { ...base.checkpoint, adapter: checkpoint, interval_seconds: checkpoint === "pytorch" ? base.checkpoint.interval_seconds ?? 60 : base.checkpoint.interval_seconds },
        placement: placementHints(),
        mode: partitioned ? "DISTRIBUTED" : "AUTO",
        max_retries: retries, priority, partitions: auto ? null : partitioned ? count : null, max_partitions: auto ? parts : null,
        after: mode === "training" ? [] : after.map(job => job.id),
        service,
        estimate: { ...base.estimate, class: estimateClass, reference_runtime_s: estimate === "" ? null : +estimate, long_running: !!service },
        reduce: !plan && (count > 1 || auto) && reduce,
        inline_files: mode === "project" || (mode === "training" && project?.entry) ? base.inline_files : { ...otherFiles, [r.file]: script },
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
    : mode === "sweep" ? trialsSubset?.length ?? (() => { try { return sweepPlan(params).count; } catch { return 0; } })()
    : parts;
  const fanOut = Math.min(tasks, 256);
  // The estimate of an automatic split needs the expected time; without it, show the usual one.
  const splitAuto = mode === "script" && autoSplit && estimate !== "" && parts >= 2;
  const estimateSpec: JobSpec | null = mode === "training" || !Number.isFinite(cores) || cores <= 0 || memMiB < 32 ? null : {
    ...base, name: name.trim() || "Estimate", image, command, project: null, plan: null, collect_outputs: false, objects: [], packages: null, installs: null, after: [],
    inline_files: { [r.file]: "" },
    resources: { ...base.resources, cpu_millicores: Math.round(cores * 1000), memory_bytes: Math.round(memMiB * 2 ** 20), gpu: gpuResources() },
    placement: placementHints(),
    estimate: { ...base.estimate, class: estimateClass, reference_runtime_s: estimate === "" ? null : +estimate },
    mode: fanOut >= 2 || splitAuto ? "DISTRIBUTED" : "AUTO",
    partitions: splitAuto ? null : fanOut >= 2 ? fanOut : null, max_partitions: splitAuto ? parts : null,
    reduce: splitAuto && reduce, max_retries: retries, priority,
  };
  const k = kindOf(mode);
  const submitLabel = busy ? "Submitting…" : reading ? "Reading files…" : mode === "training" ? "Start training" : replay ? "Submit rerun" : fanOut >= 2 && mode !== "script" ? `Submit ${fanOut} runs` : "Submit job";

  return (
    <form onSubmit={submit} className="flex flex-col gap-5">
      <fieldset disabled={busy || reading} className="contents">
        {/* Toolbar: what this is, and the one action. Stays in view while editing. */}
        <div className="panel sticky top-0 z-10 flex flex-wrap items-center gap-3 px-4 py-3">
          <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-accent-soft text-accent">{mode === "script" ? RUNTIME_ICON[rt](17) : KIND_ICON[mode](17)}</span>
          <div className="min-w-[220px] flex-1">
            <input
              aria-label="Job name"
              className="h-8 w-full max-w-[480px] rounded-[6px] bg-transparent px-2 -ml-2 text-[15px] font-semibold text-ink transition-colors hover:bg-surface-3 focus:bg-surface-3 focus:outline-none focus:ring-2 focus:ring-accent/40"
              value={name} onChange={e => setName(e.target.value)} maxLength={120} required
            />
            <div className="text-[11px] text-ink-3">{replay ? `Rerun of ${replay.name}${subset ? ` (${subset.count} failed ${subset.noun}${subset.count === 1 ? "" : "s"})` : ""} · ` : ""}{k.label} · {r.name} {r.version} · {room.name}</div>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="ghost" onClick={onCancel} disabled={busy}>Cancel</Button>
            <Button type="submit" variant="primary" disabled={busy || reading || overLimit || (mode === "training" && workers.length < 2)}>
              <Icon.Play size={13} /> {submitLabel}
            </Button>
          </div>
        </div>
        {error && <Notice tone="error">{error}</Notice>}

        {/* Both columns end on one line: the last block on the left (usually the editor) takes up the rest. */}
        <div className="grid items-stretch gap-5 @min-[820px]:grid-cols-[minmax(0,1fr)_300px] @min-[1100px]:grid-cols-[minmax(0,1fr)_340px]">
          <div className="flex min-w-0 flex-col gap-5 [&>:last-child]:flex-1">
            <section className="panel min-w-0">
              <div role="tablist" aria-label="Job type" className="flex overflow-x-auto border-b border-line/40 px-3 [scrollbar-width:none] @min-[520px]:gap-1">
                {KINDS.map(item => (
                  <button key={item.id} type="button" role="tab" aria-selected={mode === item.id} onClick={() => changeMode(item.id)}
                    className={cx("relative flex h-12 shrink-0 items-center gap-2 px-2.5 text-[13px] transition-colors",
                      mode === item.id ? "font-medium text-ink" : "text-ink-2 hover:text-ink")}>
                    <span className={cx("hidden @min-[1100px]:inline", mode === item.id ? "text-accent" : "text-ink-3")}>{KIND_ICON[item.id](15)}</span>
                    {item.label}
                    {mode === item.id && <span className="absolute inset-x-2 bottom-0 h-[2px] rounded-[1px] bg-accent" aria-hidden />}
                  </button>
                ))}
              </div>
              <div className="flex flex-col gap-4 p-5">
                <p className="text-xs text-ink-2">{k.description}{mode === "project" ? " Files are available under /nc/in/project." : ""}</p>
                {subset && mode === "batch" && mode === firstMode && <Notice>Runs only the {subset.count} of {subset.total} items that did not succeed. You can change the code and settings first.</Notice>}
                {dataset && !folder && <Notice>{dataset.name} · {dataset.files.length} files available under <code>/nc/in/project</code></Notice>}
                {mode === "batch" && batchInputs()}
                {needsFolder && folderInputs()}
                {mode === "sweep" && sweepInputs()}
                {mode === "training" && trainingInputs()}
                {mode === "script" && !dataset && <p className="text-xs text-ink-3">Read inputs from <code>/nc/in</code>; write files to <code>/nc/out</code> to keep them with the job.</p>}
              </div>
            </section>

            {showEditor && (
              <CodeEditor
                file={r.file}
                language={`${r.language}${r.id === "bash" ? " · runs in the Python 3.12 image" : ""}`}
                value={script}
                onChange={setScript}
                indent={r.language === "Python" ? 4 : 2}
                aside={!isStarter(script) && <Button variant="ghost" onClick={() => setScript(exampleFor(mode, rt))}>Reset to example</Button>}
                hint={mode === "batch" ? "NC_BATCH_ITEM holds this run's input." : mode === "sweep" ? "NC_PARAMETERS holds this trial's values." : mode === "training" ? "Use ncompute.training.run_round to combine updates." : r.language !== "Python" ? "Report progress with a ##NC line; write /nc/out/result.json for the result." : "ncompute.progress() and ncompute.result() report back to the app."}
              />
            )}
          </div>

          <aside className="flex min-w-0 flex-col gap-5">
            <Card title="Runtime">
              <div role="radiogroup" aria-label="Runtime" className="-mx-2 flex flex-col gap-1">
                {RUNTIMES.filter(item => k.runtimes.includes(item.id)).map(item => {
                  const img = original && item.id === originalRuntime ? original.image : item.image;
                  const ready = readyOn(img);
                  const on = rt === item.id;
                  return (
                    <button key={item.id} type="button" role="radio" aria-checked={on} onClick={() => changeRuntime(item.id)}
                      className={cx("flex items-start gap-3 rounded-[6px] px-2 py-2 text-left transition-colors", on ? "bg-accent-soft" : "hover:bg-surface-2")}>
                      <span className={cx("mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-[6px]", on ? "bg-accent text-accent-fg" : "bg-surface-3 text-ink-2")}>{RUNTIME_ICON[item.id](14)}</span>
                      <span className="min-w-0 flex-1">
                        <span className="flex items-baseline justify-between gap-2">
                          <span className="text-[13px] font-medium text-ink">{item.name} <span className="font-normal text-ink-3">{item.version}</span></span>
                          <span className={cx("num shrink-0 text-[11px]", ready ? "text-ink-3" : "text-warm")}>{online.length ? `${ready}/${online.length} ready` : "no computer online"}</span>
                        </span>
                        <span className="mt-0.5 block text-[11px] leading-snug text-ink-3">{item.note}</span>
                      </span>
                    </button>
                  );
                })}
              </div>
              {readyOn(image) === 0 && online.length > 0 && (
                <p className="mt-3 text-[11px] leading-relaxed text-ink-2">No online computer has this environment yet. The job waits until one gets it (This PC → Engine).</p>
              )}
              {original && rt === originalRuntime && original.image !== r.image && <p className="mt-3 font-mono text-[11px] text-ink-3">{original.image}</p>}
            </Card>

            {mode !== "training" && <Card title="Packages" aside={<span>installed once per group</span>}>
              <div className="flex flex-col gap-2">
                {folderManifest && <label className="flex items-center gap-2 text-xs text-ink">
                  <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={useFolderPkgs} onChange={e => setUseFolderPkgs(e.target.checked)} />
                  Install from <code>{folderManifest.path}</code> in the folder
                </label>}
                {!(folderManifest && useFolderPkgs) && <textarea
                  aria-label="Packages"
                  className={`${inputClass} h-16 py-1.5 font-mono text-xs`}
                  placeholder={pkgKind === "python" ? "pandas\nscikit-learn==1.5.2" : "dayjs\nms@2.1.3"}
                  value={pkgText}
                  onChange={e => { setPkgText(e.target.value); setPkgTouched(true); }}
                />}
                <p className="text-[11px] leading-relaxed text-ink-3">
                  {pkgKind === "python" ? "From PyPI, one per line (name or name==version)." : "From the npm registry, one per line (name or name@version)."}
                  {" "}A computer whose owner allows package installs (Sharing) installs them once; the others get them from it.
                </p>
              </div>
            </Card>}

            <Card title="Resources" aside={<span className="num">per run</span>}>
              <div className="grid grid-cols-2 gap-3">
                <Field label="CPU cores"><input type="number" min={0.001} step="any" className={inputClass} value={cores} onChange={e => setCores(+e.target.value)} required /></Field>
                <Field label="Memory (MiB)"><input type="number" min={32} step="any" className={inputClass} value={memMiB} onChange={e => setMemMiB(+e.target.value)} required /></Field>
                {usesCuda && <div className="col-span-2"><Field label="GPU memory (MiB)" hint={gpuLine()}>
                  <input className={inputClass} type="number" min={1} max={1048576} value={vramMiB} onChange={e => setVramMiB(+e.target.value)} required />
                </Field></div>}
              </div>
            </Card>

            <Card title="Placement">
              <div className="flex flex-col gap-3">
                {mode !== "training" && computerInputs()}
                <div className="grid grid-cols-2 gap-3">
                  <Field label="Retries"><input type="number" min={0} max={10} className={inputClass} value={retries} onChange={e => setRetries(+e.target.value)} required /></Field>
                  <Field label="Expected time (s)"><input type="number" min={1} className={inputClass} value={estimate} onChange={e => setEstimate(e.target.value)} placeholder="unknown" /></Field>
                  {mode === "script" && <Field label={autoSplit ? "Up to (partitions)" : "Partitions"} hint={autoSplit ? "The group host picks how many when you submit, from the computers free then and the expected time." : undefined}>
                    <input type="number" min={autoSplit ? 2 : 1} max={256} className={inputClass} value={parts} onChange={e => setParts(+e.target.value)} required />
                  </Field>}
                  {mode === "script" && <div className="flex flex-col justify-end gap-2 pb-2 text-xs">
                    <label className="flex items-center gap-2 text-ink">
                      <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={autoSplit} onChange={e => { setAutoSplit(e.target.checked); if (e.target.checked && parts < 2) setParts(8); }} /> Choose automatically
                    </label>
                    <label className={cx("flex items-center gap-2", parts < 2 && !autoSplit ? "text-ink-3" : "text-ink")}>
                      <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={reduce && (parts > 1 || autoSplit)} onChange={e => setReduce(e.target.checked)} disabled={parts < 2 && !autoSplit} /> Reduce stage
                    </label>
                  </div>}
                </div>
                <Field label="Priority" hint={PRIORITY_HINT[priority]}>
                  <select className={inputClass} value={priority} onChange={e => setPriority(e.target.value as Priority)}>
                    <option value="low">Low · uses spare capacity</option>
                    <option value="normal">Normal</option>
                    <option value="high" disabled={!manager}>High{manager ? "" : " · owners and admins"}</option>
                  </select>
                </Field>
                {mode !== "training" && <RunAfter after={after} onChange={setAfter} recent={recent.data ?? []} />}
                {(mode === "script" || mode === "project") && <ServesPort port={servePort} share={serveShare} onPort={setServePort} onShare={setServeShare} disabled={parts > 1 || autoSplit} />}
                {usesCuda && mode !== "training" && <Field label="Checkpoints" hint="Resume on another computer from the last saved training state.">
                  <select className={inputClass} value={checkpoint} onChange={e => setCheckpoint(e.target.value as JobSpec["checkpoint"]["adapter"])}>
                    <option value="none">None</option>
                    <option value="pytorch">PyTorch · every 60 seconds</option>
                    {original && !["none", "pytorch"].includes(original.checkpoint.adapter) && <option value={original.checkpoint.adapter}>{original.checkpoint.adapter}</option>}
                  </select>
                </Field>}
                <EstimatePanel roomId={room.id} spec={estimateSpec} tasks={fanOut} />
              </div>
            </Card>
          </aside>
        </div>
      </fieldset>
    </form>
  );

  function gpuLine(): string {
    return preparedGpus.length > 0
      ? `Ready on ${preparedGpus.map(device => device.name).join(", ")}`
      : compatibleGpus.length > 0
        ? "Waiting for the PyTorch environment on the GPU computers (This PC → Engine)."
        : gpuCandidates.length > 0
          ? "Needs an NVIDIA Turing or newer GPU with a CUDA 13.0 driver."
          : "No online computer shares this much GPU memory.";
  }

  function batchInputs() {
    return (
      <div className="flex flex-col gap-3">
        <div className="inline-flex w-fit rounded-[6px] bg-surface-3 p-0.5" role="radiogroup" aria-label="Batch input">
          {([["images", "Files in a folder"], ["csv", "Rows in a CSV"]] as const).map(([id, label]) => (
            <button key={id} type="button" role="radio" aria-checked={source === id}
              onClick={() => { setSource(id); setFolder(null); setExclude(new Set()); setError(null); }}
              className={cx("h-7 rounded-[4px] px-3 text-xs font-medium transition-colors", source === id ? "bg-raised text-ink shadow-sm" : "text-ink-3 hover:text-ink")}>{label}</button>
          ))}
        </div>
        {source === "csv" && <FilePick icon={<Icon.Table size={16} />} button="Choose CSV" accept=".csv,text/csv" onChange={pickCsv}
          title={csvName ? `${csvName} · ${items?.length ?? 0} rows` : "No CSV chosen"}
          detail="The first row names the fields. Each data row runs once, up to 128 KiB." />}
        {source === "images" && (dataset || folder) && <Field label="Only files under" hint="Optional, such as data/. All files stay available to every run.">
          <input className={inputClass} value={batchPrefix} onChange={e => setBatchPrefix(e.target.value)} placeholder="data/" />
        </Field>}
      </div>
    );
  }

  function folderInputs() {
    return (
      <div className="flex flex-col gap-3">
        <FilePick icon={<Icon.Folder size={16} />} button={folder ? "Choose another" : "Choose folder"} directory multiple onChange={pickFolder} onDrop={dropFolder}
          title={folder ? `${selected.length} files selected · ${bytes(selectedBytes)}` : !folder && original?.project?.snapshot ? `Saved project${saved.data ? ` · ${saved.data.project.length} files` : ""}` : dataset ? `${dataset.name} (dataset)` : "No folder chosen"}
          detail={folder ? `Limit ${MAX_FILES} files and ${bytes(MAX_FILE_BYTES, 0)}${folder.skipped ? ` · ${folder.skipped} skipped` : ""}` : "Choose or drop a folder, then review what is shared with your group."} />
        {saved.error && <Notice tone="error">{saved.error.message}</Notice>}
        {folder && <>
          {overLimit && <Notice tone="warn">Deselect files until the selection is within {MAX_FILES} files and {bytes(MAX_FILE_BYTES, 0)}.</Notice>}
          <div className="max-h-48 overflow-auto rounded-[6px] bg-surface-2 py-1">
            {fileReview.map(({ path, file }, i) => <label key={`${path}/${i}`} className="flex items-center gap-2.5 px-3 py-1 text-xs hover:bg-surface-3">
              <input type="checkbox" className="size-3.5 accent-[var(--accent)]" checked={!exclude.has(path)} onChange={e => setExclude(old => {
                const next = new Set(old);
                if (e.target.checked) next.delete(path); else next.add(path);
                return next;
              })} />
              <span className="min-w-0 flex-1 truncate font-mono text-ink">{path}</span><span className="num shrink-0 text-ink-3">{bytes(file.size)}</span>
            </label>)}
          </div>
        </>}
        {mode === "project" && <Field label="Entry script">
          <select className={inputClass} value={entry} onChange={e => setEntry(e.target.value)} required>
            <option value="">{!paths.length ? "Choose a folder first" : scripts.length ? "Choose a file" : `No ${r.entries.join(", ")} files in the folder`}</option>
            {scripts.map(path => <option key={path} value={path}>{path}</option>)}
          </select>
        </Field>}
      </div>
    );
  }

  function computerInputs() {
    const pick = (ids: string[]) => setOnly(ids);
    return (
      <div className="flex flex-col gap-2">
        <span className="text-xs font-medium text-ink">Computers</span>
        <div className="inline-flex w-fit rounded-[6px] bg-surface-3 p-0.5" role="radiogroup" aria-label="Computers">
          {([[false, "Any computer"], [true, "Choose computers"]] as const).map(([value, label]) => (
            <button key={label} type="button" role="radio" aria-checked={choose === value}
              onClick={() => { setChoose(value); if (value && !only.length) setOnly(me ? [me] : []); }}
              className={cx("h-7 rounded-[4px] px-3 text-xs font-medium transition-colors", choose === value ? "bg-raised text-ink shadow-sm" : "text-ink-3 hover:text-ink")}>{label}</button>
          ))}
        </div>
        {!choose ? (
          <p className="text-[11px] leading-relaxed text-ink-3">The scheduler picks the best computer{fanOut >= 2 ? " for each run and spreads the runs out" : ""}.</p>
        ) : (
          <>
            <div className="flex max-h-56 flex-col overflow-auto rounded-[6px] bg-surface-2 py-1">
              {members.map(device => {
                const ready = device.summary?.cached_images?.includes(image);
                return (
                  <label key={device.id} className="flex items-center gap-2.5 px-3 py-1.5 text-[13px] hover:bg-surface-3">
                    <input type="checkbox" className="size-4 shrink-0 accent-[var(--accent)]" checked={only.includes(device.id)}
                      onChange={e => setOnly(old => e.target.checked ? [...old.filter(id => id !== device.id), device.id] : old.filter(id => id !== device.id))} />
                    <span className="min-w-0 flex-1 truncate text-ink">{device.name}{device.id === me && <span className="text-ink-3"> · this PC</span>}</span>
                    <span className={cx("shrink-0 text-[11px]", !device.online ? "text-ink-3" : ready ? "text-ok" : "text-warm")}>
                      {!device.online ? "offline" : ready ? "ready" : "no environment"}
                    </span>
                  </label>
                );
              })}
            </div>
            <div className="flex flex-wrap gap-x-3 gap-y-1 text-[11px] font-medium">
              {me && <button type="button" className="text-accent hover:underline" onClick={() => pick([me])}>This PC only</button>}
              {me && members.length > 1 && <button type="button" className="text-accent hover:underline" onClick={() => pick(members.filter(device => device.id !== me).map(device => device.id))}>Other computers</button>}
              <button type="button" className="text-accent hover:underline" onClick={() => pick(members.map(device => device.id))}>All</button>
            </div>
            <p className={cx("text-[11px] leading-relaxed", chosen.length ? "text-ink-3" : "text-warm")}>
              {!chosen.length ? "Choose at least one computer."
                : fanOut >= 2 ? (chosen.length === 1 ? `All ${fanOut} runs go to the chosen computer.` : `The ${fanOut} runs are spread over the ${chosen.length} chosen computers.`)
                : `Runs on ${chosen.length === 1 ? "the chosen computer" : "the best of the chosen computers"}.`}
              {chosen.length > 0 && " If none can take it, the job waits instead of running elsewhere."}
            </p>
          </>
        )}
      </div>
    );
  }

  function sweepInputs() {
    return (
      <div className="flex flex-col gap-2">
        {trialsSubset && <Notice>Runs only {trialsSubset.length} of the combinations{subset ? ", the trials that did not succeed" : ""}. Change a value to run every combination.</Notice>}
        <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1.6fr)_32px] gap-2 text-xs font-medium text-ink">
          <span>Parameter</span><span>Values (JSON list)</span><span />
        </div>
        {params.map((line, i) => <div key={i} className="grid grid-cols-[minmax(0,1fr)_minmax(0,1.6fr)_32px] items-center gap-2">
          <input aria-label={`Parameter ${i + 1} name`} className={cx(inputClass, "font-mono text-xs")} value={line.name} onChange={e => setParams(p => p.map((x, j) => j === i ? { ...x, name: e.target.value } : x))} required />
          <input aria-label={`Parameter ${i + 1} values`} className={cx(inputClass, "font-mono text-xs")} value={line.values} onChange={e => setParams(p => p.map((x, j) => j === i ? { ...x, values: e.target.value } : x))} required />
          <button type="button" aria-label={`Remove parameter ${i + 1}`} title="Remove" disabled={params.length <= 1}
            onClick={() => setParams(p => p.filter((_, j) => j !== i))}
            className="flex size-8 items-center justify-center rounded-[6px] text-ink-3 hover:bg-surface-3 hover:text-ink disabled:opacity-40"><Icon.X size={14} /></button>
        </div>)}
        <div className="flex items-center justify-between gap-3">
          <Button variant="ghost" onClick={() => setParams(p => [...p, { name: "", values: "[1, 2]" }])} disabled={params.length >= 16}><Icon.Plus size={14} /> Add parameter</Button>
          <span className="num text-xs text-ink-2">{tasks > 0 ? `${tasks} ${tasks === 1 ? "trial" : "trials"}` : "Check the values"}</span>
        </div>
        <label className="mt-2 flex items-center gap-2 text-xs text-ink">
          <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={!!stopEarly}
            onChange={e => setStopEarly(e.target.checked ? { metric: "loss", goal: "min", after_steps: 5, min_trials: 3 } : null)} />
          Stop trials that fall behind
        </label>
        {stopEarly && <div className="grid grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)_minmax(0,0.8fr)] gap-2">
          <label className="flex flex-col gap-1 text-xs text-ink-2">Metric
            <input className={cx(inputClass, "font-mono text-xs")} value={stopEarly.metric} onChange={e => setStopEarly({ ...stopEarly, metric: e.target.value.trim() })} required />
          </label>
          <label className="flex flex-col gap-1 text-xs text-ink-2">Better is
            <select className={inputClass} value={stopEarly.goal} onChange={e => setStopEarly({ ...stopEarly, goal: e.target.value as EarlyStop["goal"] })}>
              <option value="min">Lower (loss)</option>
              <option value="max">Higher (accuracy)</option>
            </select>
          </label>
          <label className="flex flex-col gap-1 text-xs text-ink-2">From step
            <input type="number" min={1} className={inputClass} value={stopEarly.after_steps ?? 5} onChange={e => setStopEarly({ ...stopEarly, after_steps: +e.target.value })} required />
          </label>
          <p className="col-span-3 text-[11px] text-ink-3">The script records it each step with <span className="font-mono">ncompute.metric({stopEarly.metric || "loss"}=..., step=epoch)</span>. A running trial whose best value is worse than the median of at least {stopEarly.min_trials ?? 3} other trials at the same step stops, and a waiting trial gets its computer.</p>
        </div>}
      </div>
    );
  }

  function trainingInputs() {
    return (
      <div className="grid gap-4 @min-[820px]:grid-cols-[minmax(0,1fr)_200px]">
        <div className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-ink">GPU computers <span className="font-normal text-ink-3">· 2 to 8; the first also combines updates</span></span>
          <div className="flex flex-col rounded-[6px] bg-surface-2 py-1">
            {preparedGpus.length === 0 && unavailableWorkers.length === 0 && <p className="px-3 py-2 text-xs text-ink-3">{gpuLine()}</p>}
            {preparedGpus.map(device => <label key={device.id} className="flex items-center gap-2.5 px-3 py-1.5 text-[13px] hover:bg-surface-3">
              <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={workers.includes(device.id)} onChange={e => {
                setWorkers(old => e.target.checked ? [...old, device.id] : old.filter(id => id !== device.id));
              }} />{device.name}
              {workers[0] === device.id && <span className="ml-auto text-[11px] text-ink-3">combines</span>}
            </label>)}
            {unavailableWorkers.map(id => <label key={id} className="flex items-center gap-2.5 px-3 py-1.5 text-[13px] text-ink-3">
              <input type="checkbox" className="size-4 accent-[var(--accent)]" checked onChange={() => setWorkers(old => old.filter(worker => worker !== id))} />
              {room.devices.find(device => device.id === id)?.name ?? "Previously selected computer"} (unavailable)
            </label>)}
          </div>
        </div>
        <div className="flex flex-col gap-3">
          <Field label="Rounds" hint="In a round each computer trains on its share of the data, then their models are averaged and saved.">
            <input className={inputClass} type="number" min={1} max={32} value={rounds} onChange={e => setRounds(+e.target.value)} required />
          </Field>
          {dataset && scripts.length > 0 && <Field label="Training script">
            <select className={inputClass} value={entry} onChange={e => setEntry(e.target.value)}>
              <option value="">Use the editor</option>
              {scripts.map(path => <option key={path} value={path}>{path}</option>)}
            </select>
          </Field>}
        </div>
      </div>
    );
  }
}

function defaultName(k: JobKind, r: RuntimeId): string {
  if (k === "training") return "PyTorch training";
  if (k === "project") return "Project run";
  if (k === "batch") return "Batch run";
  if (k === "sweep") return "Parameter sweep";
  return r === "bash" ? "Bash script" : r === "node" ? "Node.js script" : r === "cuda" ? "GPU training" : r === "pytorch" ? "PyTorch script" : "Python script";
}
