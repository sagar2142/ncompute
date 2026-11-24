import { useEffect, useState, type FormEvent } from "react";
import { Button, Card, cx, Empty, Field, Grid, inputClass, KV, Notice, Page } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { ago, bytes, duration, shortId } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { ExecutionMode, JobSpec, JobState, JobView, RoomView } from "../lib/types";

const SAMPLE = `import ncompute, hashlib

n = 2_000_000
h = hashlib.sha256()
for i in range(n):
    h.update(i.to_bytes(8, "little"))
    if i % 200_000 == 0:
        ncompute.progress(i / n, step=i)

ncompute.progress(1.0)
ncompute.result({"sha256": h.hexdigest(), "n": n})
`;

const TERMINAL: JobState[] = ["SUCCEEDED", "FAILED", "CANCELLED"];

/** Job state chip: always text; color only reinforces (status hues are reserved for outcomes). */
function JobChip({ state }: { state: JobState }) {
  const tone: Record<JobState, string> = {
    PENDING: "bg-surface-3 text-ink-2",
    SCHEDULED: "bg-accent-soft text-ink",
    RUNNING: "bg-accent-soft text-ink",
    CHECKPOINTING: "bg-accent-soft text-ink",
    MIGRATING: "bg-accent-soft text-ink",
    SUCCEEDED: "bg-ok-soft text-ink",
    FAILED: "bg-critical-soft text-ink",
    CANCELLED: "bg-na-soft text-ink-2",
    LOST: "bg-throttle-soft text-ink",
  };
  const dot: Partial<Record<JobState, string>> = { RUNNING: "bg-accent", SCHEDULED: "bg-accent", SUCCEEDED: "bg-ok", FAILED: "bg-critical", LOST: "bg-throttle" };
  return (
    <span className={cx("inline-flex h-[22px] items-center gap-1.5 rounded-[4px] px-1.5 text-[11px] font-medium whitespace-nowrap", tone[state])}>
      <span className={cx("size-1.5 rounded-[1px]", dot[state] ?? "bg-na")} aria-hidden />
      {state.charAt(0) + state.slice(1).toLowerCase()}
    </span>
  );
}

function ProgressBar({ fraction }: { fraction: number }) {
  return (
    <div className="h-1.5 w-full overflow-hidden rounded-[2px] bg-surface-3" role="progressbar" aria-valuenow={Math.round(fraction * 100)} aria-valuemin={0} aria-valuemax={100}>
      <div className="h-full rounded-[2px] bg-[var(--series)]" style={{ width: `${Math.min(100, fraction * 100)}%` }} />
    </div>
  );
}

