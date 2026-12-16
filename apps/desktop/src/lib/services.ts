// Service jobs: a workload that serves a port until it is stopped (a notebook, a shared model,
// a web app). The launchers are the Python SDK's, sent with the job as its main.py, so the
// app and `ncompute notebook` / `ncompute model` start the same thing.
import fetchModel from "../../../../python/ncompute-sdk/src/ncompute/_fetch_model.py?raw";
import serveModel from "../../../../python/ncompute-sdk/src/ncompute/_serve_model.py?raw";
import serveNotebook from "../../../../python/ncompute-sdk/src/ncompute/_serve_notebook.py?raw";
import { CUDA_IMAGE, PYTHON_IMAGE, PYTORCH_CPU_IMAGE } from "./jobRuntimes";
import type { JobSpec, JobView, PipelineRequest, ServiceShare } from "./types";

export const NOTEBOOK_PACKAGES = "jupyterlab==4.6.7";
export const MODEL_PACKAGES = "transformers==4.57.6";
export const NOTEBOOK_PORT = 8888;
export const MODEL_PORT = 8000;
export const DEFAULT_MODEL = "Qwen/Qwen2.5-0.5B-Instruct";
/** Suggested models: small enough for a computer without a graphics card. */
export const MODELS = [
  { id: "Qwen/Qwen2.5-0.5B-Instruct", size: "1 GB", note: "Small and quick, also without a graphics card" },
  { id: "Qwen/Qwen2.5-1.5B-Instruct", size: "3.1 GB", note: "Better answers, good with code" },
  { id: "HuggingFaceTB/SmolLM2-1.7B-Instruct", size: "3.4 GB", note: "Better answers in English" },
] as const;
const MODEL_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}\/[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const GiB = 1024 ** 3;
const MiB = 1024 ** 2;

/** A number field: what was typed within the limits, or the default when it is empty or not a number. */
export function numberOr(value: string, fallback: number, min: number, max: number): number {
  const n = value.trim() === "" ? NaN : Number(value);
  return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
}

export const validModelId = (id: string) => MODEL_ID.test(id);

/** What kind of service a job is, for the way the app shows and opens it. */
export type ServiceKind = "notebook" | "model" | "app";
export function serviceKind(job: Pick<JobView, "name" | "spec">): ServiceKind | null {
  if (!job.spec.service) return null;
  if (job.spec.env.NC_NOTEBOOK_TOKEN) return "notebook";
  if (job.name.startsWith("Model: ")) return "model";
  return "app";
}

/** The model a shared-model job serves. */
export const modelOf = (job: Pick<JobView, "name">) => job.name.replace(/^Model: /, "");

/** The address to open for a forward: a notebook's carries its token. */
export function serviceUrl(job: Pick<JobView, "name" | "spec">, forwardUrl: string): string {
  const kind = serviceKind(job);
  if (kind === "notebook") return `${forwardUrl}lab?token=${job.spec.env.NC_NOTEBOOK_TOKEN}`;
  if (kind === "model") return `${forwardUrl}v1`;
  return forwardUrl;
}

function randomToken(): string {
  const bytes = new Uint8Array(24);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

interface Where { placement: JobSpec["placement"] }

function serviceSpec(o: {
  name: string; image: string; program: string; args: string[]; port: number; share: ServiceShare;
  cpu: number; memoryGiB: number; gpuMiB: number | null; where: Where; env?: Record<string, string>;
  packages: string[]; objects?: { scope: string; name: string }[]; outputs: boolean;
}): JobSpec {
  return {
    name: o.name,
    image: o.image,
    command: ["/nc/in/main.py", ...o.args],
    env: o.env ?? {},
    resources: {
      cpu_millicores: Math.max(100, Math.round(o.cpu * 1000)),
      memory_bytes: Math.round(o.memoryGiB * GiB),
      storage_bytes: 0,
      gpu: o.gpuMiB == null ? null : { vram_bytes: o.gpuMiB * MiB },
    },
    checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
    inputs: [],
    mode: "AUTO",
    placement: o.where.placement,
    estimate: { class: "service", reference_runtime_s: null, work_units: null, long_running: true },
    max_retries: 2,
    network: false,
    partitions: null,
    inline_files: { "main.py": o.program },
    objects: o.objects ?? [],
    collect_outputs: o.outputs,
    service: { port: o.port, share: o.share },
    packages: { kind: "python", manifest: `${o.packages.join("\n")}\n` },
  };
}

/** JupyterLab for you only, with a fresh token; notebooks are kept as the job's files. */
export function notebookSpec(o: { name?: string; gpu: boolean; pytorch: boolean; cpu: number; memoryGiB: number;
  packages: string[]; where: Where }): JobSpec {
  return serviceSpec({
    name: o.name?.trim() || "Notebook",
    image: o.gpu ? CUDA_IMAGE : o.pytorch ? PYTORCH_CPU_IMAGE : PYTHON_IMAGE,
    program: serveNotebook, args: [String(NOTEBOOK_PORT)], port: NOTEBOOK_PORT, share: "me",
    cpu: o.cpu, memoryGiB: o.memoryGiB, gpuMiB: o.gpu ? 512 : null, where: o.where,
    env: { NC_NOTEBOOK_TOKEN: randomToken() }, packages: [NOTEBOOK_PACKAGES, ...o.packages], outputs: true,
  });
}

export interface ModelOptions {
  /** Graphics memory to reserve; null runs it on the processor. */
  vramMiB: number | null;
  cpu: number;
  memoryGiB: number;
  share: ServiceShare;
  where: Where;
}

/** The job that serves a model (with `objects` empty, good for an estimate). */
export function serveSpec(model: string, o: ModelOptions,
  objects: { scope: string; name: string }[]): JobSpec {
  return serviceSpec({
    name: `Model: ${model}`, image: o.vramMiB != null ? CUDA_IMAGE : PYTORCH_CPU_IMAGE, program: serveModel,
    args: ["--model", "/nc/in/objects/model", "--name", model, "--port", String(MODEL_PORT),
      "--threads", String(Math.max(1, Math.floor(o.cpu)))],
    port: MODEL_PORT, share: o.share, cpu: o.cpu, memoryGiB: o.memoryGiB, gpuMiB: o.vramMiB, where: o.where,
    packages: [MODEL_PACKAGES], objects, outputs: false,
  });
}

/** The job that downloads a model for the group; it needs a computer that allows network access. */
export function downloadSpec(model: string): JobSpec {
  const spec: JobSpec = {
    ...serviceSpec({
      name: `Model download: ${model}`, image: PYTHON_IMAGE, program: fetchModel, args: [model], port: MODEL_PORT,
      share: "me", cpu: 1, memoryGiB: 0.5, gpuMiB: null,
      where: { placement: { prefer_device: null, avoid_devices: [], pin_device: null } }, packages: [], outputs: false,
    }),
    network: true,
    estimate: { class: "model-download", reference_runtime_s: 600, work_units: null, long_running: false },
  };
  delete spec.service;
  delete spec.packages;
  return spec;
}

/**
 * A shared model: downloaded once by a computer that allows network access (published as the
 * object `model`), then served. With an earlier download of the group, only the server.
 */
export function modelRequest(model: string, o: ModelOptions, earlier: string | null): { job: JobSpec } | { pipeline: PipelineRequest } {
  if (earlier) return { job: serveSpec(model, o, [{ scope: earlier, name: "model" }]) };
  return {
    pipeline: {
      name: `model ${model}`.slice(0, 120),
      request_id: crypto.randomUUID(),
      steps: [
        { key: "download", spec: downloadSpec(model), after: [], objects: [] },
        { key: "serve", spec: serveSpec(model, o, []), after: [], objects: [{ step: "download", name: "model" }] },
      ],
    },
  };
}
