import { useState } from "react";
import { ServerChip } from "../pages/AiModels";
import { api } from "../lib/api";
import { explainWaiting } from "../lib/explain";
import { ago, bytes } from "../lib/format";
import { missingRights, modelName } from "../lib/models";
import { copyOf, modelRequest, taughtOf } from "../lib/services";
import { usePoll } from "../lib/store";
import { ableToTeach, helpedBy, helperSpec, isSmall, sharedVram, taughtNeeds, taughtStatus, teachNeeds, verdict } from "../lib/teach";
import type { GroupModels, RoomView, TaughtModel, TeachReport } from "../lib/types";
import { Icon } from "./icons";
import { AllowModels, Option } from "./ModelStart";
import { placementFor } from "./ServicePanel";
import { StepChart } from "./StepChart";
import { Bar, Button, Modal, Notice } from "./ui";
import { WaitingReasons } from "./WaitingExplainer";

/** The group's taught models, and those being taught. */
export function TaughtModels({ room, models, go, onChanged }: { room: RoomView; models: GroupModels; go: (p: string) => void; onChanged: () => Promise<void> }) {
  const [open, setOpen] = useState<string | null>(null);
  return (
    <ul className="divide-y divide-line/60">
      {(models.taught ?? []).map((t) => (
        <Row key={t.job} taught={t} room={room} models={models} go={go} onChanged={onChanged} open={open === t.job} onOpen={() => setOpen(open === t.job ? null : t.job)} />
      ))}
    </ul>
  );
}

