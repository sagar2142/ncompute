// Teaching a ready model from examples (AI → Train). Two jobs, as `ncompute teach` submits them:
// the model's download, if the group has no copy, and the training, whose result is a small
// add-on (the object `adapter`) that a model server uses together with the model.
import teachModel from "../../../../python/ncompute-sdk/src/ncompute/_finetune_model.py?raw";
import teamwork from "../../../../python/ncompute-sdk/src/ncompute/_team.py?raw";
import { copying } from "./explain";
import { CUDA_IMAGE, PYTORCH_CPU_IMAGE } from "./jobRuntimes";
import { modelNeeds, parametersOf, type ModelNeeds, type ServerStatus } from "./models";
import { downloadSpec, LORA, MODEL_PACKAGES, MODEL_PORT, serviceSpec } from "./services";
import type { DeviceView, JobSpec, JobView, PipelineRequest, RoomView, TaughtModel, TeachReport } from "./types";

const GiB = 1024 ** 3;
const MiB = 1024 ** 2;

export const EFFORTS = [
  { value: "quick", label: "Quick" },
  { value: "normal", label: "Normal" },
  { value: "thorough", label: "Thorough" },
] as const;
export type Effort = (typeof EFFORTS)[number]["value"];

export const validTaughtName = (name: string) => /^[A-Za-z0-9][A-Za-z0-9 ._-]{0,39}$/.test(name);

/** The most graphics memory one card of a computer shares, in MiB. */
const cardOf = (d: DeviceView) => Math.floor(Math.max(0, ...(d.capacity?.gpus.filter((g) => g.shared).map((g) => g.vram_bytes.contributed) ?? [])) / MiB);

/** The most graphics memory one online computer of the group shares (or the chosen one), in MiB. */
export function sharedVram(room: RoomView, device: string): number {
  return Math.max(0, ...room.devices.filter((d) => d.online && !d.revoked && (!device || d.id === device)).map(cardOf));
}

/** The online computers that share enough to teach this model, the largest card first. */
export function ableToTeach(room: RoomView, id: string, gpu: boolean, sizeBytes?: number): { device: DeviceView; vramMiB: number }[] {
  const least = teachNeeds(id, gpu, 0, sizeBytes);
  return room.devices.filter((d) => d.online && !d.revoked && (d.capacity?.memory_bytes.contributed ?? 0) >= least.memoryGiB * GiB)
    .map((device) => ({ device, vramMiB: cardOf(device) }))
    .filter((d) => least.vramMiB == null || d.vramMiB >= least.vramMiB)
    .sort((a, b) => b.vramMiB - a.vramMiB);
}

/** The least graphics memory a model takes in 4 bits with what it learns, in MiB. */
const leastVram = (parameters: number) => Math.ceil((parameters * 0.95 / MiB + 460) / 256) * 256;
const size = (id: string, bytes?: number) => parametersOf(id) ?? (bytes ? bytes / 2 : null) ?? 0.6e9;

/**
 * What a taught model takes to answer (`base`: the model it started from). Where no card has room
 * for all of it, it is held in 4 bits, as it was taught: slower, but it runs. `card`: the
 * person's choice, or null for what fits.
 */
export function taughtNeeds(base: string, sharedMiB: number, card: boolean | null, sizeBytes?: number): { gpu: boolean; needs: ModelNeeds } {
  const least = leastVram(size(base, sizeBytes));
  const gpu = card ?? sharedMiB >= least;
  const full = modelNeeds(base, gpu, sizeBytes);
  if (!gpu) return { gpu, needs: full };
  return { gpu, needs: { memoryGiB: TAUGHT_MEMORY_GIB, vramMiB: sharedMiB >= least && sharedMiB < full.vramMiB! ? least : full.vramMiB } };
}
/** Whether a taught model has to be held in 4 bits to answer in this much graphics memory. */
export const isSmall = (base: string, vramMiB: number | null, sizeBytes?: number) => vramMiB != null && vramMiB < modelNeeds(base, true, sizeBytes).vramMiB!;
/** On a card the model goes there piece by piece: the same for all sizes (1.5 GiB measured, and room). */
const TAUGHT_MEMORY_GIB = 3;

/**
 * The memory to teach a model (the same sums as `ncompute teach`). On a card: at least what the
 * model takes in 4 bits with its add-on (measured with 0.5B, 1.5B and 3B on an RTX 3050), and up
 * to what makes it faster, of what is shared.
 */
export function teachNeeds(id: string, gpu: boolean, sharedMiB: number, sizeBytes?: number): ModelNeeds {
  const parameters = size(id, sizeBytes);
  if (!gpu) return { memoryGiB: Math.ceil(((parameters * 4 * 1.2) / GiB + 2.5) * 2) / 2, vramMiB: null };
  const quarter = 256;
  const least = leastVram(parameters);
  const best = Math.ceil((parameters * 2.1 / MiB + 3 * 1024) / quarter) * quarter;
  return { memoryGiB: TAUGHT_MEMORY_GIB, vramMiB: Math.max(least, Math.min(best, Math.floor(sharedMiB / quarter) * quarter)) };
}

export interface TeachOptions {
  name: string;
  effort: Effort;
  vramMiB: number | null;
  cpu: number;
  memoryGiB: number;
  where: { placement: JobSpec["placement"] };
}

/** Other computers help a training over this port of its sandbox (_team.py). */
const TEAM_PORT = 8790;

