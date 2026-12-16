// Service jobs from the editor: a notebook for you, or an AI model shared with the group. The
// launchers are the Python SDK's, sent with the job as its main.py, so the editor, the app and
// `ncompute notebook` / `ncompute model` start the same thing.
import { randomBytes, randomUUID } from "node:crypto";
import { CPU_IMAGE, GPU_IMAGE, type JobSpec, type JobView, parseBytes, type Placement, PYTORCH_CPU_IMAGE } from "./project";

export const NOTEBOOK_PACKAGES = "jupyterlab==4.6.7";
export const MODEL_PACKAGES = "transformers==4.57.6";
export const NOTEBOOK_PORT = 8888;
export const MODEL_PORT = 8000;
export const DEFAULT_MODEL = "Qwen/Qwen2.5-0.5B-Instruct";
export const MODELS = [
  { id: "Qwen/Qwen2.5-0.5B-Instruct", detail: "1 GB · small and quick, also without a graphics card" },
  { id: "Qwen/Qwen2.5-1.5B-Instruct", detail: "3.1 GB · better answers, good with code" },
  { id: "HuggingFaceTB/SmolLM2-1.7B-Instruct", detail: "3.4 GB · better answers in English" },
];
const MODEL_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}\/[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
export const validModelId = (id: string) => MODEL_ID.test(id);

export interface Launchers { notebook: string; serveModel: string; fetchModel: string }

export type ServiceKind = "notebook" | "model" | "app";
export function serviceKind(job: Pick<JobView, "name" | "spec">): ServiceKind | null {
  if (!job.spec.service) return null;
  if (job.spec.env?.NC_NOTEBOOK_TOKEN) return "notebook";
  if (job.name.startsWith("Model: ")) return "model";
  return "app";
}

/** The address to open for a forward: a notebook's carries its token, a model's is its API. */
export function serviceUrl(job: Pick<JobView, "name" | "spec">, forwardUrl: string): string {
  const kind = serviceKind(job);
  if (kind === "notebook") return `${forwardUrl}lab?token=${job.spec.env?.NC_NOTEBOOK_TOKEN}`;
  if (kind === "model") return `${forwardUrl}v1`;
  return forwardUrl;
}

const ANYWHERE: Placement = { prefer_device: null, avoid_devices: [], pin_device: null };

function serviceSpec(o: {
  name: string; image: string; program: string; args: string[]; port: number; share: "me" | "group"; cpu: number;
  memory: string | number; gpuBytes: number | null; placement: Placement; env?: Record<string, string>;
  packages: string[]; objects?: { scope: string; name: string }[]; outputs: boolean;
}): JobSpec {
  return {
    name: o.name,
    image: o.image,
    command: ["/nc/in/main.py", ...o.args],
    env: o.env ?? {},
    resources: {
      cpu_millicores: Math.max(100, Math.round(o.cpu * 1000)),
      memory_bytes: parseBytes(o.memory),
      storage_bytes: 0,
      gpu: o.gpuBytes == null ? null : { vram_bytes: o.gpuBytes },
    },
    checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
    inputs: [],
    mode: "AUTO",
    placement: o.placement,
    estimate: { class: "service", reference_runtime_s: null, work_units: null, long_running: true },
    max_retries: 2,
    network: false,
    partitions: null,
    inline_files: { "main.py": o.program },
    objects: o.objects ?? [],
    collect_outputs: o.outputs,
    service: { port: o.port, share: o.share },
    ...(o.packages.length ? { packages: { kind: "python", manifest: `${o.packages.join("\n")}\n` } } : {}),
  };
}

/** JupyterLab for you only, with a fresh token; notebooks are kept as the job's files. */
export function notebookSpec(l: Launchers, o: { gpu: boolean; cpu: number; memory: string; placement: Placement; packages?: string[] }): JobSpec {
  return serviceSpec({
    name: "Notebook", image: o.gpu ? GPU_IMAGE : CPU_IMAGE, program: l.notebook, args: [String(NOTEBOOK_PORT)],
    port: NOTEBOOK_PORT, share: "me", cpu: o.cpu, memory: o.memory, gpuBytes: o.gpu ? 512 * 1024 ** 2 : null,
    placement: o.placement, env: { NC_NOTEBOOK_TOKEN: randomBytes(24).toString("hex") },
    packages: [NOTEBOOK_PACKAGES, ...(o.packages ?? [])], outputs: true,
  });
}

/**
 * The memory and graphics memory a model server needs, in bytes (the same sums as the app and
 * `ncompute model`). A processor computes with 4 bytes per parameter, a graphics card with 2; the
 * rest is PyTorch itself and room for the conversation. `sizeBytes`, the downloaded files (2
 * bytes per parameter), stands in when the name does not tell the model's size.
 */
export function modelNeeds(id: string, gpu: boolean, sizeBytes?: number | null): { memory: number; vram: number | null } {
  const m = /(?:^|[^a-z0-9.])(?:(\d+)x)?(\d+(?:\.\d+)?)([bm])(?![a-z0-9])/i.exec(id.slice(id.indexOf("/") + 1));
  const parameters = m ? Number(m[1] ?? 1) * Number(m[2]) * (m[3]!.toLowerCase() === "b" ? 1e9 : 1e6) : sizeBytes ? sizeBytes / 2 : 0.6e9;
  const GiB = 1024 ** 3;
  const quarter = GiB / 4;
  const halves = (bytes: number) => (Math.ceil((bytes / GiB) * 2) * GiB) / 2;
  if (!gpu) return { memory: halves(parameters * 4 * 1.1 + GiB), vram: null };
  return { memory: halves(parameters * 2 + 2 * GiB), vram: Math.ceil((parameters * 2 * 1.1 + 0.6 * GiB) / quarter) * quarter };
}

function serveSpec(l: Launchers, model: string, o: ModelOptions, objects: { scope: string; name: string }[]): JobSpec {
  const needs = modelNeeds(model, o.gpu, o.sizeBytes);
  return serviceSpec({
    name: `Model: ${model}`, image: o.gpu ? GPU_IMAGE : PYTORCH_CPU_IMAGE, program: l.serveModel,
    args: ["--model", "/nc/in/objects/model", "--name", model, "--port", String(MODEL_PORT), "--threads", String(Math.max(1, Math.floor(o.cpu)))],
    port: MODEL_PORT, share: "group", cpu: o.cpu, memory: needs.memory, gpuBytes: needs.vram,
    placement: o.placement, packages: [MODEL_PACKAGES], objects, outputs: false,
  });
}

export interface ModelOptions {
  gpu: boolean;
  cpu: number;
  placement: Placement;
  /** The size of the group's copy, when it has one. */
  sizeBytes?: number | null;
}

/**
 * A shared model: downloaded once by a computer that allows network access (published as the
 * object `model`), then served to the group. With an earlier download of the group, only the
 * server.
 */
export function modelRequest(l: Launchers, model: string, o: ModelOptions, earlier: string | null):
  { job: JobSpec } | { pipeline: { name: string; request_id: string; steps: object[] } } {
  if (earlier) return { job: serveSpec(l, model, o, [{ scope: earlier, name: "model" }]) };
  const download: JobSpec = {
    ...serviceSpec({
      name: `Model download: ${model}`, image: CPU_IMAGE, program: l.fetchModel, args: [model], port: MODEL_PORT,
      share: "me", cpu: 1, memory: "512 MiB", gpuBytes: null, placement: ANYWHERE, packages: [], outputs: false,
    }),
    network: true,
    estimate: { class: "model-download", reference_runtime_s: 600, work_units: null, long_running: false },
  };
  delete download.service;
  return {
    pipeline: {
      name: `model ${model}`.slice(0, 120),
      request_id: randomUUID(),
      steps: [
        { key: "download", spec: download, after: [], objects: [] },
        { key: "serve", spec: serveSpec(l, model, o, []), after: [], objects: [{ step: "download", name: "model" }] },
      ],
    },
  };
}