function Row({ taught: t, room, models, go, onChanged, open, onOpen }: {
  taught: TaughtModel; room: RoomView; models: GroupModels; go: (p: string) => void; onChanged: () => Promise<void>; open: boolean; onOpen: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);
  const [adding, setAdding] = useState(false);
  // Computers asked to help, until they do.
  const [asked, setAsked] = useState<string[]>([]);
  const status = taughtStatus(t);
  const done = t.state === "SUCCEEDED";
  const running = !done && t.state !== "FAILED";
  const server = models.servers.find((s) => s.model === t.name && s.can_use && !s.stopping && s.state !== "FAILED");
  const waiting = status.waiting ? explainWaiting(status.waiting) : null;
  const missing = missingRights(status.waiting ?? "");
  const learned = verdict(t.result);
  const helpers = t.helpers ?? [];
  const coming = running ? asked.filter((n) => !helpers.includes(n)) : [];
  // It trains now and the group host can share it (it says who helps): others could help.
  const onCard = !!t.device_name && sharedVram(room, room.devices.find((d) => d.name === t.device_name)?.id ?? "-") > 0;
  const others = running && t.mine && t.helpers && t.progress && t.device_name
    ? ableToTeach(room, t.base, onCard, copyOf(models.copies, t.base)?.size_bytes).filter((d) => ![t.device_name, ...helpers, ...coming].includes(d.device.name)) : [];
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setErr(null);
    try { await f(); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };

  /** Chat with it: where it runs already, else started with what its model needs. */
  const chat = async () => {
    if (server) { go(`chat/${server.id}`); return; }
    const copy = copyOf(models.copies, t.base, t.result?.revision);
    const { needs } = taughtNeeds(t.base, sharedVram(room, ""), null, copy?.size_bytes);
    const req = modelRequest(t.base, { ...needs, cpu: 2, share: "group", where: placementFor(""), small: isSmall(t.base, needs.vramMiB, copy?.size_bytes) }, copy?.download ?? null, taughtOf(t));
    const id = "job" in req ? (await api.submitJob(room.id, req.job)).id
      : (await api.submitPipeline(room.id, req.pipeline)).steps.find((s) => s.key === "serve")!.job.id;
    go(`chat/${id}`);
  };

  const line = [
    `From ${modelName(t.base).name}`,
    t.result && `${t.result.examples} ${t.result.examples === 1 ? "example" : "examples"}`,
    `${done ? "taught" : "started"} by ${t.mine ? "you" : t.taught_by} ${ago(t.finished_at ?? t.created_at)}`,
    running && t.device_name && `on ${[t.device_name, ...helpers].join(" and ")}`,
    done && t.size_bytes && `${bytes(t.size_bytes)} on ${t.computers.join(", ") || "no computer that is in the group now"}`,
  ].filter(Boolean).join(" · ");
  return (
    <li className="flex flex-col gap-3 px-5 py-4">
      <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-3">
        <div className="min-w-[220px] flex-1">
          <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1">
            <span className="min-w-0 text-[14px] font-semibold text-ink [overflow-wrap:anywhere]">{t.name}</span>
            <ServerChip status={status} />
          </div>
          <div className="num mt-1 text-xs text-ink-2">{line}</div>
          {done && learned && <div className="num mt-0.5 text-xs text-ink-2">{learned}</div>}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {done && room.my_role !== "viewer" && <Button variant="primary" disabled={busy || !t.computers.length} onClick={() => void act(chat)}><Icon.Chat size={13} /> Chat</Button>}
          {done && t.result && <Button aria-expanded={open} onClick={onOpen}>{open ? "Hide what it learned" : "What it learned"}</Button>}
          {others.length > 0 && <Button disabled={busy} title="Share the work with another computer, so that it is done sooner" onClick={() => setAdding(true)}><Icon.Plus size={13} /> Add a computer</Button>}
          {running && t.can_remove && <Button disabled={busy} onClick={() => void act(async () => { await api.cancelJob(t.job); await onChanged(); })}><Icon.Stop size={13} /> Stop</Button>}
          <Button variant="ghost" title="Open it as a job: output, curves and files" onClick={() => go(`workloads/${t.job}`)}>Details</Button>
          {done && t.can_remove && !t.in_use && <Button variant="ghost" onClick={() => setRemoving(true)}>Remove</Button>}
        </div>
      </div>
      {status.progress !== undefined && <Bar value={status.progress} max={1} tone="accent" />}
      {status.detail && (t.state === "FAILED" ? <Notice tone="error">{status.detail}</Notice> : <p className="num text-xs text-ink-2">{status.detail}</p>)}
      {coming.length > 0 && <p className="text-xs text-ink-2">{coming.join(" and ")} {coming.length === 1 ? "gets" : "get"} ready to help: loading the model takes a minute or more.</p>}
      {waiting && (
        <>
          <p className="text-xs text-ink-2">{waiting.headline}</p>
          {(missing.run || missing.download) && room.my_role !== "viewer"
            ? <AllowModels room={room} missing={missing} packagesOnly={/^Waiting for its .+ packages /.test(status.waiting ?? "")} otherwise={<WaitingReasons explained={waiting} />} />
            : <WaitingReasons explained={waiting} />}
        </>
      )}
      {open && t.result && <Learned job={t.job} report={t.result} />}
      {err && <Notice tone="error">{err}</Notice>}
      {adding && <AddComputer taught={t} able={others} onClose={() => setAdding(false)} onAdd={async (on) => {
        const spec = helperSpec(await api.job(t.job), { device: on.device.id, vramMiB: teachNeeds(t.base, true, on.vramMiB, copyOf(models.copies, t.base)?.size_bytes).vramMiB! });
        if (!spec) throw new Error("This training was started by an older version of the app: it cannot be shared.");
        await api.submitJob(room.id, spec);
        setAsked((old) => [...old, on.device.name]);
        setAdding(false);
        await onChanged();
      }} />}
      {removing && (
        <Modal title={`Remove ${t.name}?`} onClose={() => setRemoving(false)} footer={<>
          <Button onClick={() => setRemoving(false)}>Cancel</Button>
          <Button variant="danger" disabled={busy} onClick={() => void act(async () => { await api.removeModel(room.id, t.job); setRemoving(false); await onChanged(); })}>Remove</Button>
        </>}>
          <p className="text-[13px] leading-relaxed text-ink-2">What it learned is deleted from the group's computers. To get it back, you would have to teach it again.</p>
          {err && <Notice tone="error">{err}</Notice>}
        </Modal>
      )}
    </li>
  );
}

type Able = ReturnType<typeof ableToTeach>[number];

