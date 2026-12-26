// TypeScript mirror of nc-core / nc-api JSON shapes. Keep in sync with
// crates/nc-core/src/{hardware,health,resources,policy}.rs and crates/nc-api/src/*.rs.

export type HealthState = "HEALTHY" | "WARM" | "THROTTLING" | "UNAVAILABLE" | "CRITICAL";
export type Confidence = "none" | "low" | "medium" | "high";
export type Severity = "info" | "warning" | "critical";

export interface SensorStatus {
  available: boolean;
  source: string | null;
  note: string | null;
}

export interface GpuThermalLimits {
  slowdown_c: number | null;
  shutdown_c: number | null;
  target_c: number | null;
  max_operating_c: number | null;
}

export interface GpuInfo {
  index: number;
  uuid: string;
  name: string;
  vendor: "nvidia";
  vram_total_bytes: number;
  compute_capability: { major: number; minor: number } | null;
  driver_version: string | null;
  cuda_driver_version: string | null;
  pci_bus_id: string | null;
  power_limit_w: number | null;
  thermal_limits: GpuThermalLimits;
  max_graphics_clock_mhz: number | null;
  max_memory_clock_mhz: number | null;
  fan_count: number | null;
}

export interface HardwareInventory {
  collected_at: string;
  os: { family: string; name: string; version: string | null; kernel: string | null; arch: string; hostname: string | null };
  cpu: { brand: string; vendor: string; physical_cores: number | null; logical_cores: number; base_mhz: number | null };
  memory: { total_bytes: number; swap_total_bytes: number };
  gpus: GpuInfo[];
  disks: { mount_point: string; file_system: string; total_bytes: number; available_bytes: number; removable: boolean; kind: string }[];
  power: { has_battery: boolean };
  sensors: Record<
    "cpu_utilization" | "cpu_frequency" | "cpu_throttle" | "cpu_temperature" | "cpu_power" | "gpu" | "battery",
    SensorStatus
  >;
}

export interface GpuSample {
  index: number;
  uuid: string;
  utilization_pct: number | null;
  memory_utilization_pct: number | null;
  vram_used_bytes: number | null;
  vram_total_bytes: number | null;
  temperature_c: number | null;
  graphics_clock_mhz: number | null;
  sm_clock_mhz: number | null;
  memory_clock_mhz: number | null;
  power_w: number | null;
  power_limit_w: number | null;
  fan_pct: number | null;
  pstate: number | null;
  throttle_reasons: string[];
  error: string | null;
}

export interface TelemetrySample {
  seq: number;
  at: string;
  interval_ms: number;
  sampler_lag_ms: number;
  cpu: {
    utilization_pct: number;
    per_core_pct: number[];
    effective_mhz: number | null;
    performance_limit_pct: number | null;
    temperature_c: number | null;
    temperature_source: string | null;
    temperature_crit_c: number | null;
    power_w: number | null;
    throttle_events: number | null;
    load_avg_1m: number | null;
  };
  memory: { total_bytes: number; used_bytes: number; available_bytes: number; swap_total_bytes: number; swap_used_bytes: number };
  gpus: GpuSample[];
  power: { battery_present: boolean; on_ac: boolean | null; battery_pct: number | null; battery_saver: boolean | null };
  thermal_zones: { name: string; temperature_c: number; passive_limit_pct: number | null }[];
  storage: { data_volume_total_bytes: number; data_volume_available_bytes: number };
  agent: { cpu_pct: number; rss_bytes: number };
  simulated_fields?: string[];
}

export type Subsystem =
  | { kind: "cpu" }
  | { kind: "gpu"; index: number; uuid: string }
  | { kind: "memory" }
  | { kind: "power" }
  | { kind: "agent" };

export interface SubsystemHealth {
  subsystem: Subsystem;
  state: HealthState;
  confidence: Confidence;
  raw_state: HealthState;
  since: string;
  reasons: string[];
  metric: number | null;
  limits: { warm_c: number; throttling_c: number; critical_c: number; basis: string } | null;
  seconds_to_critical: number | null;
}

export interface AdmissionPolicy {
  allow_new_work: boolean;
  max_fraction_of_contribution: number;
  only_checkpointable: boolean;
  max_new_job_minutes: number | null;
  concurrency_reduction: number;
  blocked_gpus: number[];
}