export function Workloads({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 15000, [signedIn]);
  const [roomId, setRoomId] = useState<string | null>(null);
  const room = rooms.data?.find((r) => r.id === roomId) ?? rooms.data?.[0];
  const jobs = usePoll(() => (room ? api.jobs(room.id) : Promise.resolve([] as JobView[])), 2000, [room?.id]);
  const local = usePoll(() => api.localTasks(), 2000);
  const [selected, setSelected] = useState<string | null>(null);
  const sel = jobs.data?.find((j) => j.id === selected) ?? null;

  if (!signedIn) {
    return (
      <Page title="Jobs">
        <Empty title="Sign in to run jobs" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("account")}>Account</button>} />
      </Page>
    );
  }
  if (rooms.data && rooms.data.length === 0) {
    return (
      <Page title="Jobs">
        <Empty title="Join or create a group first" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("rooms")}>Groups</button>} />
      </Page>
    );
  }

  return (
    <Page
      title="Jobs"
      subtitle="Jobs run in isolated containers on computers shared into the room: no host files, no network unless allowed, owner limits enforced."
      actions={
        rooms.data && rooms.data.length > 1 ? (
          <select className={inputClass} value={room?.id} onChange={(e) => setRoomId(e.target.value)}>
            {rooms.data.map((r) => (
              <option key={r.id} value={r.id}>{r.name}</option>
            ))}
          </select>
        ) : undefined
      }
    >
      <Grid cols={2}>
        {room && <SubmitForm room={room} onSubmitted={(id) => { setSelected(id); jobs.refresh(); }} />}
        <Card title="Running on this computer" aside={<span>{local.data?.length ?? 0} active</span>}>
          {!local.data?.length ? (
            <p className="text-xs text-ink-2">Nothing from other members is running here right now. Your sharing limits decide what may run.</p>
          ) : (
            <ul className="flex flex-col gap-2">
              {local.data.map((t) => (
                <li key={t.job_id} className="flex flex-col gap-1">
                  <div className="flex justify-between text-[13px]">
                    <span className="text-ink">{t.name}</span>
                    <span className="num text-xs text-ink-2">epoch {t.epoch} · {duration(t.running_for_s)}</span>
                  </div>
                  <ProgressBar fraction={t.progress?.fraction ?? 0} />
                  <span className="font-mono text-[11px] text-ink-3">{t.image} · {t.container_id?.slice(0, 12) ?? "starting"}</span>
                </li>
              ))}
            </ul>
          )}
        </Card>
      </Grid>

      <Card title={`Jobs in ${room?.name ?? "…"}`} pad={false}>
        {jobs.error && <div className="p-4"><Notice tone="error">{jobs.error.message}</Notice></div>}
        {!jobs.data?.length ? (
          <div className="p-4"><Empty title="No jobs yet">Submit one above. The scheduler explains where it runs and why.</Empty></div>
        ) : (
          <table className="w-full text-[13px]">
            <thead className="bg-surface-2 text-left text-xs text-ink-2">
              <tr>
                <th className="px-4 py-2 font-medium">Job</th>
                <th className="px-4 py-2 font-medium">State</th>
                <th className="px-4 py-2 font-medium">Running on</th>
                <th className="px-4 py-2 font-medium">Progress</th>
                <th className="px-4 py-2 text-right font-medium">Epoch</th>
                <th className="px-4 py-2 font-medium">Submitted</th>
              </tr>
            </thead>
            <tbody>
              {jobs.data.filter((j) => !j.parent_id).map((j) => (
                <tr key={j.id} onClick={() => setSelected(j.id)} className={cx("cursor-pointer border-t border-line hover:bg-surface-2", selected === j.id && "bg-surface-2")}>
                  <td className="px-4 py-2">
                    <div className="text-ink">{j.name}{j.kind === "group" && <span className="ml-1.5 rounded border border-line-strong px-1 text-[10px] text-ink-2">{j.children?.filter((c) => c.kind === "partition").length} partitions</span>}</div>
                    <div className="font-mono text-[11px] text-ink-3">{shortId(j.id)}</div>
                  </td>
                  <td className="px-4 py-2"><JobChip state={j.state} /></td>
                  <td className="px-4 py-2 text-ink-2">
                    {j.lease_holder_name ??
                      (j.waiting_reason && !TERMINAL.includes(j.state) ? <span className="text-xs">{j.waiting_reason}</span> : (j.executions.at(-1)?.device_name ?? "—"))}
                  </td>
                  <td className="w-[180px] px-4 py-2">{j.progress ? <ProgressBar fraction={j.progress.fraction} /> : <span className="text-xs text-ink-3">—</span>}</td>
                  <td className="num px-4 py-2 text-right text-ink-2">{j.epoch}</td>
                  <td className="px-4 py-2 text-xs text-ink-2">{ago(j.created_at)} · {j.submitter_email}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>

      {sel && <JobDetail job={sel} onChanged={jobs.refresh} />}
    </Page>
  );
}

function SubmitForm({ room, onSubmitted }: { room: RoomView; onSubmitted: (id: string) => void }) {
  const [name, setName] = useState("sha256-batch");
  const [script, setScript] = useState(SAMPLE);
  const [cores, setCores] = useState(1);
  const [memMiB, setMemMiB] = useState(512);
  const [mode, setMode] = useState<ExecutionMode>("AUTO");
  const [pin, setPin] = useState("");
  const [estimate, setEstimate] = useState(60);
  const [retries, setRetries] = useState(2);
  const [parts, setParts] = useState(1);
  const [reduce, setReduce] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr(null);
    const spec: JobSpec = {
      name,
      image: "ncompute/worker-python:3.12-cpu",
      command: [],
      env: {},
      resources: { cpu_millicores: Math.round(cores * 1000), memory_bytes: memMiB * 2 ** 20, storage_bytes: 0, gpu: null },
      checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 },
      inputs: [],
      mode: parts > 1 ? "DISTRIBUTED" : mode,
      placement: { prefer_device: null, avoid_devices: [], pin_device: pin || null },
      estimate: { class: "cpu-batch", reference_runtime_s: estimate, work_units: null, long_running: false },
      max_retries: retries,
      network: false,
      partitions: parts > 1 ? parts : null,
      reduce: parts > 1 && reduce,
      inline_files: { "main.py": script },
    };
    try {
      const j = await api.submitJob(room.id, spec);
      onSubmitted(j.id);
    } catch (e2) {
      setErr(e2 instanceof AgentError ? e2.message : String(e2));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card title="Submit a job">
      <form onSubmit={submit} className="flex flex-col gap-3">
        <div className="grid grid-cols-2 gap-3">
          <Field label="Name"><input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={120} /></Field>
          <Field label="Image"><input className={`${inputClass} font-mono text-xs`} value="ncompute/worker-python:3.12-cpu" readOnly /></Field>
        </div>
        <Field label="main.py" hint="Runs as an unprivileged user in a read-only container with no network. Use ncompute.progress() and ncompute.result().">
          <textarea className={`${inputClass} h-40 py-1.5 font-mono text-xs leading-relaxed`} value={script} onChange={(e) => setScript(e.target.value)} spellCheck={false} />
        </Field>
        <div className="grid grid-cols-4 gap-3">
          <Field label="CPU cores"><input type="number" min={0.25} step={0.25} className={inputClass} value={cores} onChange={(e) => setCores(+e.target.value)} /></Field>
          <Field label="Memory (MiB)"><input type="number" min={64} step={64} className={inputClass} value={memMiB} onChange={(e) => setMemMiB(+e.target.value)} /></Field>
          <Field label="Expected runtime (s)"><input type="number" min={1} className={inputClass} value={estimate} onChange={(e) => setEstimate(+e.target.value)} /></Field>
          <Field label="Retries"><input type="number" min={0} max={10} className={inputClass} value={retries} onChange={(e) => setRetries(+e.target.value)} /></Field>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Placement">
            <select className={inputClass} value={mode} onChange={(e) => setMode(e.target.value as ExecutionMode)}>
              <option value="AUTO">Automatic (scheduler decides)</option>
              <option value="LOCAL">This computer only</option>
              <option value="REMOTE">Another computer only</option>
            </select>
          </Field>
          <Field label="Pin to computer (optional)">
            <select className={inputClass} value={pin} onChange={(e) => setPin(e.target.value)}>
              <option value="">— none —</option>
              {room.devices.map((d) => (
                <option key={d.id} value={d.id}>{d.name}</option>
              ))}
            </select>
          </Field>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Partitions" hint="More than 1: the job runs as that many partitions, spread over the room's computers. Use ncompute.shard_range(n) to pick this partition's share.">
            <input type="number" min={1} max={256} className={inputClass} value={parts} onChange={(e) => setParts(Math.max(1, Math.min(256, Math.round(+e.target.value))))} />
          </Field>
          <label className={cx("flex items-center gap-2 pt-5 text-[13px]", parts > 1 ? "text-ink" : "text-ink-3")}>
            <input type="checkbox" disabled={parts < 2} checked={reduce && parts > 1} onChange={(e) => setReduce(e.target.checked)} />
            Reduce stage (ncompute.is_reduce(), ncompute.partials())
          </label>
        </div>
        {err && <Notice tone="error">{err}</Notice>}
        <div><Button type="submit" variant="primary" disabled={busy}>{busy ? "Submitting…" : "Submit"}</Button></div>
      </form>
    </Card>
  );
}

function JobDetail({ job, onChanged }: { job: JobView; onChanged: () => void }) {
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => setErr(null), [job.id]);
  const d = job.decision;
  return (
    <Grid cols={2}>
      <Card
        title={<span>{job.name} <span className="ml-1 font-mono text-xs font-normal text-ink-3">{job.id}</span></span>}
        aside={!TERMINAL.includes(job.state) ? <Button variant="danger" onClick={() => api.cancelJob(job.id).then(onChanged).catch((e) => setErr(String(e)))}>Cancel</Button> : null}
      >
        <div className="flex flex-col gap-3">
          {err && <Notice tone="error">{err}</Notice>}
          <KV
            rows={[
              ["State", <JobChip state={job.state} />],
              ["Execution epoch", `${job.epoch} (attempt ${job.attempts} of ${job.max_retries + 1})`],
              ["Resources", `${job.spec.resources.cpu_millicores / 1000} cores · ${bytes(job.spec.resources.memory_bytes, 0)}`],
              ["Started", job.started_at ? new Date(job.started_at).toLocaleTimeString() : "—"],
              ["Finished", job.finished_at ? new Date(job.finished_at).toLocaleTimeString() : "—"],
            ]}
          />
          {job.progress && (
            <div>
              <div className="mb-1 flex justify-between text-xs text-ink-2">
                <span>Progress</span>
                <span className="num">{(job.progress.fraction * 100).toFixed(0)}%</span>
              </div>
              <ProgressBar fraction={job.progress.fraction} />
            </div>
          )}
          {job.error && <Notice tone="error">{job.error}</Notice>}
          {!!job.children?.length && (
            <div>
              <div className="mb-1 text-xs font-medium text-ink">Stages</div>
              <ul className="flex flex-col gap-1.5 text-xs">
                {job.children.map((c) => (
                  <li key={c.id} className="flex flex-col gap-0.5">
                    <div className="flex justify-between gap-3">
                      <span className="text-ink">{c.kind === "reduce" ? "reduce" : `partition ${(c.partition ?? 0) + 1}`}</span>
                      <span className="text-ink-2">{c.state.toLowerCase()}{c.lease_holder_name ? ` · ${c.lease_holder_name}` : ""}</span>
                    </div>
                    <ProgressBar fraction={c.state === "SUCCEEDED" ? 1 : (c.fraction ?? 0)} />
                    {c.error && <span className="text-[11px] text-ink-3">{c.error}</span>}
                  </li>
                ))}
              </ul>
            </div>
          )}
          {!!job.objects?.length && (
            <div>
              <div className="mb-1 text-xs font-medium text-ink">Objects published</div>
              <ul className="flex flex-col gap-1 text-xs">
                {job.objects.map((o) => (
                  <li key={o.id} className="num flex justify-between gap-3">
                    <span className="font-mono text-ink">{o.name}</span>
                    <span className="text-ink-2">{bytes(o.size_bytes)} · {o.holders.length} {o.holders.length === 1 ? "holder" : "holders"}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {job.result != null && (
            <div>
              <div className="mb-1 text-xs font-medium text-ink">Result</div>
              <pre className="max-h-40 overflow-auto rounded-md border border-line bg-surface-2 p-2 font-mono text-[11px] text-ink">{JSON.stringify(job.result, null, 2)}</pre>
            </div>
          )}
          <div>
            <div className="mb-1 text-xs font-medium text-ink">Executions</div>
            <ul className="flex flex-col gap-1 text-xs">
              {job.executions.map((e) => (
                <li key={e.epoch} className="num flex justify-between gap-3">
                  <span className="text-ink">epoch {e.epoch} · {e.device_name}</span>
                  <span className="text-ink-2">
                    {e.state.toLowerCase()}
                    {e.exit ? ` · exit ${e.exit.exit_code}${e.exit.oom_killed ? " (OOM)" : ""} · ${(e.exit.duration_ms / 1000).toFixed(1)} s` : ""}
                    {e.reason ? ` · ${e.reason}` : ""}
                  </span>
                </li>
              ))}
            </ul>
          </div>
          <div>
            <div className="mb-1 text-xs font-medium text-ink">Output (last lines)</div>
            <pre className="max-h-48 overflow-auto rounded-md border border-line bg-surface-2 p-2 font-mono text-[11px] leading-relaxed text-ink">{job.log_tail.length ? job.log_tail.join("\n") : "—"}</pre>
          </div>
        </div>
      </Card>
      <Card title="Scheduler decision">
        {!d ? (
          <p className="text-xs text-ink-2">No decision recorded yet.</p>
        ) : (
          <div className="flex flex-col gap-3">
            <p className="text-[13px] text-ink">{d.summary}</p>
            <table className="w-full text-xs">
              <thead>
                <tr className="text-left text-ink-2">
                  <th className="pb-1 font-medium">Computer</th>
                  <th className="pb-1 text-right font-medium">ECT</th>
                  <th className="pb-1 text-right font-medium">Score</th>
                  <th className="pb-1 font-medium">Why</th>
                </tr>
              </thead>
              <tbody>
                {d.candidates.map((c) => (
                  <tr key={c.device_id} className="border-t border-line align-top">
                    <td className="py-1.5 text-ink">{c.name}{d.chosen === c.device_id ? " ✓" : ""}</td>
                    <td className="num py-1.5 text-right text-ink-2">{c.terms ? `${c.terms.ect_s.toFixed(1)} s` : "—"}</td>
                    <td className="num py-1.5 text-right text-ink-2">{c.terms ? c.terms.score.toFixed(2) : "—"}</td>
                    <td className="py-1.5 text-ink-2">
                      {c.eligible && c.terms
                        ? `startup ${c.terms.startup_s.toFixed(0)} s + compute ${c.terms.compute_s.toFixed(0)} s; penalties: load ${c.terms.utilization_penalty.toFixed(2)}, thermal ${c.terms.thermal_penalty.toFixed(2)}, reliability ${c.terms.reliability_penalty.toFixed(2)}, sensors ${c.terms.confidence_penalty.toFixed(2)}`
                        : c.rejections.join("; ")}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </Grid>
  );
}
