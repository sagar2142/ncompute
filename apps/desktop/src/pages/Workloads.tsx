import { useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { RunMetricsPanel, TrialMetrics, useJobMetrics } from "../components/MetricsPanel";
import { NotebookStart, ServiceCard } from "../components/ServicePanel";
import { TileGroup, type Tile } from "../components/Tiles";
import { Button, Card, cx, Empty, inputClass, KV, Notice, Page, TableWrap, Toggle } from "../components/ui";
import { WaitingExplainer, waitingHeadline } from "../components/WaitingExplainer";
import { AgentError, api } from "../lib/api";
import { copying, explainReason } from "../lib/explain";
import { ago, bytes, duration, jobShortId } from "../lib/format";
import { useJobAlertsSetting } from "../lib/jobAlerts";
import { runtime as runtimeById, runtimeOf, type JobKind, type RuntimeId } from "../lib/jobRuntimes";
import { failedOnly, pieceCounts, pieces } from "../lib/rerun";
import { usePoll } from "../lib/store";
import type { Dataset, EnvironmentView, JobHistoryItem, JobState, JobView, LocalTask, StepView } from "../lib/types";
import { JobComposer, RUNTIME_ICON, type RerunSubset } from "./JobComposer";
import { JobRecipes, RECIPES, type Recipe } from "./JobRecipes";
import { JobFilesPanel, PlanResults, ResultDownload } from "./JobWorkspaceDetail";
import { datasetHandoff, GroupPicker, noGroupPage, useJobRoom } from "./jobsShared";

const TERMINAL: JobState[] = ["SUCCEEDED", "FAILED", "CANCELLED"];
const ACTIVE: JobState[] = ["PENDING", "SCHEDULED", "RUNNING", "CHECKPOINTING", "MIGRATING"];

type Draft = { kind?: JobKind; runtime?: RuntimeId; replay?: JobView | null; subset?: RerunSubset | null; dataset?: Dataset | null };
type Pane = { kind: "start" } | { kind: "job"; id: string } | { kind: "recipe"; recipe: Recipe } | { kind: "notebook" };

/** Job state chip: always text; color only reinforces (status hues are reserved for outcomes). */
export function JobChip({ state }: { state: JobState }) {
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
  return (
    <span className={cx("inline-flex h-[22px] items-center gap-1.5 rounded-[4px] px-1.5 text-[11px] font-medium whitespace-nowrap", tone[state])}>
      <StateIcon state={state} size={11} />
      {stateLabel(state)}
    </span>
  );
}

const stateLabel = (s: JobState) => s.charAt(0) + s.slice(1).toLowerCase();

function StateIcon({ state, size = 13 }: { state: JobState; size?: number }) {
  const map: Record<JobState, [ReactNode, string]> = {
    PENDING: [<Icon.Pause size={size} />, "text-ink-3"],
    SCHEDULED: [<Icon.Arrow size={size} />, "text-accent"],
    RUNNING: [<Icon.Play size={size} />, "text-accent"],
    CHECKPOINTING: [<Icon.Download size={size} />, "text-accent"],
    MIGRATING: [<Icon.Move size={size} />, "text-accent"],
    SUCCEEDED: [<Icon.Check size={size} />, "text-ok"],
    FAILED: [<Icon.X size={size} />, "text-critical"],
    CANCELLED: [<Icon.Stop size={size} />, "text-ink-3"],
    LOST: [<Icon.Alert size={size} />, "text-throttle"],
  };
  const [icon, c] = map[state];
  return <span className={cx("inline-flex shrink-0", c)} aria-hidden>{icon}</span>;
}

function ProgressBar({ fraction, tone = "series" }: { fraction: number; tone?: "series" | "accent" }) {
  return (
    <div className="h-1 w-full overflow-hidden rounded-[2px] bg-surface-3" role="progressbar" aria-valuenow={Math.round(fraction * 100)} aria-valuemin={0} aria-valuemax={100}>
      <div className={cx("h-full rounded-[2px]", tone === "accent" ? "bg-accent" : "bg-[var(--series)]")} style={{ width: `${Math.min(100, fraction * 100)}%` }} />
    </div>
  );
}

/** Run jobs → Jobs: the list of jobs on the left; the open job, a ready-made job or the start gallery on the right. */
export function Workloads({ go }: { go: (p: string) => void }) {
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const [draft, setDraft] = useState<Draft | null>(() => {
    const dataset = datasetHandoff.take();
    return dataset ? { dataset } : null;
  });
  const [draftKey, setDraftKey] = useState(0);
  const [pane, setPane] = useState<Pane>(() => {
    const id = window.location.hash.slice(1).split("/")[1];
    return id ? { kind: "job", id } : { kind: "start" };
  });
  const [parent, setParent] = useState<string | null>(null);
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
  }, 2500, [room?.id, before], "job history");
  const local = usePoll(() => api.localTasks(), 3000, [], "tasks");
  const selected = pane.kind === "job" ? pane.id : null;
  const detail = usePoll(() => selected ? api.job(selected) : Promise.resolve(null), 2000, [selected], "job");
  const sel = detail.data && detail.data.id === selected && detail.data.room_id === room?.id ? detail.data : null;
  const history = jobs.data?.roomId === room?.id && jobs.data?.before === before ? jobs.data : null;
  const canSubmit = !!room && room.my_role !== "viewer";

  const show = (next: Pane) => {
    setPane(next);
    window.history.replaceState(null, "", next.kind === "job" ? `#workloads/${next.id}` : "#workloads");
  };
  const openJob = (id: string) => {
    setDraft(null);
    show({ kind: "job", id });
    setParent(null);
    setCursors([undefined]);
    void jobs.refresh();
  };
  const startDraft = (d: Draft) => { setDraft(d); setDraftKey(k => k + 1); };
  const changeRoom = (id: string) => {
    setRoomId(id);
    setDraft(null);
    show({ kind: "start" });
    setParent(null);
    setCursors([undefined]);
  };

  // What was opened starts at its top, also when the list was scrolled down.
  const opened = useRef<HTMLDivElement>(null);
  const what = JSON.stringify(pane);
  useEffect(() => {
    const el = opened.current;
    const view = el?.closest("main");
    if (el && view && el.getBoundingClientRect().top < view.getBoundingClientRect().top) el.scrollIntoView({ block: "start" });
  }, [what]);

  const empty = noGroupPage("Jobs", signedIn, rooms, go);
  if (empty) return empty;

  if (draft && room && canSubmit) {
    return (
      <Page title={draft.subset ? `Rerun failed ${draft.subset.noun}s` : draft.replay ? "Rerun a job" : "New job"} subtitle={`Runs in ${room.name}, inside an isolated container, within each computer owner's limits.`}
        back={<button className="flex items-center gap-1.5 text-xs text-ink-2 hover:text-ink" onClick={() => setDraft(null)}><Icon.Back size={13} /> Jobs</button>}>
        <JobComposer key={`${room.id}/${draftKey}`} room={room} replay={draft.replay ?? null} subset={draft.subset} dataset={draft.dataset} initialKind={draft.kind} initialRuntime={draft.runtime}
          onCancel={() => setDraft(null)} onSubmitted={openJob} onTrainingSubmitted={() => go("train")} />
      </Page>
    );
  }

  return (
    <Page title="Jobs" subtitle={room ? `Code runs on the computers in ${room.name}, each job in an isolated container: no host files, no network unless allowed.` : undefined}
      actions={<>
        <AlertsSwitch />
        <GroupPicker rooms={rooms} room={room} onChange={changeRoom} />
        {canSubmit && <Button variant="primary" onClick={() => startDraft({})}><Icon.Plus size={14} /> New job</Button>}
      </>}>
      <div className="grid items-start gap-5 @min-[820px]:grid-cols-[minmax(280px,340px)_minmax(0,1fr)] @min-[1200px]:grid-cols-[380px_minmax(0,1fr)]">
        {/* Side by side when there is room; on a narrow window what is open takes the place of the list. */}
        <div className={cx("min-w-0 @min-[820px]:contents", pane.kind !== "start" && "hidden")}>
        <JobList
          title={room ? `Jobs in ${room.name}` : "Jobs"}
          entries={history?.entries ?? null}
          error={jobs.error?.message ?? null}
          selected={selected}
          onSelect={(id) => { show({ kind: "job", id }); setParent(null); }}
          newer={cursors.length > 1 ? () => setCursors(p => p.slice(0, -1)) : undefined}
          older={history?.older ? () => setCursors(p => [...p, history.entries.at(-1)?.id]) : undefined}
          page={cursors.length}
        />
        </div>
        {/* Its own container: what is open here reacts to the width of this pane. */}
        <div ref={opened} className="@container flex min-w-0 scroll-mt-5 flex-col gap-5">
          {pane.kind !== "start" && (
            <button className="flex items-center gap-1.5 self-start text-xs text-ink-2 hover:text-ink @min-[820px]/page:hidden" onClick={() => { show({ kind: "start" }); setParent(null); }}>
              <Icon.Back size={13} /> All jobs
            </button>
          )}
          {pane.kind === "notebook" && room && canSubmit && <NotebookStart key={room.id} room={room} onStarted={openJob} onCancel={() => show({ kind: "start" })} />}
          {pane.kind === "recipe" && room && <JobRecipes key={`${room.id}/${pane.recipe}`} room={room} recipe={pane.recipe} onSubmitted={openJob} onCancel={() => show({ kind: "start" })} />}
          {pane.kind === "job" && (
            detail.error ? <Notice tone="error">{detail.error.message}</Notice>
              : !sel ? <section className="panel p-5 text-xs text-ink-3">Loading job…</section>
              : <JobDetail key={sel.id} job={sel} parent={parent}
                onBackToParent={() => { if (parent) { show({ kind: "job", id: parent }); setParent(null); } }}
                onClose={() => { show({ kind: "start" }); setParent(null); }}
                onChanged={() => { void jobs.refresh(); void detail.refresh(); }}
                onRerun={canSubmit && !sel.spec.env.NC_TRAINING_ROUND ? () => startDraft({ replay: sel }) : undefined}
                onRerunFailed={canSubmit ? () => {
                  const replay = failedOnly(sel);
                  const counts = pieceCounts(sel);
                  if (replay && counts) startDraft({ replay, subset: { count: counts.failed, total: counts.total, noun: counts.noun } });
                } : undefined}
                deviceName={(id) => room?.devices.find((d) => d.id === id)?.name ?? "a computer that left the group"}
                onStage={id => { setParent(sel.id); show({ kind: "job", id }); }}
                onChat={canSubmit ? () => go(`chat/${sel.id}`) : undefined}
                onOpen={id => { setParent(null); show({ kind: "job", id }); }} />
          )}
          {pane.kind === "start" && <StartGallery canSubmit={canSubmit} onDraft={startDraft} onRecipe={(recipe) => show({ kind: "recipe", recipe })} onDatasets={() => go("datasets")} onSchedules={() => go("schedules")}
            onNotebook={() => show({ kind: "notebook" })} go={go} />}
          {pane.kind !== "job" && <LocalWork tasks={local.data ?? null} />}
        </div>
      </div>
    </Page>
  );
}