export interface HealthReport {
  at: string;
  overall: HealthState;
  overall_confidence: Confidence;
  subsystems: SubsystemHealth[];
  admission: AdmissionPolicy;
}

export interface Layers {
  physical: number;
  available: number;
  contributed: number;
  reserved: number;
  utilized: number;
}

export interface GpuCapacity {
  index: number;
  uuid: string;
  name: string;
  shared: boolean;
  slot: Layers;
  vram_bytes: Layers;
  compute_capability?: GpuInfo["compute_capability"];
  cuda_driver_version?: string | null;
}

export interface CapacityView {
  cpu_millicores: Layers;
  memory_bytes: Layers;
  storage_bytes: Layers;
  gpus: GpuCapacity[];
}

export interface TelemetryLatest {
  sample: TelemetrySample;
  health: HealthReport;
  capacity: CapacityView;
}

export interface AvailabilityWindow {
  days: number[];
  start_minute: number;
  end_minute: number;
}

export interface SharingPolicy {
  version: number;
  enabled: boolean;
  cpu: { max_cores: number; max_utilization_pct: number };
  memory: { max_bytes: number };
  gpus: { uuid: string; shared: boolean; max_vram_bytes: number; max_power_w: number | null }[];
  storage: { max_bytes: number };
  network: { max_upload_mbps: number | null; allow_relay: boolean; require_verified_peers?: boolean };
  thermal: { max_cpu_temp_c: number | null; max_gpu_temp_c: number | null };
  power: { allow_on_battery: boolean; min_battery_pct: number; keep_awake?: boolean };
  availability: {
    windows: AvailabilityWindow[];
    /** Game mode: hold back shared work while a full-screen app runs. */
    pause_while_fullscreen: boolean;
    /** Share only after this many minutes without keyboard or mouse input; null = always. */
    idle_minutes: number | null;
  };
  workloads: { allow_gpu: boolean; allow_network: boolean; allowed_images: string[]; egress_allow: string[]; allow_package_installs?: boolean };
}

export interface StatusResponse {
  agent_version: string;
  protocol_version: string;
  device_name: string;
  device_id: string | null;
  fingerprint: string;
  /** "tpm" (in the TPM, not exportable), "dpapi" (encrypted for this Windows account) or "file". Older agents: absent. */
  key_storage?: string;
  started_at: string;
  uptime_s: number;
  control_plane: {
    url: string | null;
    signed_in_as: string | null;
    registered: boolean;
    connected: boolean;
    last_heartbeat_at: string | null;
    last_error: string | null;
    display_name?: string | null;
    /** Signed in with an account a join code made for this device (no email/password yet). */
    device_account?: boolean;
    /** The group host ended the session: sign in again. */
    session_expired?: boolean;
    last_email?: string | null;
    /** The Ncompute account server built into this release: no join code needed. */
    account_server?: string | null;
    local_host?: boolean;
  };
  sandbox: { available: boolean; engine_version: string | null; gpu_runtime: boolean; detail: string | null };
  fault_injection_enabled: boolean;
  /** Why the owner's own use holds back shared work right now (game mode, share-only-while-away). */
  owner_busy?: string | null;
}

export interface Notification {
  at: string;
  severity: Severity;
  message: string;
}

export interface AuditEntry {
  seq: number;
  at: string;
  action: string;
  detail: unknown;
}

export interface SubsystemSummary {
  subsystem: string;
  state: HealthState;
  metric: number | null;
  critical_c: number | null;
  seconds_to_critical: number | null;
  since: string;
  /** Why it is in this state (computers on 0.6 or newer). */
  reason?: string | null;
}

export interface LinkSummary {
  peer: string;
  link: { age_s: number; rtt_ms: number | null; rtt_p95_ms: number | null; jitter_ms: number | null; loss: number | null; throughput_mbps: number | null; relayed: boolean };
}

