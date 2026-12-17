import type { EstimateResponse } from "./estimate";
import type { Nearby } from "../components/NearbyGroups";
import type { AccountAuthRequest, AccountAuthResponse, AuditEntry, ConnectedAccount, DeviceView, EngineView, ImageView, JoinCodeResponse, HardwareInventory, JobMetrics, JobSpec, JobView, LocalTask, MigrationView, Notification, PeersResponse, PeerTrustResponse, RebalanceDecisionView, RoomView, SharingPolicy, StatusResponse, StoreStatus, TelemetryLatest, TelemetrySample } from "./types";
import type { BackupHostStatus, HostView, JobFileKind, JobHistoryItem, WorkspaceFiles } from "./types";
import type { GroupModels, PipelineRequest, PipelineView, ServiceForward, ServiceStatus } from "./types";

export class AgentError extends Error {
  constructor(
    public code: string,
    message: string,
    public status?: number,
  ) {
    super(message);
  }
}

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
export const isDesktop = inTauri;

async function desktopFile(command: string, args: Record<string, unknown> = {}): Promise<boolean> {
  const { invoke } = await import("@tauri-apps/api/core");
  try { return await invoke<boolean>(command, args); }
  catch (error) {
    const e = error as { message?: string };
    throw new Error(e.message ?? String(error));
  }
}
const previewToken = (() => {
  if (!import.meta.env.DEV || inTauri || typeof window === "undefined") return null;
  const token = new URLSearchParams(window.location.hash.slice(1)).get("agent-token");
  try {
    if (token) {
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
      sessionStorage.setItem("nc-dev-preview-token", token);
    }
    return sessionStorage.getItem("nc-dev-preview-token");
  } catch {
    return token;
  }
})();

/** What the development bridge asks for; nothing in the app. */
export const previewHeaders = (): Record<string, string> => (previewToken ? { "x-ncompute-preview-token": previewToken } : {});

/**
 * All calls go to the LOCAL agent. Inside Tauri, the Rust side adds the agent token
 * (ADR-0003); in a plain browser (vite dev) the dev-server bridge does.
 */
