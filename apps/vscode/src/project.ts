// What the `ncompute run` command does, for the editor: the files of a script or project
// folder, the job settings, and the job's log. Kept free of the vscode module so it can be
// tested on its own; the rules are the Python SDK's (ncompute/cli.py), so a folder runs the
// same way from the terminal and from the editor.
import { lstat, readdir, readFile } from "node:fs/promises";
import { basename, join, relative, resolve, sep } from "node:path";

export class UsageError extends Error {}

export const CPU_IMAGE = "ncompute/worker-python:3.12-cpu";
export const PYTORCH_CPU_IMAGE = "ncompute/worker-pytorch:2.14.1-cpu";
export const GPU_IMAGE = "ncompute/worker-pytorch:2.14.1-cu130";
export const NODE_IMAGE = "ncompute/worker-node:26";
export type Runtime = "python" | "pytorch" | "cuda" | "node" | "bash";
export const RUNTIMES: Record<Runtime, { image: string; exts: string[] }> = {
  python: { image: CPU_IMAGE, exts: [".py"] },
  pytorch: { image: PYTORCH_CPU_IMAGE, exts: [".py"] },
  cuda: { image: GPU_IMAGE, exts: [".py"] },
  node: { image: NODE_IMAGE, exts: [".js", ".mjs", ".cjs"] },
  bash: { image: CPU_IMAGE, exts: [".sh"] },
};
export const ENTRY_NAMES = ["main.py", "train.py", "run.py", "app.py", "main.mjs", "index.mjs", "index.js", "main.js", "run.sh", "main.sh"];
export const TERMINAL = new Set(["SUCCEEDED", "FAILED", "CANCELLED"]);
export const PROJECT_DIR = "/nc/in/project";
export const MAX_FILES = 512;
export const MAX_FILE_BYTES = 8 * 1024 * 1024;
export const MAX_REQUEST_BYTES = 15 * 1024 * 1024;

const IGNORED_DIRS = new Set([".git", ".svn", ".hg", ".ssh", ".aws", ".codex", ".venv", "venv", "node_modules", "__pycache__"]);
const SECRET_FILE = /\.(?:pem|key|pfx|p12)$/i;
const ENV_FILE = /^\.env(?:\.|$)/i;

// ------------------------------------------------------------------ the agent's answers

export interface Device { id: string; name: string; revoked?: boolean; online?: boolean }
export interface Group { id: string; name: string; devices?: Device[] }
export interface Progress { fraction: number; message?: string | null }
export interface Execution { device_name: string }
export interface JobView {
  id: string;
  name: string;
  state: string;
  parent_id?: string | null;
  lease_holder_name?: string | null;
  waiting_reason?: string | null;
  progress?: Progress | null;
  error?: string | null;
  result?: unknown;
  log_tail?: string[];
  executions?: Execution[];
  created_at?: string;
  stopping?: boolean;
  spec: { env?: Record<string, string>; service?: { port: number; share: string } | null; [k: string]: unknown };
  objects?: { name: string; holders?: unknown[]; size_bytes?: number }[];
}
export type JobSpec = Record<string, unknown>;

// ------------------------------------------------------------------ files

/** Python's fnmatch: `*` (any text, `/` too), `?`, `[seq]`, `[!seq]`. */
export function fnmatch(name: string, pattern: string, ignoreCase = process.platform === "win32"): boolean {
  let re = "";
  for (let i = 0; i < pattern.length; i++) {
    const c = pattern[i] ?? "";
    if (c === "*") re += ".*";
    else if (c === "?") re += ".";
    else if (c === "[") {
      const end = pattern.indexOf("]", i + 2);
      if (end < 0) {
        re += "\\[";
        continue;
      }
      let body = pattern.slice(i + 1, end).replace(/\\/g, "\\\\");
      if (body.startsWith("!")) body = `^${body.slice(1)}`;
      re += `[${body}]`;
      i = end;
    } else re += c.replace(/[.+^${}()|\\/]/g, "\\$&");
  }
  return new RegExp(`^${re}$`, ignoreCase ? "is" : "s").test(name);
}