export interface TelemetrySummary {
  cpu_utilization_pct: number;
  cpu_temperature_c: number | null;
  memory_used_bytes: number;
  memory_total_bytes: number;
  gpus: { index: number; uuid: string; utilization_pct: number | null; temperature_c: number | null; vram_used_bytes: number | null; vram_total_bytes: number | null; power_w: number | null }[];
  on_ac: boolean | null;
  battery_pct: number | null;
  simulated: boolean;
  subsystems?: SubsystemSummary[];
  links?: LinkSummary[];
  cached_images?: string[];
  cpu_perf_factor?: number | null;
  sandbox_available?: boolean;
  /** What its health allows (computers on 0.4 or newer). */
  admission?: AdmissionPolicy | null;
  /** The computer's app can host a group, so it can be the backup host (ADR-0027). */
  can_host?: boolean;
}

export interface DeviceView {
  id: string;
  owner_id: string;
  owner_email: string;
  name: string;
  fingerprint: string;
  os: string;
  arch: string;
  agent_version: string;
  registered_at: string;
  last_seen_at: string | null;
  online: boolean;
  revoked: boolean;
  health: HealthState | null;
  capacity: CapacityView | null;
  summary: TelemetrySummary | null;
  inventory: HardwareInventory | null;
}

export type RoomRole = "owner" | "admin" | "member" | "viewer";

export interface RoomView {
  id: string;
  name: string;
  owner_id: string;
  my_role: RoomRole;
  created_at: string;
  members: { account_id: string; email: string; display_name: string; role: RoomRole }[];
  devices: DeviceView[];
}

export interface LinkStats {
  samples: number;
  rtt_ms: number | null;
  rtt_p50_ms: number | null;
  rtt_p95_ms: number | null;
  rtt_p99_ms: number | null;
  jitter_ms: number | null;
  quic_rtt_ms: number | null;
  loss: number | null;
  heartbeat_loss: number | null;
  throughput_mbps: number | null;
  transfers: number;
  bytes_transferred: number;
  congestion_window: number | null;
  reconnects: number;
  connected_for_s: number | null;
  last_sample_age_s: number | null;
}

export interface PeerLink {
  device_id: string;
  name: string | null;
  fingerprint: string;
  connected: boolean;
  remote_addr: string | null;
  /** Reached through the relay; the relay forwards ciphertext only. */
  relayed?: boolean;
  stats: LinkStats;
}

export interface PeersResponse {
  running: boolean;
  listen?: string | null;
  candidates?: string[];
  peers: PeerLink[];
}

export type JobState = "PENDING" | "SCHEDULED" | "RUNNING" | "CHECKPOINTING" | "MIGRATING" | "SUCCEEDED" | "FAILED" | "CANCELLED" | "LOST";
export type ExecutionMode = "AUTO" | "LOCAL" | "REMOTE" | "DISTRIBUTED";

export interface JobSpec {
  name: string;
  image: string;
  command: string[];
  env: Record<string, string>;
  resources: { cpu_millicores: number; memory_bytes: number; storage_bytes: number; gpu: {
    vram_bytes: number;
    min_compute_capability?: GpuInfo["compute_capability"];
    min_cuda_driver?: string | null;
  } | null };
  checkpoint: { adapter: "none" | "app_protocol" | "pytorch" | "criu"; interval_seconds: number | null; replicas: number };
  inputs: unknown[];
  mode: ExecutionMode;
  /** `only_devices`: run only on these computers, every piece of a split job included; empty or absent: any. */
  placement: { prefer_device: string | null; avoid_devices: string[]; pin_device: string | null; only_devices?: string[] };
  estimate: { class: string; reference_runtime_s: number | null; work_units: number | null; long_running: boolean };
  max_retries: number;
  network: boolean;
  partitions: number | null;
  /**
   * Automatic split: with mode DISTRIBUTED and no `partitions`, the group host chooses 1 to this
   * many when the job is submitted (needs `estimate.reference_runtime_s`).
   */
  max_partitions?: number | null;
  /** With partitions: run a reduce stage over all partition results. */
  reduce?: boolean;
  /** Objects of other jobs, mounted at /nc/in/objects/<name>. */
  objects?: { scope: string; name: string }[];
  inline_files: Record<string, string>;
  project?: { snapshot: string | null; entry: string | null } | null;
  plan?: JobPlan | null;
  collect_outputs?: boolean;
  /**
   * Which waiting work runs first when the computers are busy (absent: normal). Low gives way:
   * a low job that saves checkpoints is paused for waiting work and resumes later. High is for
   * the group's owner and admins.
   */
  priority?: Priority;
  /**
   * Packages the job imports: installed once for the group (by a computer whose owner allows
   * package installs), shared peer-to-peer, mounted read-only.
   */
  packages?: Packages | null;
  /** Set by the group host on the job that installs an environment. */
  installs?: PackageKind | null;
  /**
   * Pipelines: jobs of the group this one runs after. It starts once all of them succeeded and
   * gets their results in /nc/in/after/<job id>.json; if one fails, it fails without running.
   */
  after?: string[];
  /**
   * Service jobs: the workload serves this port (on 127.0.0.1 in its sandbox) until it is
   * stopped. Members open it through their own computer's app, which forwards a local port.
   */
  service?: ServiceSpec | null;
  /**
   * Several computers on one training: it listens for helpers on this port of its sandbox.
   * `helps`: this job is such a helper, of that training. It ends with it.
   */
  team?: { port: number; helps?: string | null } | null;
}