// ------------------------------------------------------------------ list

type Filter = "all" | "active" | "succeeded" | "failed";
const FILTERS: { id: Filter; label: string; match: (s: JobState) => boolean }[] = [
  { id: "all", label: "All", match: () => true },
  { id: "active", label: "Active", match: (s) => ACTIVE.includes(s) },
  { id: "succeeded", label: "Done", match: (s) => s === "SUCCEEDED" },
  { id: "failed", label: "Failed", match: (s) => s === "FAILED" || s === "LOST" },
];

function JobList({ title, entries, error, selected, onSelect, newer, older, page }: {
  title: string; entries: JobHistoryItem[] | null; error: string | null; selected: string | null;
  onSelect: (id: string) => void; newer?: () => void; older?: () => void; page: number;
}) {
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const q = query.trim().toLowerCase();
  const f = FILTERS.find((x) => x.id === filter)!;
  const shown = (entries ?? []).filter((j) => f.match(j.state) && (!q || j.name.toLowerCase().includes(q) || j.id.startsWith(q) || j.submitter_email.toLowerCase().includes(q) || (j.device_name ?? "").toLowerCase().includes(q)));
  return (
    <section className="panel flex max-h-[460px] min-h-0 flex-col @min-[820px]:sticky @min-[820px]:max-h-none @min-[820px]:top-5 @min-[820px]:h-[calc(100vh-150px)] @min-[820px]:min-h-[480px]" aria-label={title}>
      <div className="flex flex-col gap-2.5 border-b border-line/40 p-3">
        <div className="relative">
          <span className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-ink-3"><Icon.Search size={14} /></span>
          <input className={cx(inputClass, "h-8 pl-8")} placeholder="Search name, ID, person or computer" aria-label="Search jobs" value={query} onChange={(e) => setQuery(e.target.value)} />
        </div>
        <div className="flex rounded-[6px] bg-surface-3 p-0.5" role="radiogroup" aria-label="Show">
          {FILTERS.map((x) => {
            const n = (entries ?? []).filter((j) => x.match(j.state)).length;
            return (
              <button key={x.id} type="button" role="radio" aria-checked={filter === x.id} onClick={() => setFilter(x.id)}
                className={cx("flex h-7 flex-1 items-center justify-center gap-1.5 rounded-[4px] text-xs font-medium transition-colors", filter === x.id ? "bg-raised text-ink shadow-sm" : "text-ink-3 hover:text-ink")}>
                {x.label}<span className="num text-[10px] text-ink-3">{n}</span>
              </button>
            );
          })}
        </div>
      </div>
      <div className="min-h-[200px] flex-1 overflow-y-auto p-1.5">
        {error ? <div className="p-1.5"><Notice tone="error">{error}</Notice></div>
          : !entries ? <p className="px-3 py-4 text-xs text-ink-3">Loading jobs…</p>
          : !shown.length ? <p className="px-3 py-4 text-xs text-ink-3">{entries.length ? "No jobs match." : page > 1 ? "No older jobs." : "No jobs yet. Start one with New job."}</p>
          : <ul className="flex flex-col gap-0.5">{shown.map((j) => {
            const waiting = j.waiting_reason && !TERMINAL.includes(j.state);
            const on = selected === j.id;
            // Where it runs: a batch or sweep runs as its parts (counted on the right), and a job
            // that ended without a computer did not run.
            const getting = waiting ? copying(j.waiting_reason) : null;
            const where = getting ? `copying ${getting.what} to ${j.device_name ?? "it"}, ${Math.round(getting.fraction * 100)}%`
              : waiting ? waitingHeadline(j.waiting_reason!)
              : j.device_name ?? (j.partitions != null ? null : TERMINAL.includes(j.state) ? "did not run" : "not placed yet");
            return (
              <li key={j.id}>
                <button type="button" onClick={() => onSelect(j.id)} aria-current={on ? "true" : undefined}
                  className={cx("w-full rounded-[6px] px-2.5 py-2 text-left transition-colors", on ? "bg-accent-soft" : "hover:bg-surface-2")}>
                  <div className="flex items-start gap-2">
                    <span className="mt-[3px] inline-flex"><StateIcon state={j.state} /></span>
                    <span className="line-clamp-2 min-w-0 flex-1 text-[13px] font-medium text-ink [overflow-wrap:anywhere]" title={j.name}>{j.name}</span>
                  </div>
                  <div className="mt-0.5 flex items-center gap-1.5 pl-[21px] text-[11px] text-ink-3">
                    <span className={cx(j.state === "FAILED" && "text-critical", j.state === "LOST" && "text-throttle")}>{stateLabel(j.state)}</span>
                    {where && <><span aria-hidden>·</span><span className="min-w-0 truncate">{where}</span></>}
                    {j.partitions != null && <><span aria-hidden>·</span><span className="num shrink-0">{j.partitions} {j.plan_kind === "sweep" ? "trials" : j.plan_kind === "batch" ? "items" : "parts"}</span></>}
                    <span className="num ml-auto shrink-0 pl-2">{ago(j.created_at)}</span>
                  </div>
                  {j.progress && !TERMINAL.includes(j.state) && <div className="mt-1.5 pl-[21px]"><ProgressBar fraction={j.progress.fraction} tone="accent" /></div>}
                </button>
              </li>
            );
          })}</ul>}
      </div>
      <div className="flex items-center justify-between gap-2 border-t border-line/40 px-3 py-2">
        <span className="num text-[11px] text-ink-3">{entries ? `${shown.length} of ${entries.length}${page > 1 ? ` · page ${page}` : ""}` : ""}</span>
        <div className="flex gap-1">
          <Button variant="ghost" disabled={!newer} onClick={newer}>Newer</Button>
          <Button variant="ghost" disabled={!older} onClick={older}>Older</Button>
        </div>
      </div>
    </section>
  );
}