export function excluded(rel: string, patterns: string[]): boolean {
  const parts = rel.split("/");
  if (parts.some((p) => IGNORED_DIRS.has(p.toLowerCase()) || ENV_FILE.test(p)) || SECRET_FILE.test(rel)) return true;
  return patterns.some((pat) => fnmatch(rel, pat) || parts.some((p) => fnmatch(p, pat)));
}

/** The files of a project folder (or one script) by portable path, and how many were left out. */
export async function collectFiles(target: string, patterns: string[] = []): Promise<{ files: Map<string, Buffer>; skipped: number }> {
  const files = new Map<string, Buffer>();
  let st;
  try {
    st = await lstat(target);
  } catch {
    throw new UsageError(`${target} is not a file or folder`);
  }
  if (st.isFile()) {
    if (st.size > MAX_FILE_BYTES) throw new UsageError(`${basename(target)} is larger than 8 MiB.`);
    files.set(basename(target), await readFile(target));
    return { files, skipped: 0 };
  }
  if (!st.isDirectory()) throw new UsageError(`${target} is not a file or folder`);
  let skipped = 0;
  const walk = async (dir: string): Promise<void> => {
    const entries = (await readdir(dir, { withFileTypes: true })).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    for (const e of entries) {
      const full = join(dir, e.name);
      const rel = relative(target, full).split(sep).join("/");
      if (excluded(rel, patterns) || e.isSymbolicLink()) {
        skipped++;
        continue;
      }
      if (e.isDirectory()) {
        await walk(full);
        continue;
      }
      if (!e.isFile()) {
        skipped++;
        continue;
      }
      const size = (await lstat(full)).size;
      if (size > MAX_FILE_BYTES) {
        throw new UsageError(`${rel} is larger than 8 MiB. Leave it out with the ncompute.exclude setting or share it as a dataset.`);
      }
      files.set(rel, await readFile(full));
      if (files.size > MAX_FILES) throw new UsageError(`${basename(target)} has more than ${MAX_FILES} files. Leave some out with the ncompute.exclude setting.`);
    }
  };
  await walk(target);
  if (files.size === 0) throw new UsageError(`${basename(target)} has no files to send`);
  return { files, skipped };
}

/** main.py and similar names first, else the only script at the top of the folder (else null: ask). */
export function defaultEntry(paths: string[]): string | null {
  const lower = new Map(paths.map((p) => [p.toLowerCase(), p]));
  for (const name of ENTRY_NAMES) {
    const hit = lower.get(name);
    if (hit) return hit;
  }
  const scripts = topScripts(paths);
  return scripts.length === 1 ? (scripts[0] ?? null) : null;
}

/** Scripts at the top of a folder: what can be its entry. */
export function topScripts(paths: string[]): string[] {
  const exts = Object.values(RUNTIMES).flatMap((r) => r.exts);
  return paths.filter((p) => !p.includes("/") && exts.some((e) => p.endsWith(e)));
}

export function runtimeFor(entry: string, gpu = false): Runtime {
  for (const name of [...(gpu ? (["cuda", "python"] as const) : (["python"] as const)), "node", "bash"] as Runtime[]) {
    if (RUNTIMES[name].exts.some((e) => entry.endsWith(e))) return name;
  }
  throw new UsageError(`Cannot run ${entry}: use a .py, .js, .mjs, .cjs or .sh script`);
}

const UNITS: Record<string, number> = { "": 1, b: 1, k: 1e3, kb: 1e3, m: 1e6, mb: 1e6, g: 1e9, gb: 1e9, kib: 1024, mib: 1024 ** 2, gib: 1024 ** 3 };

export function parseBytes(value: string | number): number {
  if (typeof value === "number") return value;
  const m = /^\s*([\d.]+)\s*([a-zA-Z]*)\s*$/.exec(value);
  const unit = m ? UNITS[(m[2] ?? "").toLowerCase()] : undefined;
  if (!m || !unit || Number.isNaN(Number(m[1]))) throw new UsageError(`Memory must be like "2 GiB", not ${JSON.stringify(value)}`);
  return Math.floor(Number(m[1]) * unit);
}