/** Pipelines: steps submitted together, each after the steps it names (by key). */
export interface PipelineStepRequest {
  key: string;
  spec: JobSpec;
  after?: string[];
  /** Objects other steps publish, mounted at /nc/in/objects/<name>; it runs after them too. */
  objects?: { step: string; name: string }[];
  files?: Record<string, string>;
}
export interface PipelineRequest { name: string; steps: PipelineStepRequest[]; request_id?: string }
export interface PipelineView { name: string; steps: { key: string; job: JobView }[] }

/** Who may connect to a service: the computers of the account that started it, or the group. */
export type ServiceShare = "me" | "group";
export interface ServiceSpec { port: number; share?: ServiceShare }

/** A port of this computer forwarded to a service. */
export interface ServiceForward {
  job_id: string;
  port: number;
  url: string;
  connections: number;
  last_error: string | null;
}

/** A service as this computer sees it: `ready` once its port accepts connections. */
export interface ServiceStatus {
  job_id: string;
  state: JobState;
  holder_name: string | null;
  ready: boolean;
  reason: string | null;
  forward: ServiceForward | null;
}

export type Priority = "low" | "normal" | "high";
export type PackageKind = "python" | "node";
/** Python: requirements.txt lines. Node.js: package.json (and its package-lock.json). */
export interface Packages { kind: PackageKind; manifest: string; lock?: string | null }
/** The environment a job's packages are installed in. */
export interface EnvironmentView {
  id: string;
  kind: PackageKind;
  summary: string;
  state: "ready" | "installing" | "failed";
  install_job: string | null;
  size_bytes: number | null;
  holders: number;
  created_at: string;
}

export type BatchItem = { kind: "file"; path: string } | { kind: "row"; values: Record<string, string> };
export type ParameterValue = string | number | boolean | null;
export type JobPlan =
  | { kind: "batch"; items: BatchItem[] }
  /** `trials`: only these combinations (indices into the full grid, ascending); absent: all. */
  | { kind: "sweep"; parameters: Record<string, ParameterValue[]>; trials?: number[]; stop_early?: EarlyStop | null };

/**
 * A sweep's early stopping (median stopping rule): from step `after_steps`, a running trial
 * whose best `metric` so far is worse than the median of at least `min_trials` other trials'
 * at the same step is stopped, and its computer goes to a waiting trial.
 */
export interface EarlyStop {
  metric: string;
  goal: "min" | "max";
  after_steps?: number;
  min_trials?: number;
}

/** Experiment tracking: what `ncompute.metric(...)` recorded, per run (each trial of a sweep). */
export interface JobMetrics {
  runs: RunMetrics[];
}

