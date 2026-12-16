import { copying } from "./explain";
import type { ModelServer, RoomView, SharingPolicy } from "./types";

/** `Qwen/Qwen2.5-0.5B-Instruct` as its two parts. */
export function modelName(id: string): { owner: string; name: string } {
  const at = id.indexOf("/");
  return at < 0 ? { owner: "", name: id } : { owner: id.slice(0, at), name: id.slice(at + 1) };
}

const GiB = 1024 ** 3;
const MiB = 1024 ** 2;

/** How many parameters a model has, from its name ("0.5B", "135M", "8x7B"); null when it does not say. */
export function parametersOf(id: string): number | null {
  const m = /(?:^|[^a-z0-9.])(?:(\d+)x)?(\d+(?:\.\d+)?)([bm])(?![a-z0-9])/i.exec(modelName(id).name);
  return m ? Number(m[1] ?? 1) * Number(m[2]) * (m[3]!.toLowerCase() === "b" ? 1e9 : 1e6) : null;
}

export interface ModelNeeds { memoryGiB: number; vramMiB: number | null }

/**
 * The memory a model server needs (the same sums as `ncompute model` and the VS Code extension).
 * A processor computes with 4 bytes per parameter, a graphics card with 2; the rest is PyTorch
 * itself (0.35 GiB, measured) and room for the conversation. `sizeBytes`, the downloaded files
 * (2 bytes per parameter), stands in when the name does not tell the model's size.
 */
export function modelNeeds(id: string, gpu: boolean, sizeBytes?: number): ModelNeeds {
  const parameters = parametersOf(id) ?? (sizeBytes ? sizeBytes / 2 : null) ?? 0.6e9;
  const halves = (bytes: number) => Math.ceil((bytes / GiB) * 2) / 2;
  if (!gpu) return { memoryGiB: halves(parameters * 4 * 1.1 + GiB), vramMiB: null };
  return { memoryGiB: halves(parameters * 2 + 2 * GiB), vramMiB: Math.ceil((parameters * 2 * 1.1 + 0.6 * GiB) / (256 * MiB)) * 256 };
}

/** Whether an online computer of the group shares a graphics card with this much memory. */
export function gpuFor(room: RoomView, vramMiB: number): boolean {
  return room.devices.some((d) => d.online && !d.revoked && d.capacity?.gpus.some((g) => g.shared && g.vram_bytes.contributed >= vramMiB * MiB));
}

export interface ServerStatus {
  label: string;
  tone: "ok" | "busy" | "wait" | "error" | "off";
  /** 0–1 while something with a known length goes on. */
  progress?: number;
  detail?: string;
  /** The scheduler's words for why it does not start (explained by the page). */
  waiting?: string;
}

const ACTIVE = new Set(["SCHEDULED", "RUNNING", "CHECKPOINTING", "MIGRATING"]);

/** Where a model is on its way from "started" to "ready". `ready`: its port answers (null: not asked yet). */
export function serverStatus(s: ModelServer, ready: boolean | null): ServerStatus {
  if (s.stopping) return { label: "Stopping", tone: "busy" };
  if (s.state === "FAILED") return { label: "Did not start", tone: "error", detail: s.error ?? undefined };
  if (ACTIVE.has(s.state)) {
    if (s.state === "RUNNING" && ready) return { label: "Ready", tone: "ok" };
    const c = copying(s.waiting_reason);
    if (c) return { label: `Copying ${Math.round(c.fraction * 100)}%`, tone: "busy", progress: c.fraction, detail: `${c.amount}, from another computer of the group.` };
    if (s.state === "RUNNING" && ready === null) return { label: "Running", tone: "busy" };
    return { label: "Starting", tone: "busy", detail: "Loading the model into memory." };
  }
  const d = s.download;
  if (d && d.state !== "SUCCEEDED" && d.state !== "FAILED" && d.state !== "CANCELLED") {
    if (ACTIVE.has(d.state)) return { label: d.progress ? `Downloading ${Math.round(d.progress.fraction * 100)}%` : "Downloading", tone: "busy", progress: d.progress?.fraction ?? 0, detail: d.progress?.message ?? undefined };
    if (d.waiting_reason) return { label: "Waiting to download", tone: "wait", waiting: d.waiting_reason };
    return { label: "Waiting to download", tone: "wait" };
  }
  if (s.waiting_reason?.startsWith("Installing")) return { label: "Installing packages", tone: "busy", detail: `${s.waiting_reason}. This happens once per group.` };
  return { label: "Waiting to start", tone: "wait", waiting: s.waiting_reason ?? undefined };
}

/** Models that could answer once they are up; the ones ready first, then the newest. */
export function usable(servers: ModelServer[]): ModelServer[] {
  const rank = (s: ModelServer) => (s.state === "RUNNING" ? 0 : 1);
  return servers.filter((s) => s.can_use && !s.stopping && s.state !== "FAILED").sort((a, b) => rank(a) - rank(b) || b.created_at.localeCompare(a.created_at));
}

/** Where models come from: the hub, and the hosts it sends downloads to. */
export const MODEL_HOSTS = ["huggingface.co", "*.huggingface.co", "*.hf.co"];

/** What a computer must allow for a model: to run PyTorch jobs, to fetch the model and its packages. */
export interface ModelRights { run: boolean; download: boolean }

const PYTORCH = "ncompute/worker-pytorch:";

/** The rights some computer has to give, from the scheduler's words for why nothing can start. */
export const missingRights = (reason: string): ModelRights => ({
  run: new RegExp(`image ${PYTORCH}\\S* not in owner allow-list`).test(reason),
  download: /does not allow (network access|package installs)/.test(reason),
});

/** The rights this computer gives already. */
export function rightsOf(p: SharingPolicy): ModelRights {
  const w = p.workloads;
  return {
    run: w.allowed_images.some((i) => i.endsWith("*") && `${PYTORCH}any`.startsWith(i.slice(0, -1))),
    download: w.allow_network && (w.allow_package_installs ?? false),
  };
}

/**
 * The sharing settings with which this computer runs models, or fetches them for the group.
 * Network access that was off is opened to the model hub only; a list the owner already made
 * gets the hub added.
 */
export function giveRights(p: SharingPolicy, give: ModelRights): SharingPolicy {
  const workloads = { ...p.workloads };
  if (give.run && !rightsOf(p).run) workloads.allowed_images = [...workloads.allowed_images, `${PYTORCH}*`];
  if (give.download) {
    const list = workloads.egress_allow ?? [];
    workloads.egress_allow = !workloads.allow_network ? MODEL_HOSTS : list.length === 0 ? [] : [...new Set([...list, ...MODEL_HOSTS])];
    workloads.allow_network = true;
    workloads.allow_package_installs = true;
  }
  return { ...p, workloads };
}