async function call<T>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T> {
  if (inTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    try {
      return await invoke<T>("agent_request", { method, path, body: body ?? null });
    } catch (e) {
      const err = e as { code?: string; message?: string; status?: number };
      throw new AgentError(err.code ?? "ERROR", err.message ?? String(e), err.status);
    }
  }
  const headers = new Headers(previewHeaders());
  if (body !== undefined) headers.set("content-type", "application/json");
  const r = await fetch(`/agent${path}`, {
    method,
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (r.status === 204) return undefined as T;
  const text = await r.text();
  const json = text ? JSON.parse(text) : undefined;
  if (!r.ok) throw new AgentError(json?.code ?? "HTTP", json?.message ?? r.statusText, r.status);
  return json as T;
}

export const api = {
  /** A job environment from a file of the release page. */
  importEnvironment: () => desktopFile("import_environment"),
  /** Download a job environment from the release page (the agent checks it). */
  getEnvironment: (reference: string) => call<void>("POST", "/v1/images/get", { reference }),
  saveJobFile: (job: string, object: string | null, index: number, name: string) => desktopFile("save_job_file", { job, object, index, name }),
  artifactFiles: (job: string, name: string) => call<import("./types").JobFileInfo[]>("GET", `/v1/jobs/${job}/artifacts/${name}/files`),
  /** Whether a join code is for the group host this computer is signed in to now (no network). */
  codeInfo: (join_code: string) => call<{ connected: boolean; current_host: boolean }>("POST", "/v1/onboard/code-info", { join_code }),
  checkGroup: (join_code: string) => call<{ host_reachable: boolean; engine_ready: boolean; found_on_network?: boolean }>("POST", "/v1/onboard/check", { join_code }),
  /** Group hosts announcing themselves on the local network (takes about 2.5 s). */
  nearbyGroups: () => call<Nearby[]>("GET", "/v1/discovery/nearby"),
  discovery: () => call<{ announce: boolean; announcing: boolean }>("GET", "/v1/discovery"),
  setDiscovery: (announce: boolean) => call<{ announce: boolean; announcing: boolean }>("PUT", "/v1/discovery", { announce }),
  backupGroup: (passphrase: string) => call<{ archive: string }>("POST", "/v1/onboard/backup", { passphrase }),
  restoreGroup: (passphrase: string, archive: string) => call<void>("POST", "/v1/onboard/restore", { passphrase, archive }),
  backupHost: () => call<BackupHostStatus>("GET", "/v1/backup-host"),
  takeOverHosting: () => call<void>("POST", "/v1/backup-host/take-over"),
  backupHostChoice: () => call<HostView>("GET", "/v1/backup-host/choice"),
  setBackupHost: (device_id: string | null) => call<HostView>("PUT", "/v1/backup-host/choice", { device_id }),
  datasets: (room: string) => call<import("./types").Dataset[]>("GET", `/v1/rooms/${room}/datasets`),
  prepareDataset: (room: string, id: string, name: string, files: import("./types").DatasetFile[]) =>
    call<string[]>("POST", `/v1/rooms/${room}/datasets`, { id, name, files }),
  uploadDatasetChunk: (room: string, id: string, hash: string, data: string) =>
    call<void>("POST", `/v1/rooms/${room}/datasets/${id}/chunks/${hash}`, { data }),
  publishDataset: (room: string, id: string) => call<void>("POST", `/v1/rooms/${room}/datasets/${id}/publish`, {}),
  removeDataset: (room: string, id: string) => call<void>("DELETE", `/v1/rooms/${room}/datasets/${id}`),
  automations: (room: string) => call<import("./types").Automation[]>("GET", `/v1/rooms/${room}/automations`),
  schedule: (room: string, plan: import("./types").AutomationDraft) =>
    call<import("./types").Automation>("POST", `/v1/rooms/${room}/automations`, plan),
  startTraining: (room: string, run: { id: string; spec: JobSpec; workers: string[]; rounds: number }) =>
    call<import("./types").Automation>("POST", `/v1/rooms/${room}/training`, run),
  resumeTraining: (room: string, id: string) => call<void>("POST", `/v1/rooms/${room}/training/${id}/resume`, {}),
  runSchedule: (room: string, id: string) => call<void>("POST", `/v1/rooms/${room}/automations/${id}/run`, {}),
  removeSchedule: (room: string, id: string) => call<void>("DELETE", `/v1/rooms/${room}/automations/${id}`),
  status: () => call<StatusResponse>("GET", "/v1/status"),
  hardware: () => call<{ inventory: HardwareInventory }>("GET", "/v1/hardware").then((r) => r.inventory),
  latest: () => call<TelemetryLatest>("GET", "/v1/telemetry/latest"),
  history: (seconds: number) =>
    call<{ samples: TelemetrySample[] }>("GET", `/v1/telemetry/history?seconds=${seconds}`).then((r) => r.samples),
  notifications: () => call<Notification[]>("GET", "/v1/notifications"),
  sharing: () => call<SharingPolicy>("GET", "/v1/sharing"),
  saveSharing: (p: SharingPolicy) => call<SharingPolicy>("PUT", "/v1/sharing", p),
  emergencyStop: () => call<{ stopped_workloads: number; sharing_disabled: boolean }>("POST", "/v1/emergency-stop"),
  audit: () => call<AuditEntry[]>("GET", "/v1/audit"),
  signIn: (req: { control_plane_url: string; email: string; password: string; create_account: boolean; display_name?: string }) =>
    call<{ device_id: string; account_email: string }>("POST", "/v1/account/sign-in", req),
  signOut: () => call<void>("POST", "/v1/account/sign-out"),
  connectedAccount: () => call<ConnectedAccount | null>("GET", "/v1/account/connection"),
  connectAccount: (email: string, password: string) =>
    call<void>("POST", "/v1/account/connection", { email, password }),
  disconnectAccount: () => call<void>("DELETE", "/v1/account/connection"),
  auth: (req: AccountAuthRequest) => call<AccountAuthResponse>("POST", "/v1/account/auth", req),
  claimAccount: (req: { email: string; display_name: string; password: string }) => call<{ email: string; display_name: string }>("POST", "/v1/account/claim", req),
  changePassword: (current_password: string, new_password: string) => call<void>("POST", "/v1/account/password", { current_password, new_password }),
  devices: () => call<DeviceView[]>("GET", "/v1/devices"),
  rooms: () => call<RoomView[]>("GET", "/v1/rooms"),
  createRoom: (name: string) => call<RoomView>("POST", "/v1/rooms", { name }),
  joinRoom: (invite_code: string) => call<RoomView>("POST", "/v1/rooms/join", { invite_code }),
  invite: (roomId: string) => call<{ code: string; expires_at: string }>("POST", `/v1/rooms/${roomId}/invites`),
  shareThisDevice: (roomId: string) => call<RoomView>("POST", `/v1/rooms/${roomId}/share-this-device`),
  removeFromRoom: (roomId: string, deviceId: string) => call<RoomView>("DELETE", `/v1/rooms/${roomId}/devices/${deviceId}`),
  removeMember: (roomId: string, accountId: string) => call<void>("DELETE", `/v1/rooms/${roomId}/members/${accountId}`),
  peers: () => call<PeersResponse>("GET", "/v1/peers"),
  jobs: (roomId: string) => call<JobView[]>("GET", `/v1/rooms/${roomId}/jobs`),
  job: (id: string) => call<JobView>("GET", `/v1/jobs/${id}`),
  submitJob: (roomId: string, spec: JobSpec) => call<JobView>("POST", `/v1/rooms/${roomId}/jobs`, spec),
  /** Dry-run placement: where the job would run and roughly how long it takes. Submits nothing. */
  estimateJob: (roomId: string, spec: JobSpec) => call<EstimateResponse>("POST", `/v1/rooms/${roomId}/jobs/estimate`, spec),
  submitWorkspace: (roomId: string, spec: JobSpec, files: Record<string, string>, request_id: string) =>
    call<JobView>("POST", `/v1/rooms/${roomId}/workspace-jobs`, { spec, files, request_id }),
  jobHistory: (roomId: string, before?: string) =>
    call<JobHistoryItem[]>("GET", `/v1/rooms/${roomId}/job-history?limit=31${before ? `&before=${before}` : ""}`),
  /** Jobs in the PyTorch environments, newest first (nothing from a group host that cannot tell); taught models have their own list. */
  pytorchJobs: (roomId: string) =>
    call<JobHistoryItem[]>("GET", `/v1/rooms/${roomId}/job-history?limit=12&pytorch=true`).then((jobs) => jobs.filter((j) => j.image?.includes("/worker-pytorch") && !j.name.startsWith("Teach: "))),
  models: (roomId: string) => call<GroupModels>("GET", `/v1/rooms/${roomId}/models`),
  removeModel: (roomId: string, download: string) => call<void>("DELETE", `/v1/rooms/${roomId}/models/${download}`),
  workspaceFiles: (jobId: string) => call<WorkspaceFiles>("GET", `/v1/jobs/${jobId}/files`),
  jobMetrics: (jobId: string) => call<JobMetrics>("GET", `/v1/jobs/${jobId}/metrics`),
  workspaceDownload: (jobId: string, kind: JobFileKind, index: number) =>
    call<{ path: string; data: string }>("GET", `/v1/jobs/${jobId}/files/${kind}/${index}`),
  cancelJob: (id: string) => call<JobView>("POST", `/v1/jobs/${id}/cancel`),
  /** Service jobs: stop and keep the files (its outputs are collected, like a finished job's). */
  stopService: (id: string) => call<JobView>("POST", `/v1/jobs/${id}/stop`),
  serviceStatus: (id: string) => call<ServiceStatus>("GET", `/v1/jobs/${id}/service`),
  /** Forward a port of this computer to the service (0: any free one). */
  openService: (id: string, port = 0) => call<ServiceForward>("POST", `/v1/jobs/${id}/service/open`, { port }),
  closeService: (id: string) => call<{ closed: boolean }>("DELETE", `/v1/jobs/${id}/service/open`),
  submitPipeline: (roomId: string, body: PipelineRequest) => call<PipelineView>("POST", `/v1/rooms/${roomId}/pipelines`, body),
  localTasks: () => call<LocalTask[]>("GET", "/v1/workloads/local"),
  migrate: (jobId: string, dest: string | null) => call<MigrationView>("POST", `/v1/jobs/${jobId}/migrate`, { dest_device: dest, reason: "manual (desktop)" }),
  migrations: (roomId: string) => call<MigrationView[]>("GET", `/v1/rooms/${roomId}/migrations`),
  rebalance: (roomId: string) => call<RebalanceDecisionView[]>("GET", `/v1/rooms/${roomId}/rebalance`),
  pingPeer: (deviceId: string) => call<{ rtt_ms: number }>("POST", `/v1/peers/${deviceId}/ping`),
  storage: () => call<StoreStatus>("GET", "/v1/storage"),
  peerTrust: () => call<PeerTrustResponse>("GET", "/v1/peers/trust"),
  verifyPeer: (deviceId: string, fingerprint: string) => call<{ verified: boolean; code: string }>("POST", `/v1/peers/${deviceId}/verify`, { fingerprint }),
  engine: () => call<EngineView>("GET", "/v1/engine"),
  enableWsl: () => call<void>("POST", "/v1/engine/enable-wsl"),
  restartEngine: () => call<void>("POST", "/v1/engine/restart"),
  removeEngine: () => call<{ removed: boolean; stopped_workloads: number }>("POST", "/v1/engine/remove"),
  images: () => call<ImageView[]>("GET", "/v1/images"),
  joinWithCode: (join_code: string, display_name: string, share_gpu: boolean) => call<RoomView>("POST", "/v1/onboard/join", { join_code, display_name, share_gpu }),
  hostGroup: (group_name: string, display_name: string) => call<JoinCodeResponse>("POST", "/v1/onboard/host", { group_name, display_name }),
  resumeHost: () => call<void>("POST", "/v1/onboard/resume-host"),
  joinCode: (roomId: string) => call<JoinCodeResponse>("POST", `/v1/rooms/${roomId}/join-code`),
};

/** Open a service's local address (http://127.0.0.1:<port>/…) in the browser. */
export async function openLocalUrl(url: string): Promise<void> {
  if (!inTauri) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  const { invoke } = await import("@tauri-apps/api/core");
  try { await invoke("open_local_url", { url }); }
  catch (error) {
    const e = error as { message?: string };
    throw new Error(e.message ?? String(error));
  }
}

/** Measures real round-trip latency of the local API from the UI (Performance page). */
export async function timedStatus(): Promise<{ ms: number; status: StatusResponse }> {
  const t0 = performance.now();
  const status = await api.status();
  return { ms: performance.now() - t0, status };
}