export interface RunMetrics {
  job_id: string;
  name: string;
  state: JobState;
  partition: number | null;
  /** Metric name → [step, value] pairs in step order (thinned to at most 500 points). */
  series: Record<string, [number, number][]>;
}
export type JobFileInfo = { path: string; bytes: number };
export type DatasetFile = JobFileInfo & { chunks: string[] };
export type Dataset = {
  id: string;
  name: string;
  files: JobFileInfo[];
  published: boolean;
  can_remove: boolean;
  can_resume?: boolean;
};
export type AutomationDraft = {
  id: string;
  name: string;
  templates: string[];
  next_at: string;
  repeat_minutes: number | null;
};
export type Automation = Omit<AutomationDraft, "next_at"> & {
  owner_id: string;
  next_at: string | null;
  last_run_at: string | null;
  status: "waiting" | "starting" | "running" | "succeeded" | "failed" | "missed";
  training_rounds?: number | null;
  step: number;
  jobs: string[];
  message: string | null;
};
export type JobFileKind = "project" | "inline" | "output";
export type WorkspaceFiles = {
  project: JobFileInfo[];
  inline: JobFileInfo[];
  outputs: JobFileInfo[];
  output_warning: string | null;
};
export type JobHistoryItem = Pick<JobView, "id" | "name" | "state" | "epoch" | "progress" | "created_at" | "submitter_email" | "waiting_reason"> & {
  device_name: string | null;
  partitions: number | null;
  plan_kind: JobPlan["kind"] | null;
  /** Absent from a group host older than the app. */
  image?: string;
};

/** `GET /v1/rooms/{id}/models`: the AI models of a group. */
export interface GroupModels {
  /** Running, waiting to start, or failed to start within the last hour; newest first. */
  servers: ModelServer[];
  copies: ModelCopy[];
  /** Models taught from members' examples, newest first. Absent: the group host is too old to keep them. */
  taught?: TaughtModel[];
}

/** A model taught from examples, or being taught: what it learned is the object `adapter` of its job. */
export interface TaughtModel {
  name: string;
  base: string;
  job: string;
  state: JobState;
  progress: JobProgress | null;
  waiting_reason: string | null;
  error: string | null;
  download: ModelServer["download"];
  taught_by: string;
  mine: boolean;
  can_remove: boolean;
  device_name: string | null;
  /** The other computers that work on it now. Absent: the group host is too old to share a training. */
  helpers?: string[];
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  size_bytes: number | null;
  computers: string[];
  in_use: boolean;
  result: TeachReport | null;
}

/** What the training reports when it is done (_finetune_model.py). */
export interface TeachReport {
  base: string;
  revision: string | null;
  examples: number;
  kept_aside: number;
  left_out: number;
  cut: number;
  passes: number;
  steps: number;
  kept_step: number;
  check_before: number | null;
  check_after: number | null;
  /** The share of the words of the examples kept aside that it says itself, and how many it answers word for word. */
  right_before: number | null;
  right_after: number | null;
  exact: number | null;
  seconds: number;
  tokens_per_second: number;
  bits: number;
  /** The other computers that worked on it, and the share of the work each did. */
  helpers?: Record<string, number>;
  /** PyTorch made programs for this model and card first (torch.compile). */
  built?: boolean;
  /** What the add-on started with, and its SHA-256: the same examples teach the same on the same kind of computer. */
  seed?: number;
  sha256?: string;
  /** From which step on it was computed how (card, versions, precision, tokens at once). */
  how?: { step: number; how: Record<string, string | number | boolean | null> }[];
  answers: { ask: string; wanted: string | null; before: string; after: string }[];
}

export interface ModelServer {
  /** The job that serves it. */
  id: string;
  model: string;
  state: JobState;
  stopping: boolean;
  share: ServiceShare;
  started_by: string;
  mine: boolean;
  can_use: boolean;
  can_stop: boolean;
  device_name: string | null;
  created_at: string;
  started_at: string | null;
  waiting_reason: string | null;
  error: string | null;
  download: { id: string; state: JobState; progress: JobProgress | null; waiting_reason: string | null } | null;
  cpu_millicores: number;
  memory_bytes: number;
  vram_bytes: number | null;
  /** Speed of the last answer. */
  tokens_per_second: number | null;
  answers: number | null;
}

/** A downloaded model the group keeps. */
export interface ModelCopy {
  model: string;
  download: string;
  revision: string | null;
  size_bytes: number;
  computers: string[];
  in_use: boolean;
  last_used_at: string | null;
  kept_until: string | null;
  can_remove: boolean;
}

export type JobKind = "single" | "group" | "partition" | "reduce";

