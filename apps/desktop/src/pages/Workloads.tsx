import { useState } from "react";
import { Button, Card, cx, Empty, Grid, inputClass, KV, Notice, Page, Toggle } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { ago, bytes, duration, shortId } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { Dataset, JobHistoryItem, JobState, JobView, RoomView } from "../lib/types";
import { DatasetLibrary } from "./DatasetLibrary";
import { JobComposer } from "./JobComposer";
import { JobRecipes } from "./JobRecipes";
import { JobFilesPanel, PlanResults, ResultDownload } from "./JobWorkspaceDetail";
import { Schedules } from "./Schedules";
import { WaitingExplainer, waitingHeadline } from "../components/WaitingExplainer";
import { explainReason } from "../lib/explain";
import { useJobAlertsSetting } from "../lib/jobAlerts";

const tools = [
  { id: "recipes", label: "Ready-to-run jobs" },
  { id: "custom", label: "Custom job" },
  { id: "datasets", label: "Dataset library" },
  { id: "schedules", label: "Schedules & workflows" },
] as const;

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
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const before = cursors.at(-1);
  const jobs = usePoll(async () => {
    const context = { roomId: room?.id, before };
    if (!room) return { ...context, entries: [] as JobHistoryItem[], older: false };
    try {
      const entries = await api.jobHistory(room.id, before);
      return { ...context, entries: entries.slice(0, 30), older: entries.length > 30 };
    } catch (e) {
      if (!(e instanceof AgentError && e.status === 404)) throw e;
      const entries = (await api.jobs(room.id)).filter(job => !job.parent_id).map(job => ({
        ...job, device_name: job.lease_holder_name ?? job.executions.at(-1)?.device_name ?? null,
        partitions: job.spec.partitions, plan_kind: job.spec.plan?.kind ?? null,
      }));
      return { ...context, entries, older: false };
    }
  }, 2000, [room?.id, before]);
  const local = usePoll(() => api.localTasks(), 2000);
  const [selected, setSelected] = useState<string | null>(null);
  const detail = usePoll(() => selected ? api.job(selected) : Promise.resolve(null), 2000, [selected]);
  const sel = detail.data && detail.data.id === selected && detail.data.room_id === room?.id ? detail.data : null;
  const [replay, setReplay] = useState<JobView | null>(null);
  const [dataset, setDataset] = useState<Dataset | null>(null);
  const [tool, setTool] = useState<(typeof tools)[number]["id"]>("recipes");
  const [composerKey, setComposerKey] = useState(0);
  const [parent, setParent] = useState<string | null>(null);
  const currentHistory = jobs.data?.roomId === room?.id && jobs.data?.before === before ? jobs.data : null;
  const entries = currentHistory?.entries ?? [];
  const canSubmit = room && room.my_role !== "viewer";
  const activeTool = !canSubmit && (tool === "recipes" || tool === "custom") ? "datasets" : tool;
  const openJob = (id: string) => {
    setSelected(id); setParent(null); setCursors([undefined]); void jobs.refresh();
  };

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
          <select className={inputClass} aria-label="Group" value={room?.id} onChange={(e) => {
            setRoomId(e.target.value);
            setSelected(null);
            setParent(null);
            setReplay(null);
            setDataset(null);
            setCursors([undefined]);
          }}>
            {rooms.data.map((r) => (
              <option key={r.id} value={r.id}>{r.name}</option>
            ))}
          </select>
        ) : undefined
      }
    >
      <AlertsSwitch />
      {room && <div className="flex flex-wrap gap-1" aria-label="Job tools">
        {tools.filter(item => canSubmit || item.id === "datasets" || item.id === "schedules").map(item =>
          <Button key={item.id} aria-pressed={activeTool === item.id} variant={activeTool === item.id ? "primary" : "ghost"} onClick={() => setTool(item.id)}>{item.label}</Button>)}
      </div>}
      <Grid cols={2}>
        {canSubmit && activeTool === "recipes" && <JobRecipes key={room.id} room={room} onSubmitted={openJob} />}
        {canSubmit && activeTool === "custom" && <div id="job-composer"><JobComposer key={`${room.id}/${composerKey}`} room={room} replay={replay} dataset={dataset}
          onCancel={() => { setReplay(null); setDataset(null); setComposerKey(k => k + 1); }}
          onSubmitted={openJob} onTrainingSubmitted={() => setTool("schedules")} /></div>}
        {room && activeTool === "datasets" && <DatasetLibrary key={room.id} room={room} onUse={value => { setDataset(value); setReplay(null); setComposerKey(k => k + 1); setTool("custom"); }} />}
        {room && activeTool === "schedules" && <Schedules key={room.id} room={room} history={entries} onJob={openJob} />}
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

      <Card title={`Job history in ${room?.name ?? "…"}`} pad={false} aside={<div className="flex gap-1">
        <Button variant="ghost" disabled={cursors.length < 2} onClick={() => setCursors(p => p.slice(0, -1))}>Newer</Button>
        <Button variant="ghost" disabled={!currentHistory?.older} onClick={() => setCursors(p => [...p, entries.at(-1)?.id])}>Older</Button>
      </div>}>
        {jobs.error && <div className="p-4"><Notice tone="error">{jobs.error.message}</Notice></div>}
        {!currentHistory && !jobs.error ? (
          <div className="p-4 text-xs text-ink-2">Loading jobs…</div>
        ) : !entries.length ? (
          <div className="p-4"><Empty title={before ? "No older jobs" : "No jobs yet"} /></div>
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
              {entries.map((j) => (
                <tr key={j.id} className={cx("border-t border-line hover:bg-surface-2", selected === j.id && "bg-surface-2")}>
                  <td className="px-4 py-2">
                    <button type="button" className="text-left text-ink hover:underline" onClick={() => { setSelected(j.id); setParent(null); }}>{j.name}</button>
                    {j.partitions && <span className="ml-1.5 text-[11px] text-ink-2">{j.partitions} {j.plan_kind === "sweep" ? "trials" : j.plan_kind === "batch" ? "items" : "partitions"}</span>}
                    <div className="font-mono text-[11px] text-ink-3">{shortId(j.id)}</div>
                  </td>
                  <td className="px-4 py-2"><JobChip state={j.state} /></td>
                  <td className="px-4 py-2 text-ink-2">
                    {j.waiting_reason && !TERMINAL.includes(j.state) ? (
                      <span className="text-xs">
                        {waitingHeadline(j.waiting_reason)}{" "}
                        <button type="button" className="font-medium text-accent hover:underline" onClick={() => { setSelected(j.id); setParent(null); }}>Why?</button>
                      </span>
                    ) : j.device_name ?? "—"}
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

      {selected && detail.error && <Notice tone="error">{detail.error.message}</Notice>}
      {parent && <div><Button variant="ghost" onClick={() => { setSelected(parent); setParent(null); }}>Back to group result</Button></div>}
      {sel && <JobDetail key={sel.id} job={sel}
        onChanged={() => { jobs.refresh(); detail.refresh(); }}
        onRerun={canSubmit && !sel.spec.env.NC_TRAINING_ROUND ? () => { setReplay(sel); setDataset(null); setTool("custom"); setComposerKey(k => k + 1); requestAnimationFrame(() => document.getElementById("job-composer")?.scrollIntoView({ block: "start" })); } : undefined}
        onStage={id => { setSelected(id); setParent(sel.id); }} />}
    </Page>
  );
}

function JobDetail({ job, onChanged, onRerun, onStage }: { job: JobView; onChanged: () => void; onRerun?: () => void; onStage: (id: string) => void }) {
  const [err, setErr] = useState<string | null>(null);
  const d = job.decision;
  return (
    <>
    {job.waiting_reason && !TERMINAL.includes(job.state) && <WaitingExplainer reason={job.waiting_reason} />}
    <Grid cols={2}>
      <Card
        title={<span>{job.name} <span className="ml-1 font-mono text-xs font-normal text-ink-3">{job.id}</span></span>}
        aside={<div className="flex gap-2">
          {onRerun && <Button onClick={onRerun}>Rerun</Button>}
          {!TERMINAL.includes(job.state) && <Button variant="danger" onClick={() => api.cancelJob(job.id).then(onChanged).catch((e) => setErr(String(e)))}>Cancel</Button>}
        </div>}
      >
        <div className="flex flex-col gap-3">
          {err && <Notice tone="error">{err}</Notice>}
          <KV
            rows={[
              ["State", <JobChip state={job.state} />],
              ["Execution epoch", `${job.epoch} (attempt ${job.attempts} of ${job.max_retries + 1})`],
              ["Resources", `${job.spec.resources.cpu_millicores / 1000} cores · ${bytes(job.spec.resources.memory_bytes, 0)}`],
              ["Environment", job.spec.image],
              ["Entry script", job.spec.project?.entry ?? (job.spec.command.join(" ") || "main.py")],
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
          {!!job.children?.length && !job.spec.plan && (
            <div>
              <div className="mb-1 text-xs font-medium text-ink">Stages</div>
              <ul className="flex flex-col gap-1.5 text-xs">
                {job.children.map((c) => (
                  <li key={c.id} className="flex flex-col gap-0.5">
                    <div className="flex justify-between gap-3">
                      <button type="button" className="text-ink hover:underline" onClick={() => onStage(c.id)}>{c.kind === "reduce" ? "Reduce" : `Partition ${(c.partition ?? 0) + 1}`}</button>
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
          {job.result != null && !job.spec.plan && (
            <div>
              <div className="mb-1 flex items-center justify-between text-xs font-medium text-ink">Result <ResultDownload job={job} /></div>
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
      {job.spec.plan && <PlanResults job={job} onStage={onStage} />}
      <JobFilesPanel key={job.id} job={job} />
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
                        : c.rejections.map((r) => explainReason(r).text).join("; ")}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </Grid>
    </>
  );
}

/** "Notify me when my jobs finish": a desktop notification, also while the window is in the tray. */
function AlertsSwitch() {
  const [on, setOn] = useJobAlertsSetting();
  return (
    <div className="-mt-2 flex items-center gap-2.5 text-xs text-ink-2">
      <Toggle label="Notify me when my jobs finish" checked={on} onChange={setOn} />
      <span>Notify me when my jobs finish, also while Ncompute is in the tray</span>
    </div>
  );
}