// ------------------------------------------------------------------ start

function StartGallery({ canSubmit, onDraft, onRecipe, onDatasets, onSchedules, onNotebook, go }: {
  canSubmit: boolean; onDraft: (d: Draft) => void; onRecipe: (r: Recipe) => void; onDatasets: () => void; onSchedules: () => void;
  onNotebook: () => void; go: (p: string) => void;
}) {
  if (!canSubmit) {
    return (
      <section className="panel p-5">
        <Empty title="Choose a job on the left">You can follow this group's jobs. Ask an owner or admin for the member role to start your own.</Empty>
      </section>
    );
  }
  const code: Tile[] = [
    { icon: RUNTIME_ICON.python(17), title: "Python script", text: "Standard library, Pillow and the Ncompute SDK.", tags: ["Python 3.12"], go: () => onDraft({ kind: "script", runtime: "python" }) },
    { icon: RUNTIME_ICON.node(17), title: "JavaScript", text: "An ES module with Node's built-in modules.", tags: ["Node.js 26"], go: () => onDraft({ kind: "script", runtime: "node" }) },
    { icon: RUNTIME_ICON.bash(17), title: "Shell script", text: "Shell commands with coreutils, awk and python3.", tags: ["Bash 5.2"], go: () => onDraft({ kind: "script", runtime: "bash" }) },
  ];
  const scale: Tile[] = [
    { icon: <Icon.Folder size={17} />, title: "Project folder", text: "Share a folder and run its entry script.", tags: ["Python", "Node.js"], go: () => onDraft({ kind: "project" }) },
    { icon: <Icon.Layers size={17} />, title: "Batch", text: "One run per file or CSV row, spread across computers.", tags: ["Any runtime"], go: () => onDraft({ kind: "batch" }) },
    { icon: <Icon.Grid size={17} />, title: "Parameter sweep", text: "One trial per combination of values; compare results.", tags: ["Any runtime"], go: () => onDraft({ kind: "sweep" }) },
  ];
  const serve: Tile[] = [
    { icon: <Icon.Code size={17} />, title: "Notebook", text: "JupyterLab on a group computer, opened here.", tags: ["Python", "Jupyter"], go: onNotebook },
    { icon: <Icon.Link size={17} />, title: "Web app or API", text: "A script that serves a port, opened here.", tags: ["Any runtime"], go: () => onDraft({ kind: "script", runtime: "python" }) },
    { icon: <Icon.Sparkle size={17} />, title: "AI model or training", text: "Chat models for the group and PyTorch have their own pages.", tags: ["AI"], go: () => go("models") },
  ];
  const ready: Tile[] = [
    { icon: <Icon.Table size={17} />, title: RECIPES.csv.title, text: RECIPES.csv.description, tags: ["No code"], go: () => onRecipe("csv") },
    { icon: <Icon.Image size={17} />, title: RECIPES.images.title, text: RECIPES.images.description, tags: ["No code"], go: () => onRecipe("images") },
    { icon: <Icon.Database size={17} />, title: "Use a dataset", text: "Run a job over a folder the group host keeps.", tags: ["Datasets"], go: onDatasets },
  ];
  return (
    <section className="panel min-w-0">
      <div className="flex min-h-12 items-center justify-between gap-3 border-b border-line/40 px-5 py-2">
        <h2 className="text-[13px] font-semibold text-ink">Start a job</h2>
        <button type="button" onClick={onSchedules} className="flex items-center gap-1.5 text-xs font-medium text-accent hover:underline"><Icon.Calendar size={13} /> Schedule a job</button>
      </div>
      <div className="@container flex flex-col gap-5 p-5">
        <TileGroup label="Write code" tiles={code} />
        <TileGroup label="Scale out" tiles={scale} />
        <TileGroup label="Keep running" tiles={serve} />
        <TileGroup label="Without code" tiles={ready} />
        <p className="text-xs text-ink-3">The runtime, resources and placement can be changed before you submit.</p>
      </div>
    </section>
  );
}