/** One stage of a DISTRIBUTED job, as listed on its group. */
export interface ChildJobView {
  id: string;
  kind: JobKind;
  partition: number | null;
  state: JobState;
  lease_holder_name: string | null;
  fraction: number | null;
  error: string | null;
}

export interface JobProgress {
  fraction: number;
  step: number | null;
  message: string | null;
  at: string;
}

export interface ScoreTerms {
  queue_s: number;
  transfer_s: number;
  startup_s: number;
  compute_s: number;
  ect_s: number;
  thermal_penalty: number;
  utilization_penalty: number;
  reliability_penalty: number;
  confidence_penalty: number;
  preference_bonus: number;
  score: number;
}

export interface Decision {
  chosen: string | null;
  mode: ExecutionMode;
  summary: string;
  candidates: { device_id: string; name: string; eligible: boolean; rejections: string[]; terms: ScoreTerms | null }[];
}

export interface ExecutionView {
  epoch: number;
  device_id: string;
  device_name: string;
  state: string;
  gpu_index: number | null;
  granted_at: string;
  started_at: string | null;
  ended_at: string | null;
  exit: { exit_code: number; oom_killed: boolean; error: string | null; duration_ms: number } | null;
  reason: string | null;
}

export interface CheckpointView {
  id: string;
  epoch: number;
  seq: number;
  manifest_hash: string;
  size_bytes: number;
  new_bytes: number;
  step: number | null;
  state_digest: string | null;
  created_at: string;
  holders: string[];
}

export interface MigrationView {
  id: string;
  job_id: string;
  job_name: string;
  source_device: string;
  source_name: string;
  dest_device: string;
  dest_name: string;
  from_epoch: number;
  to_epoch: number | null;
  state: string;
  reason: string | null;
  error: string | null;
  metrics: {
    checkpoint?: { seq: number; size_bytes: number; new_bytes: number; create_ms: number };
    restore?: { restore_ms: number; transfer?: { bytes_on_wire: number; chunks_fetched: number; chunks_already_present: number; ms: number; logical_bytes: number } };
    interruption_upper_bound_ms?: number;
    rebalance?: RebalanceDetail;
  };
  created_at: string;
  finished_at: string | null;
  events: { at: string; from_state: string | null; to_state: string; detail: unknown }[];
  /** Started by the control plane's rebalancer rather than a person. */
  automatic?: boolean;
}

/** Cost-model record kept with automatic migrations and rebalancer decisions. */
export interface RebalanceDetail {
  trigger_detail?: string;
  inputs?: {
    checkpoint_s: number;
    transfer_s: number;
    restore_s: number;
    remaining_work_s_at_source: number | null;
    remaining_work_s_at_dest: number | null;
    dest_thermal_headroom_c: number | null;
    safety: boolean;
  };
  decision?: { migrate: boolean; cost_s: number; gain_s: number | null; reason: string };
  basis?: Record<string, string | number | null>;
  destination?: string | null;
}

export interface RebalanceDecisionView {
  id: number;
  at: string;
  job_id: string;
  job_name: string;
  source_device: string;
  source_name: string;
  trigger: "sustained_throttling" | "predicted_critical" | "low_battery" | "owner_busy" | "memory_pressure" | "imbalance";
  outcome: "migrate" | "hold";
  reason: string;
  dest_device: string | null;
  migration_id: string | null;
  detail: RebalanceDetail;
}

export interface JobView {
  checkpoints?: CheckpointView[];
  migrations?: MigrationView[];
  id: string;
  room_id: string;
  submitter_email: string;
  name: string;
  state: JobState;
  epoch: number;
  lease_holder: string | null;
  lease_holder_name: string | null;
  attempts: number;
  max_retries: number;
  progress: JobProgress | null;
  result: unknown;
  error: string | null;
  waiting_reason: string | null;
  log_tail: string[];
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  spec: JobSpec;
  decision: Decision | null;
  executions: ExecutionView[];
  kind?: JobKind;
  parent_id?: string | null;
  partition?: number | null;
  children?: ChildJobView[];
  objects?: ObjectView[];
  environment?: EnvironmentView | null;
  /** Pipelines: the jobs it runs after, and the jobs that run after it. */
  after_steps?: StepView[];
  next_steps?: StepView[];
  /** A service asked to stop and keep its files, not yet stopped. */
  stopping?: boolean;
}