/** Choose one more computer to work on a training that runs. */
function AddComputer({ taught, able, onAdd, onClose }: { taught: TaughtModel; able: Able[]; onAdd: (d: Able) => Promise<void>; onClose: () => void }) {
  const [choice, setChoice] = useState(able[0]?.device.id);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const on = able.find((d) => d.device.id === choice) ?? able[0];
  const add = async () => {
    setBusy(true);
    setErr(null);
    try { await onAdd(on!); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); setBusy(false); }
  };
  return (
    <Modal title={`Add a computer to ${taught.name}`} onClose={onClose} footer={<>
      <Button onClick={onClose}>Cancel</Button>
      <Button variant="primary" disabled={busy || !on} onClick={() => void add()}><Icon.Plus size={13} /> Add</Button>
    </>}>
      <div className="flex flex-col gap-3">
        <div role="radiogroup" aria-label="Computer" className="flex flex-col gap-1.5">
          {able.map((d) => (
            <Option key={d.device.id} on={d === on} onClick={() => setChoice(d.device.id)} title={d.device.name}
              sub={d.vramMiB ? `${bytes(d.vramMiB * 1024 ** 2)} of graphics memory shared` : "Without a graphics card: it helps very little"} />
          ))}
        </div>
        <p className="text-xs leading-relaxed text-ink-2">It gets the model and the examples, then does a part of every step. The training goes on meanwhile, and also when this computer is closed again.</p>
        {!able.length && <Notice>No other computer is free for it now.</Notice>}
        {err && <Notice tone="error">{err}</Notice>}
      </div>
    </Modal>
  );
}

/** Its answers before and after, and how the error fell. */
function Learned({ job, report: r }: { job: string; report: TeachReport }) {
  const metrics = usePoll(() => api.jobMetrics(job), 0, [job]);
  const series = metrics.data?.runs[0]?.series;
  const lines = [
    { id: "check_loss", label: "Error on examples kept aside", points: series?.check_loss ?? [] },
    { id: "loss", label: "Error on what it practised", points: series?.loss ?? [] },
  ].filter((l) => l.points.length > 0);
  return (
    <div className="@container flex flex-col gap-4 rounded-[8px] bg-surface-2 p-4">
      <ul className="flex flex-col gap-4">
        {r.answers.map((a) => (
          <li key={a.ask} className="flex flex-col gap-2">
            <h3 className="text-[13px] font-semibold text-ink [overflow-wrap:anywhere]">{a.ask}</h3>
            <div className="grid gap-2 @min-[560px]:grid-cols-2">
              <Answer label="Before" text={a.before} />
              <Answer label="Now" text={a.after} strong />
            </div>
            {a.wanted && a.wanted.trim() !== a.after.trim() && <p className="text-xs text-ink-2 [overflow-wrap:anywhere]">Your example: {a.wanted}</p>}
          </li>
        ))}
      </ul>
      <p className="text-xs text-ink-2">Small models still make things up: read its answers before you rely on them.</p>
      {lines.length > 0 && (
        <div className="flex flex-col gap-2">
          <h3 className="text-[13px] font-semibold text-ink">Error while it practised (lower is better)</h3>
          <StepChart lines={lines} focus={lines[0]!.id} others="Error on what it practised" height={160} />
        </div>
      )}
      <p className="num text-xs text-ink-2">
        {[`${r.steps} steps in ${Math.max(1, Math.round(r.seconds / 60))} min`, `${Math.round(r.tokens_per_second)} tokens per second`, r.kept_aside > 0 && `version of step ${r.kept_step} kept`,
          helpedBy(r), r.bits === 4 && "held in 4 bits to fit the card", r.cut > 0 && `${r.cut} long ${r.cut === 1 ? "example" : "examples"} cut`, r.left_out > 0 && `${r.left_out} left out`].filter(Boolean).join(" · ")}
      </p>
    </div>
  );
}

function Answer({ label, text, strong = false }: { label: string; text: string; strong?: boolean }) {
  return (
    <div className="rounded-[6px] bg-surface px-3 py-2">
      <div className="text-[11px] font-medium text-ink-3">{label}</div>
      <p className={`mt-0.5 line-clamp-6 whitespace-pre-line text-xs leading-relaxed [overflow-wrap:anywhere] ${strong ? "text-ink" : "text-ink-2"}`}>{text || "(no answer)"}</p>
    </div>
  );
}
