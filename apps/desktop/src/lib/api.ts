import type {
  AuditEntry,
  DeviceView,
  HardwareInventory,
  JobSpec,
  JobView,
  LocalTask,
  MigrationView,
  RebalanceDecisionView,
  Notification,
  PeersResponse,
  RoomView,
  SharingPolicy,
  StatusResponse,
  TelemetryLatest,
  TelemetrySample,
} from "./types";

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
  const r = await fetch(`/agent${path}`, {
    method,
    headers: body !== undefined ? { "content-type": "application/json" } : undefined,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (r.status === 204) return undefined as T;
  const text = await r.text();
  const json = text ? JSON.parse(text) : undefined;
  if (!r.ok) throw new AgentError(json?.code ?? "HTTP", json?.message ?? r.statusText, r.status);
  return json as T;
}

export const api = {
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
  devices: () => call<DeviceView[]>("GET", "/v1/devices"),
  rooms: () => call<RoomView[]>("GET", "/v1/rooms"),
  createRoom: (name: string) => call<RoomView>("POST", "/v1/rooms", { name }),
  joinRoom: (invite_code: string) => call<RoomView>("POST", "/v1/rooms/join", { invite_code }),
  invite: (roomId: string) => call<{ code: string; expires_at: string }>("POST", `/v1/rooms/${roomId}/invites`),
  shareThisDevice: (roomId: string) => call<RoomView>("POST", `/v1/rooms/${roomId}/share-this-device`),
  removeFromRoom: (roomId: string, deviceId: string) => call<RoomView>("DELETE", `/v1/rooms/${roomId}/devices/${deviceId}`),
  peers: () => call<PeersResponse>("GET", "/v1/peers"),
  jobs: (roomId: string) => call<JobView[]>("GET", `/v1/rooms/${roomId}/jobs`),
  job: (id: string) => call<JobView>("GET", `/v1/jobs/${id}`),
  submitJob: (roomId: string, spec: JobSpec) => call<JobView>("POST", `/v1/rooms/${roomId}/jobs`, spec),
  cancelJob: (id: string) => call<JobView>("POST", `/v1/jobs/${id}/cancel`),
  localTasks: () => call<LocalTask[]>("GET", "/v1/workloads/local"),
  migrate: (jobId: string, dest: string | null) => call<MigrationView>("POST", `/v1/jobs/${jobId}/migrate`, { dest_device: dest, reason: "manual (desktop)" }),
  migrations: (roomId: string) => call<MigrationView[]>("GET", `/v1/rooms/${roomId}/migrations`),
  rebalance: (roomId: string) => call<RebalanceDecisionView[]>("GET", `/v1/rooms/${roomId}/rebalance`),
  pingPeer: (deviceId: string) => call<{ rtt_ms: number }>("POST", `/v1/peers/${deviceId}/ping`),
};

/** Measures real round-trip latency of the local API from the UI (Performance page). */
export async function timedStatus(): Promise<{ ms: number; status: StatusResponse }> {
  const t0 = performance.now();
  const status = await api.status();
  return { ms: performance.now() - t0, status };
}