function LocalWork({ tasks }: { tasks: LocalTask[] | null }) {
  return (
    <Card title="Running on this computer" aside={<span className="num">{tasks?.length ?? 0} active</span>}>
      {!tasks?.length ? (
        <p className="text-xs text-ink-3">Nothing from the group is running here. Your sharing limits decide what may run.</p>
      ) : (
        <ul className="grid gap-x-8 gap-y-3 @min-[640px]:grid-cols-2">
          {tasks.map((t) => (
            <li key={t.job_id} className="flex flex-col gap-1.5">
              <div className="flex justify-between gap-3 text-[13px]">
                <span className="truncate font-medium text-ink">{t.name}</span>
                <span className="num shrink-0 text-xs text-ink-3">{t.progress ? `${Math.round(t.progress.fraction * 100)}% · ` : ""}{duration(t.running_for_s)}</span>
              </div>
              {t.progress && <ProgressBar fraction={t.progress.fraction} tone="accent" />}
              <span className="truncate font-mono text-[11px] text-ink-3">{t.image} · {t.container_id?.slice(0, 12) ?? "starting"}</span>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

// ------------------------------------------------------------------ detail

type Tab = "overview" | "output" | "files" | "metrics" | "results" | "stages" | "placement";

function JobDetail({ job, parent, onBackToParent, onClose, onChanged, onRerun, onRerunFailed, onStage, onOpen, onChat, deviceName }: {
  job: JobView; parent: string | null; onBackToParent: () => void; onClose: () => void;
  onChanged: () => void; onRerun?: () => void; onRerunFailed?: () => void; onStage: (id: string) => void;
  onOpen: (id: string) => void; onChat?: () => void; deviceName: (id: string) => string;
}) {
  const [err, setErr] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const stages = !!job.children?.length && !job.spec.plan;
  const metrics = useJobMetrics(job);
  const runs = metrics.data?.runs ?? [];
  const tracked = runs.some((r) => Object.keys(r.series).length > 0);
  const tabs: { id: Tab; label: string; count?: number }[] = [
    { id: "overview", label: "Overview" },
    { id: "output", label: "Output", count: job.log_tail.length || undefined },
    { id: "files", label: "Files" },
    ...(tracked && job.kind !== "group" ? [{ id: "metrics" as const, label: "Metrics" }] : []),
    ...(job.spec.plan ? [{ id: "results" as const, label: job.spec.plan.kind === "sweep" ? "Trials" : "Items", count: job.children?.length }] : []),
    ...(stages ? [{ id: "stages" as const, label: "Stages", count: job.children!.length }] : []),
    { id: "placement", label: "Placement" },
  ];
  const [tab, setTab] = useState<Tab>(job.spec.plan && TERMINAL.includes(job.state) ? "results" : "overview");
  const rid = runtimeOf(job.spec);
  const rt = runtimeById(rid);
  const known = job.spec.image === rt.image || rid === "bash";
  const where = job.lease_holder_name ?? job.executions.at(-1)?.device_name ?? null;
  const ran = job.started_at ? ((job.finished_at ? Date.parse(job.finished_at) : Date.now()) - Date.parse(job.started_at)) / 1000 : null;
  // A finished batch or sweep: how its items or trials ended, and the ones to run again.
  const counts = TERMINAL.includes(job.state) ? pieceCounts(job) : null;
  const getting = copying(job.waiting_reason);
  const rerunFailed = counts && counts.failed > 0 && onRerunFailed && failedOnly(job) ? onRerunFailed : undefined;
  const only = job.spec.placement.only_devices ?? [];

  const copyId = async () => {
    try { await navigator.clipboard.writeText(job.id); setCopied(true); setTimeout(() => setCopied(false), 1500); } catch { /* selectable */ }
  };

  return (
    <>
      <section className="panel min-w-0">
        <div className="flex flex-wrap items-start gap-4 px-5 pb-3 pt-4">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-[8px] bg-surface-3 text-ink-2">{RUNTIME_ICON[rid](18)}</span>
          <div className="min-w-[240px] flex-1">
            {parent && <button className="mb-1 flex items-center gap-1 text-[11px] text-ink-2 hover:text-ink" onClick={onBackToParent}><Icon.Back size={11} /> Back to the whole job</button>}
            <div className="flex flex-wrap items-center gap-2.5">
              <h2 className="min-w-0 text-[17px] font-semibold tracking-[-0.01em] text-ink [overflow-wrap:anywhere]">{job.name}</h2>
              <JobChip state={job.state} />
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-ink-2">
              <button className="flex items-center gap-1 font-mono text-ink-3 hover:text-ink" onClick={copyId} title="Copy job ID">{jobShortId(job.id)} {copied ? <Icon.Check size={11} /> : <Icon.Copy size={11} />}</button>
              <span aria-hidden>·</span><span>{rt.name} {known ? rt.version : ""}</span>
              {where && <><span aria-hidden>·</span><span>{where}</span></>}
              <span aria-hidden>·</span><span>{ago(job.created_at)} by {job.submitter_email}</span>
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {rerunFailed && counts && <Button variant="primary" onClick={rerunFailed}><Icon.Refresh size={13} /> Rerun {pieces(counts.failed, counts.noun)}</Button>}
            {onRerun && <Button onClick={onRerun}><Icon.Refresh size={13} /> {rerunFailed ? "Rerun all" : "Rerun"}</Button>}
            {!TERMINAL.includes(job.state) && <Button variant="danger" title={job.spec.service ? "Stop without keeping its files" : undefined}
              onClick={() => api.cancelJob(job.id).then(onChanged).catch((e) => setErr(String(e)))}>Cancel</Button>}
            <button className="flex size-8 items-center justify-center rounded-[6px] text-ink-3 hover:bg-surface-3 hover:text-ink" onClick={onClose} aria-label="Close job" title="Close"><Icon.X size={14} /></button>
          </div>
        </div>
        {job.progress && (
          <div className="flex items-center gap-3 px-5 pb-3">
            <div className="flex-1"><ProgressBar fraction={job.progress.fraction} tone="accent" /></div>
            <span className="num w-10 text-right text-xs text-ink-2">{Math.round(job.progress.fraction * 100)}%</span>
          </div>
        )}
        <div role="tablist" aria-label="Job details" className="flex gap-1 overflow-x-auto border-t border-line/40 px-3">
          {tabs.map((t) => (
            <button key={t.id} type="button" role="tab" aria-selected={tab === t.id} onClick={() => setTab(t.id)}
              className={cx("relative flex h-11 shrink-0 items-center gap-1.5 px-3 text-[13px] transition-colors", tab === t.id ? "font-medium text-ink" : "text-ink-2 hover:text-ink")}>
              {t.label}{t.count != null && <span className="num rounded-[4px] bg-surface-3 px-1 text-[10px] text-ink-3">{t.count}</span>}
              {tab === t.id && <span className="absolute inset-x-2 bottom-0 h-[2px] rounded-[1px] bg-accent" aria-hidden />}
            </button>
          ))}
        </div>
      </section>

      {err && <Notice tone="error">{err}</Notice>}
      {counts && counts.failed > 0 && (
        <Notice tone={counts.ok ? "warn" : "error"}>
          {counts.ok} of {pieces(counts.total, counts.noun)} succeeded{counts.stopped ? `, ${counts.stopped} ${counts.stopped === 1 ? "was" : "were"} stopped early` : ""}; {counts.failed} did not. Their results are kept; open {counts.noun === "trial" ? "Trials" : "Items"} to see why the others failed{rerunFailed ? `, then rerun only those ${counts.failed === 1 ? "one" : counts.failed}` : ""}.
        </Notice>
      )}
      {job.waiting_reason && !TERMINAL.includes(job.state) && (getting ? (
        <section className="panel flex flex-col gap-2.5 p-5" aria-label="Copying files">
          <div className="flex items-baseline justify-between gap-3 text-[13px]">
            <h2 className="min-w-0 truncate font-semibold text-ink">Copying {getting.what} to {job.lease_holder_name ?? "the computer"}</h2>
            <span className="num shrink-0 text-xs text-ink-2">{getting.amount}</span>
          </div>
          <ProgressBar fraction={getting.fraction} tone="accent" />
          <p className="text-xs text-ink-3">From another computer of the group. The program starts when everything is there.</p>
        </section>
      ) : <WaitingExplainer reason={job.waiting_reason} />)}

      {tab === "overview" && (
        <div className="grid items-stretch gap-5 @min-[640px]:grid-cols-2">
          {job.spec.service && <div className="@min-[640px]:col-span-2"><ServiceCard job={job} onChanged={onChanged} onChat={onChat} /></div>}
          <Card title="Run">
            <KV rows={[
              ["Runtime", known ? `${rt.name} ${rt.version}` : job.spec.image],
              ["Runs", job.spec.project?.entry ?? (job.spec.command.join(" ") || "main.py")],
              ["Computers", only.length ? only.map(deviceName).join(", ") : job.spec.placement.pin_device ? deviceName(job.spec.placement.pin_device) : "Any in the group"],
              ["Resources", `${job.spec.resources.cpu_millicores / 1000} ${job.spec.resources.cpu_millicores === 1000 ? "core" : "cores"} · ${bytes(job.spec.resources.memory_bytes, 0)}${job.spec.resources.gpu ? ` · ${bytes(job.spec.resources.gpu.vram_bytes, 0)} GPU memory` : ""}`],
              ["Priority", { low: "Low · gives way to other work", normal: "Normal", high: "High" }[job.spec.priority ?? "normal"]],
              ...(job.environment ? [["Packages", packagesLine(job.environment)] as [string, string]] : []),
              ["Attempt", `${job.attempts} of ${job.max_retries + 1} · epoch ${job.epoch}`],
              ["Started", job.started_at ? new Date(job.started_at).toLocaleString([], { dateStyle: "medium", timeStyle: "medium" }) : "—"],
              ["Run time", ran != null ? duration(ran) : "—"],
            ]} />
          </Card>
          <Card title="Result" aside={job.result != null && !job.spec.plan ? <ResultDownload job={job} /> : undefined}>
            {job.error ? <Notice tone="error">{job.error}</Notice>
              : job.spec.plan ? <p className="text-xs text-ink-2">Each {job.spec.plan.kind === "sweep" ? "trial" : "item"} has its own result. <button className="font-medium text-accent hover:underline" onClick={() => setTab("results")}>Open {job.spec.plan.kind === "sweep" ? "trials" : "items"}</button></p>
              : job.result != null ? <pre className="max-h-64 overflow-auto rounded-[6px] bg-surface-2 p-3 font-mono text-[11px] leading-5 text-ink">{JSON.stringify(job.result, null, 2)}</pre>
              : <p className="text-xs text-ink-3">{TERMINAL.includes(job.state) ? "This job reported no result." : "The result appears here when the job finishes."}</p>}
          </Card>
          <div className="@min-[640px]:col-span-2">
            <Card title="Executions" pad={false}>
              <TableWrap><table className="w-full text-xs">
                <thead className="text-left text-ink-2"><tr>
                  <th className="px-5 py-2 font-medium">Epoch</th><th className="px-5 py-2 font-medium">Computer</th><th className="px-5 py-2 font-medium">State</th>
                  <th className="px-5 py-2 text-right font-medium">Exit</th><th className="px-5 py-2 text-right font-medium">Time</th><th className="px-5 py-2 font-medium">Note</th>
                </tr></thead>
                <tbody>
                  {job.executions.length === 0 && <tr><td colSpan={6} className="px-5 py-3 text-ink-3">{job.children?.length ? "Each part has its own runs." : TERMINAL.includes(job.state) ? "Did not run." : "Not started yet."}</td></tr>}
                  {job.executions.map((e) => (
                    <tr key={e.epoch} className="border-t border-line/60">
                      <td className="num px-5 py-2 text-ink">{e.epoch}</td>
                      <td className="px-5 py-2 text-ink">{e.device_name}</td>
                      <td className="px-5 py-2 text-ink-2">{e.state.toLowerCase()}</td>
                      <td className="num px-5 py-2 text-right text-ink-2">{e.exit ? `${e.exit.exit_code}${e.exit.oom_killed ? " (out of memory)" : ""}` : "—"}</td>
                      <td className="num px-5 py-2 text-right text-ink-2">{e.exit ? `${(e.exit.duration_ms / 1000).toFixed(1)} s` : "—"}</td>
                      <td className="px-5 py-2 text-ink-3">{e.reason ?? ""}</td>
                    </tr>
                  ))}
                </tbody>
              </table></TableWrap>
            </Card>
          </div>
          {(!!job.after_steps?.length || !!job.next_steps?.length) && (
            <div className="@min-[640px]:col-span-2">
              <Card title="Pipeline">
                <div className="grid gap-4 text-xs @min-[520px]:grid-cols-2">
                  <StepList title="Runs after" empty="Nothing: it is the first step." steps={job.after_steps ?? []} onOpen={onOpen} />
                  <StepList title="Then" empty="Nothing runs after it." steps={job.next_steps ?? []} onOpen={onOpen} />
                </div>
              </Card>
            </div>
          )}
          {!!job.objects?.length && (
            <div className="@min-[640px]:col-span-2">
              <Card title="Objects published">
                <ul className="flex flex-col gap-1 text-xs">
                  {job.objects.map((o) => (
                    <li key={o.id} className="num flex justify-between gap-3">
                      <span className="font-mono text-ink">{o.name}</span>
                      <span className="text-ink-2">{bytes(o.size_bytes)} · {o.holders.length} {o.holders.length === 1 ? "holder" : "holders"}</span>
                    </li>
                  ))}
                </ul>
              </Card>
            </div>
          )}
        </div>
      )}

      {tab === "output" && (
        <Card title="Output" aside={<span>last {job.log_tail.length} lines</span>} pad={false}>
          <pre className="max-h-[560px] min-h-[240px] overflow-auto bg-surface-2 px-5 py-4 font-mono text-[12px] leading-5 text-ink">{job.log_tail.length ? job.log_tail.join("\n") : "No output yet."}</pre>
        </Card>
      )}
      {tab === "files" && <JobFilesPanel job={job} />}
      {tab === "metrics" && <RunMetricsPanel runs={runs} />}
      {tab === "results" && job.spec.plan && (
        <div className="flex flex-col gap-5">
          {tracked && job.spec.plan.kind === "sweep" && <TrialMetrics job={job} runs={runs} onStage={onStage} />}
          <PlanResults job={job} onStage={onStage} />
        </div>
      )}
      {tab === "stages" && (
        <Card title="Stages">
          <ul className="flex flex-col gap-3 text-xs">
            {job.children!.map((c) => (
              <li key={c.id} className="flex flex-col gap-1.5">
                <div className="flex items-center justify-between gap-3">
                  <button type="button" className="flex items-center gap-2 font-medium text-ink hover:underline" onClick={() => onStage(c.id)}>
                    <StateIcon state={c.state} />{c.kind === "reduce" ? "Reduce" : `Partition ${(c.partition ?? 0) + 1}`}
                  </button>
                  <span className="text-ink-3">{stateLabel(c.state)}{c.lease_holder_name ? ` · ${c.lease_holder_name}` : ""}</span>
                </div>
                <ProgressBar fraction={c.state === "SUCCEEDED" ? 1 : (c.fraction ?? 0)} />
                {c.error && <span className="text-[11px] text-ink-3">{c.error}</span>}
              </li>
            ))}
          </ul>
        </Card>
      )}
      {tab === "placement" && <Placement job={job} />}
    </>
  );
}

/** The jobs before or after one job of a pipeline, each opening its own detail. */
function StepList({ title, empty, steps, onOpen }: { title: string; empty: string; steps: StepView[]; onOpen: (id: string) => void }) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="font-medium text-ink-2">{title}</span>
      {steps.length === 0 && <span className="text-ink-3">{empty}</span>}
      {steps.map((st) => (
        <button key={st.id} type="button" className="flex items-center justify-between gap-3 rounded-[6px] px-2 py-1 text-left hover:bg-surface-2" onClick={() => onOpen(st.id)}>
          <span className="flex min-w-0 items-center gap-2 text-ink"><StateIcon state={st.state} /><span className="truncate">{st.name}</span></span>
          <span className="shrink-0 text-ink-3">{stateLabel(st.state)}</span>
        </button>
      ))}
    </div>
  );
}

/** "pandas, numpy · ready, 48 MiB on 2 computers" */
function packagesLine(env: EnvironmentView): string {
  const where = `on ${env.holders} computer${env.holders === 1 ? "" : "s"}`;
  const state = env.state === "ready" ? `ready${env.size_bytes != null ? `, ${bytes(env.size_bytes)}` : ""} ${where}`
    : env.state === "installing" ? "being installed for the group" : "could not be installed";
  return `${env.summary} · ${state}`;
}

function Placement({ job }: { job: JobView }) {
  const d = job.decision;
  return (
    <Card title="Why it runs where it runs" pad={!d}>
      {!d ? (
        <p className="text-xs text-ink-3">The scheduler has not placed this job yet.</p>
      ) : (
        <>
          <p className="px-5 pt-4 text-[13px] text-ink">{d.summary}</p>
          <table className="mt-3 w-full text-xs">
            <thead>
              <tr className="text-left text-ink-2">
                <th className="px-5 py-2 font-medium">Computer</th>
                <th className="px-5 py-2 text-right font-medium" title="Estimated completion time">Finish in</th>
                <th className="px-5 py-2 text-right font-medium">Score</th>
                <th className="px-5 py-2 font-medium">Why</th>
              </tr>
            </thead>
            <tbody>
              {d.candidates.map((c) => (
                <tr key={c.device_id} className={cx("border-t border-line/60 align-top", d.chosen === c.device_id && "bg-accent-soft")}>
                  <td className="px-5 py-2 text-ink"><span className="flex items-center gap-1.5">{c.name}{d.chosen === c.device_id && <span className="text-accent"><Icon.Check size={12} /></span>}</span></td>
                  <td className="num px-5 py-2 text-right text-ink-2">{c.terms ? `${c.terms.ect_s.toFixed(1)} s` : "—"}</td>
                  <td className="num px-5 py-2 text-right text-ink-2">{c.terms ? c.terms.score.toFixed(2) : "—"}</td>
                  <td className="px-5 py-2 text-ink-2">
                    {c.eligible && c.terms
                      ? `start ${c.terms.startup_s.toFixed(0)} s + compute ${c.terms.compute_s.toFixed(0)} s; load ${c.terms.utilization_penalty.toFixed(2)}, heat ${c.terms.thermal_penalty.toFixed(2)}, reliability ${c.terms.reliability_penalty.toFixed(2)}, sensors ${c.terms.confidence_penalty.toFixed(2)}`
                      : c.rejections.map((r) => explainReason(r).text).join("; ")}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </Card>
  );
}

/** "Notify me when my jobs finish": a desktop notification, also while the window is in the tray. */
function AlertsSwitch() {
  const [on, setOn] = useJobAlertsSetting();
  return (
    <label className="flex h-8 items-center gap-2.5 rounded-[6px] bg-surface px-2.5 text-xs text-ink-2" title="A desktop notification when a job you submitted finishes, also while Ncompute is in the tray">
      Notify when done
      <Toggle label="Notify me when my jobs finish" checked={on} onChange={setOn} />
    </label>
  );
}