/** The job's packages (installed once for the group): the folder's requirements.txt (Python,
 * Bash) or package.json (Node.js), as `ncompute run` does. */
export function packagesFor(runtime: Runtime, isFolder: boolean, files: Map<string, Buffer>): { packages: { kind: string; manifest: string; lock?: string } | null; source: string } {
  if (!isFolder) return { packages: null, source: "" };
  const kind = runtime === "node" ? "node" : "python";
  const manifest = kind === "node" ? "package.json" : "requirements.txt";
  const text = files.get(manifest)?.toString("utf8");
  if (text === undefined) return { packages: null, source: "" };
  if (kind === "node") {
    let deps: Record<string, unknown> = {};
    try {
      deps = (JSON.parse(text || "{}") as { dependencies?: Record<string, unknown> }).dependencies ?? {};
    } catch {
      throw new UsageError("package.json is not valid JSON");
    }
    if (Object.keys(deps).length === 0) return { packages: null, source: "" };
  }
  const lock = kind === "node" ? files.get("package-lock.json")?.toString("utf8") : undefined;
  return {
    packages: { kind, manifest: text.replace(/\r\n/g, "\n"), ...(lock === undefined ? {} : { lock: lock.replace(/\r\n/g, "\n") }) },
    source: manifest,
  };
}

export interface Placement { prefer_device: string | null; avoid_devices: string[]; pin_device: string | null; only_devices?: string[] }

/** Any computer, or only the named ones (by name, case-insensitive, or id). */
export function placement(group: Group, computers: string[]): Placement {
  if (computers.length === 0) return { prefer_device: null, avoid_devices: [], pin_device: null };
  const members = (group.devices ?? []).filter((d) => !d.revoked);
  const chosen: string[] = [];
  for (const want of computers) {
    const match = members.filter((d) => want === d.id || want.toLowerCase() === (d.name ?? "").toLowerCase());
    if (match.length > 1) {
      // Never guess: the computers can belong to different people.
      const ids = match.map((d) => `${d.id} (${d.online ? "online" : "offline"})`).join(", ");
      throw new UsageError(`More than one computer named "${want}" in ${group.name}. Use the id of the one you mean: ${ids}`);
    }
    const id = match[0]?.id;
    if (!id) {
      const names = members.map((d) => d.name || d.id).join(", ") || "none";
      throw new UsageError(`No computer named "${want}" in ${group.name}. Its computers: ${names}`);
    }
    if (!chosen.includes(id)) chosen.push(id);
  }
  return {
    prefer_device: null,
    only_devices: chosen,
    pin_device: chosen.length === 1 ? (chosen[0] ?? null) : null,
    avoid_devices: members.filter((d) => !chosen.includes(d.id)).map((d) => d.id),
  };
}

export function buildSpec(o: {
  name: string; entry: string; runtime: Runtime; args?: string[]; cpu: number; memory: string | number;
  env?: Record<string, string>; placement: Placement; packages?: object | null; retries?: number;
}): JobSpec {
  const bash = o.runtime === "bash";
  return {
    name: o.name,
    image: RUNTIMES[o.runtime].image,
    command: bash ? ["bash", `${PROJECT_DIR}/${o.entry}`, ...(o.args ?? [])] : [...(o.args ?? [])],
    env: o.env ?? {},
    resources: {
      cpu_millicores: Math.max(100, Math.round(o.cpu * 1000)),
      memory_bytes: parseBytes(o.memory),
      storage_bytes: 0,
      gpu: o.runtime === "cuda" ? { vram_bytes: 512 * 1024 ** 2 } : null,
    },
    checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
    inputs: [],
    mode: "AUTO",
    placement: o.placement,
    estimate: { class: `vscode-${o.runtime}`, reference_runtime_s: null, work_units: null, long_running: false },
    max_retries: o.retries ?? 2,
    network: false,
    partitions: null,
    inline_files: {},
    project: { snapshot: null, entry: bash ? null : o.entry },
    collect_outputs: true,
    ...(o.packages ? { packages: o.packages } : {}),
  };
}