/** The job that teaches (with `earlier` null and without examples, good for an estimate). */
export function teachSpec(model: string, o: TeachOptions, earlier: string | null): JobSpec {
  const spec: JobSpec = {
    ...serviceSpec({
      name: `Teach: ${o.name}`, image: o.vramMiB != null ? CUDA_IMAGE : PYTORCH_CPU_IMAGE, program: teachModel, modules: { ...LORA, "_team.py": teamwork },
      args: ["--base", model, "--name", o.name, "--effort", o.effort, "--threads", String(Math.max(1, Math.floor(o.cpu))),
        ...(o.vramMiB != null ? ["--vram", String(o.vramMiB)] : []), "--team", String(TEAM_PORT)],
      port: MODEL_PORT, share: "me", cpu: o.cpu, memoryGiB: o.memoryGiB, gpuMiB: o.vramMiB, where: o.where,
      packages: [MODEL_PACKAGES], objects: earlier ? [{ scope: earlier, name: "model" }] : [], outputs: true,
    }),
    team: { port: TEAM_PORT },
    checkpoint: { adapter: "pytorch", interval_seconds: 120, replicas: 2 },
    estimate: { class: "teach-model", reference_runtime_s: null, work_units: null, long_running: true },
  };
  delete spec.service;
  return spec;
}

/** `files`: the examples by name, base64 as everywhere. */
export function teachRequest(model: string, o: TeachOptions, earlier: string | null, files: Record<string, string>): PipelineRequest {
  return {
    name: `teach ${o.name}`,
    request_id: crypto.randomUUID(),
    steps: [
      ...(earlier ? [] : [{ key: "download", spec: downloadSpec(model), after: [], objects: [] }]),
      { key: "teach", spec: { ...teachSpec(model, o, earlier), project: { snapshot: null, entry: null } }, after: [],
        objects: earlier ? [] : [{ step: "download", name: "model" }], files },
    ],
  };
}

/**
 * The job that has another computer work with a training (ADR-0037): the same program, model and
 * examples. On any of the training's computers, or on `on` with the graphics memory it shares.
 * Null when the group host cannot share a training.
 */
export function helperSpec(training: Pick<JobView, "id" | "spec">, on?: { device: string; vramMiB: number }): JobSpec | null {
  const { after: _, ...spec } = training.spec;
  if (!spec.team || spec.team.helps) return null;
  const card = spec.resources.gpu && on ? Math.min(on.vramMiB, spec.resources.gpu.vram_bytes / MiB) : null;
  return {
    ...spec,
    name: spec.name.replace(/^Teach: /, "Help: "),
    command: [...spec.command, "--helps", ...(card ? ["--vram", String(card)] : [])],
    env: Object.fromEntries(Object.entries(spec.env).filter(([k]) => !k.startsWith("NC_"))),
    resources: card ? { ...spec.resources, gpu: { ...spec.resources.gpu, vram_bytes: card * MiB } } : spec.resources,
    placement: on ? { prefer_device: null, avoid_devices: [], pin_device: on.device, only_devices: [on.device] } : spec.placement,
    team: { port: spec.team.port, helps: training.id },
    checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
    estimate: { ...spec.estimate, class: "teach-helper" },
    collect_outputs: false,
  };
}

const ACTIVE = new Set(["SCHEDULED", "RUNNING", "CHECKPOINTING", "MIGRATING"]);

/** Where a training is, in words. */
export function taughtStatus(t: TaughtModel): ServerStatus {
  if (t.state === "SUCCEEDED") return { label: "Ready", tone: "ok" };
  if (t.state === "FAILED") return { label: "Failed", tone: "error", detail: t.error ?? undefined };
  if (ACTIVE.has(t.state)) {
    const c = copying(t.waiting_reason);
    if (c) return { label: `Copying ${Math.round(c.fraction * 100)}%`, tone: "busy", progress: c.fraction, detail: `${c.amount}, from another computer of the group.` };
    if (!t.progress) return { label: "Starting", tone: "busy" };
    return { label: `Training ${Math.round(t.progress.fraction * 100)}%`, tone: "busy", progress: t.progress.fraction, detail: t.progress.message ?? undefined };
  }
  const d = t.download;
  if (d && !["SUCCEEDED", "FAILED", "CANCELLED"].includes(d.state)) {
    if (ACTIVE.has(d.state)) return { label: d.progress ? `Downloading ${Math.round(d.progress.fraction * 100)}%` : "Downloading", tone: "busy", progress: d.progress?.fraction ?? 0, detail: d.progress?.message ?? undefined };
    return { label: "Waiting to download", tone: "wait", waiting: d.waiting_reason ?? undefined };
  }
  if (t.waiting_reason?.startsWith("Installing")) return { label: "Installing packages", tone: "busy", detail: `${t.waiting_reason}. This happens once per group.` };
  return { label: t.progress ? "Waiting to go on" : "Waiting to start", tone: "wait", waiting: t.waiting_reason ?? undefined };
}

/**
 * How well it learned, from the examples it never practised: how many it answers word for word
 * like them, else how many of their words it gets right. Null when none were kept aside.
 */
export function verdict(r: TeachReport | null): string | null {
  if (!r?.kept_aside || r.right_before == null || r.right_after == null) return null;
  const what = r.answers.some((a) => a.wanted) ? "questions" : "text";
  if (what === "questions" && r.exact) {
    return r.kept_aside === 1 ? "It answers the question it never practised exactly like your example."
      : `Of ${r.kept_aside} questions it never practised, it answers ${r.exact === r.kept_aside ? "all" : r.exact} exactly like your examples.`;
  }
  const pct = (n: number) => `${Math.round(n * 100)}%`;
  return `On ${what} it never practised, it gets ${pct(r.right_after)} of the words right (before: ${pct(r.right_before)}).`;
}

/** The other computers that worked on it, with the share of the work each did. */
export function helpedBy(r: TeachReport): string | null {
  const helpers = Object.entries(r.helpers ?? {});
  return helpers.length ? `${helpers.map(([name, share]) => `${name} did ${Math.round(share * 100)}%`).join(", ")} of the work` : null;
}