/** A job of a pipeline, as listed on the jobs before and after it. */
export interface StepView {
  id: string;
  name: string;
  state: JobState;
}

/** A published object (distributed object memory). */
export interface ObjectView {
  id: string;
  scope: string;
  name: string;
  manifest_hash: string;
  size_bytes: number;
  holders: string[];
  created_at: string;
}

export interface LocalTask {
  job_id: string;
  epoch: number;
  name: string;
  image: string;
  container_id: string | null;
  running_for_s: number;
  progress: JobProgress | null;
}

export interface ApiErrorBody {
  code: string;
  message: string;
}

/** Checkpoint store on this device (`GET /v1/storage`). */
export interface StoreStatus {
  usage_bytes: number;
  /** Packages installed for jobs, kept on the engine's disk. Older agents: absent. */
  environments_bytes?: number;
  quota_bytes: number | null;
  /** Checkpoints the control plane asked this device to keep; null before the first heartbeat. */
  retained: number | null;
  pending_drops: number;
  last: {
    at: string;
    usage_bytes: number;
    quota_bytes: number | null;
    retained: number;
    gc: { manifests_kept: number; objects_kept: number; bytes_kept: number; objects_deleted: number; bytes_freed: number; tmp_deleted: number };
    evicted: string[];
    over_quota: boolean;
  } | null;
}

/** Trust in one peer's key (`GET /v1/peers/trust`). */
export interface PeerTrust {
  device_id: string;
  name: string | null;
  status: "verified" | "first_use" | "key_changed" | "pending";
  offered: boolean;
  pinned_fingerprint: string | null;
  pinned_code: string | null;
  offered_fingerprint: string | null;
  offered_code: string | null;
  first_seen: string | null;
  verified_at: string | null;
}

export interface PeerTrustResponse {
  self_code: string;
  strict: boolean;
  peers: PeerTrust[];
}

/** The Ncompute engine (ADR-0017): `GET /v1/engine`. */
export type EngineState =
  | { state: "checking" }
  | { state: "wsl_missing"; detail: string }
  | { state: "virtualization_off"; detail: string }
  | { state: "enabling_wsl" }
  | { state: "restart_required" }
  | { state: "installing"; detail: string }
  | { state: "starting" }
  | { state: "running"; version: string; gpu: boolean; since: string }
  | { state: "stopping" }
  | { state: "stopped" }
  | { state: "failed"; detail: string };

export type ImageState =
  | { state: "ready" }
  | { state: "not_needed" }
  | { state: "waiting"; detail: string }
  | { state: "preparing"; from: string }
  | { state: "downloading"; done: number; total: number; from: string[] }
  | { state: "loading" }
  | { state: "failed"; detail: string };

export type ImageView = { reference: string; gpu: boolean; size: number; /** It is on the release page. */ download: boolean } & ImageState;

export interface EngineView {
  kind: "ncompute" | "docker";
  status: EngineState | null;
  available: boolean;
  detail: string | null;
  version: string | null;
  gpu: boolean;
  cpus: number | null;
  memory_bytes: number | null;
  paused: boolean;
  images: ImageView[];
  image_lock: boolean;
}

export interface JoinCodeResponse {
  join_code: string;
  invite_code: string;
  expires_at: string;
}

export type AuthMode = "login" | "register";

export interface ConnectedAccount {
  email: string;
  display_name: string;
}

export interface AccountAuthRequest {
  mode: AuthMode;
  join_code?: string | null;
  email: string;
  password: string;
  display_name?: string | null;
  share_gpu?: boolean;
}

export interface AccountAuthResponse {
  account_email: string;
  display_name: string;
  room: RoomView | null;
}

/** This computer's side of the backup host (ADR-0027). */
export interface BackupHostStatus {
  chosen: boolean;
  copied_at: string | null;
  can_host: boolean;
  host_reachable: boolean;
  last_contact: string | null;
  can_take_over: boolean;
  last_error: string | null;
}

/** The hosting computer's view: which computer is its backup host. */
export interface HostView {
  generation: number;
  backup: { device_id: string; name: string; set_at: string; synced_at: string | null } | null;
}