/** The request body for POST /v1/rooms/{id}/workspace-jobs (files base64-encoded). */
export function workspaceRequest(spec: JobSpec, files: Map<string, Buffer>, requestId: string): object {
  const encoded: Record<string, string> = {};
  let size = 0;
  for (const [path, data] of files) {
    const b64 = data.toString("base64");
    encoded[path] = b64;
    size += path.length + b64.length;
  }
  if (size > MAX_REQUEST_BYTES) {
    throw new UsageError("The files add up to more than about 11 MiB. Leave some out with the ncompute.exclude setting, or share large data as a dataset in the app.");
  }
  return { spec, files: encoded, request_id: requestId };
}

// ------------------------------------------------------------------ the job's log

/** Lines of `tail` (the job's latest log lines) after the ones already shown. */
export function newLines(seen: string[], tail: string[]): string[] {
  for (let k = Math.min(seen.length, tail.length); k > 0; k--) {
    let same = true;
    for (let i = 0; i < k; i++) {
      if (seen[seen.length - k + i] !== tail[i]) {
        same = false;
        break;
      }
    }
    if (same) return tail.slice(k);
  }
  return tail;
}

/** A log line as the user should read it; null for events that are not for reading. */
export function readable(line: string): string | null {
  if (line.startsWith("[stderr] ")) return line.slice(9);
  if (line.startsWith("[event] ")) {
    let event: { event?: string; message?: unknown } = {};
    try {
      event = JSON.parse(line.slice(8));
    } catch {
      /* shown as it is */
    }
    if (event.event === "progress" || event.event === "result" || event.event === "checkpoint_ready" || event.event === "metric") return null;
    if (event.event === "log") return String(event.message ?? "");
  }
  return line;
}

/** The eight characters shown for a job, as `ncompute jobs` shows them: job IDs are ordered by
 * time, so jobs started in the same minute share their first characters but not their end. */
export function shortId(id: string): string {
  return id.replace(/-/g, "").slice(-8);
}

/** Where the job runs, or ran last (a finished job holds no lease). */
export function computerOf(job: JobView): string | null {
  return job.lease_holder_name || job.executions?.at(-1)?.device_name || null;
}

export function describe(job: JobView, progress = true): string {
  const where = computerOf(job);
  if ((job.state === "PENDING" || job.state === "SCHEDULED") && job.waiting_reason) return `Waiting: ${job.waiting_reason}`;
  if (job.state === "RUNNING") {
    if (job.stopping) return "Stopping…";
    // Before the program starts: "Copying model: 1.2 GB of 3.1 GB (38%)".
    const copy = job.waiting_reason?.match(/^Copying (.+): (.+) \((\d+)%\)$/);
    if (copy) return `Copying ${copy[1]} to ${where ?? "the computer"}${progress ? `: ${copy[2]} (${copy[3]}%)` : ""}`;
    const f = job.progress?.fraction;
    const done = progress && f ? ` (${Math.round(f * 100)}%)` : "";
    return where ? `Running on ${where}${done}` : `Running${done}`;
  }
  if (job.state === "FAILED") return `Failed: ${job.error || "failed"}`;
  const s = job.state.charAt(0) + job.state.slice(1).toLowerCase().replace(/_/g, " ");
  return s + (where && job.state !== "CANCELLED" ? ` on ${where}` : "");
}

/** A function's or cell's {"value": …}, else the result as written. */
export function unwrap(result: unknown): unknown {
  if (result && typeof result === "object" && !Array.isArray(result)) {
    const keys = Object.keys(result);
    if (keys.length === 1 && keys[0] === "value") return (result as { value: unknown }).value;
  }
  return result;
}

/** A job's output file's place under `root`, refusing paths that would leave it. */
export function safeTarget(root: string, rel: string): string {
  const parts = rel.replace(/\\/g, "/").split("/");
  if (!rel || rel.startsWith("/") || parts.some((p) => p === "" || p === "." || p === ".." || p.includes(":"))) {
    throw new UsageError(`Refusing the output path ${JSON.stringify(rel)}`);
  }
  const target = resolve(root, ...parts);
  const base = resolve(root);
  if (!target.startsWith(base + sep)) throw new UsageError(`Refusing the output path ${JSON.stringify(rel)}`);
  return target;
}
