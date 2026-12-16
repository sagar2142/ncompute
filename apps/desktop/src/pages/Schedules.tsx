import { useRef, useState, type FormEvent } from "react";
import { Icon } from "../components/icons";
import { Button, Card, Empty, Field, inputClass, Notice, Tag } from "../components/ui";
import { api } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import type { Automation, AutomationDraft, JobHistoryItem, RoomView } from "../lib/types";

function when(value: string | null) {
  return value ? new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }) : "None";
}

/** Schedules and workflows of a group, and its training runs (`training_rounds`). */
export function useAutomations(room: RoomView) {
  return usePoll(() => api.automations(room.id), 3000, [room.id], "automations");
}

/** Schedules, workflows or training runs, with the jobs each one started and what can be done with it. */
export function AutomationList({ items, room, onJob, onChanged }: { items: Automation[]; room: RoomView; onJob: (id: string) => void; onChanged: () => Promise<void> }) {
  const { status } = useAgent();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const caller = room.members.find(member => member.email === status?.control_plane.signed_in_as)?.account_id;
  const manager = room.my_role === "owner" || room.my_role === "admin";
  async function change(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try { await action(); await onChanged(); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  }
  return (
    <>
      {error && <div className="p-5 pb-0"><Notice tone="error">{error}</Notice></div>}
      <ul className="divide-y divide-line/60">{items.map(item => {
        const running = item.status === "starting" || item.status === "running";
        const owned = item.owner_id === caller;
        const training = !!item.training_rounds;
        const count = item.training_rounds ?? item.templates.length;
        const stepLabel = training ? "Round" : "Step";
        return <li key={item.id} className="flex flex-col gap-2 px-5 py-3.5">
          <div className="flex items-start gap-3">
            <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-surface-3 text-ink-2">{training ? <Icon.Network size={16} /> : <Icon.Calendar size={16} />}</span>
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2"><span className="truncate text-[13px] font-medium text-ink">{item.name}</span><Tag tone={item.status === "failed" ? "warn" : running ? "accent" : "neutral"}>{item.status}</Tag></div>
              <div className="mt-0.5 text-xs text-ink-3">{count} {training ? (count === 1 ? "round" : "rounds") : (count === 1 ? "step" : "steps")}{running ? ` · ${stepLabel} ${item.step + 1} running` : !training ? ` · next ${when(item.next_at)}` : ""}</div>
              {item.message && <p className="mt-1 text-xs text-ink-2">{item.message}</p>}
            </div>
          </div>
          <div className="flex flex-wrap gap-1.5 pl-12">
            {item.jobs.slice(0, item.step + 1).map((job, i) => <Button key={job} variant="ghost"
              disabled={item.status === "starting" && i === item.step} onClick={() => onJob(job)}>{stepLabel} {i + 1}</Button>)}
            {owned && room.my_role !== "viewer" && <Button disabled={busy || running} onClick={() => change(() => api.runSchedule(room.id, item.id))}>{training ? "Run again" : "Run now"}</Button>}
            {owned && training && item.status === "failed" && room.my_role !== "viewer" && <Button disabled={busy} onClick={() => change(() => api.resumeTraining(room.id, item.id))}>Retry round</Button>}
            {(owned || manager) && <Button variant="ghost" disabled={busy || running} onClick={() => change(() => api.removeSchedule(room.id, item.id))}>Remove</Button>}
          </div>
        </li>;
      })}</ul>
    </>
  );
}

export function Schedules({ room, history, onJob, onTraining }: { room: RoomView; history: JobHistoryItem[]; onJob: (id: string) => void; onTraining: () => void }) {
  const schedules = useAutomations(room);
  const items = schedules.data?.filter(item => !item.training_rounds) ?? [];
  const training = (schedules.data?.length ?? 0) - items.length;
  const [name, setName] = useState("");
  const [steps, setSteps] = useState([""]);
  const [start, setStart] = useState("");
  const [repeat, setRepeat] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const request = useRef<AutomationDraft | null>(null);
  const candidates = history.filter(job => job.state === "SUCCEEDED");

  async function change(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try { await action(); await schedules.refresh(); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  }

  function save(event: FormEvent) {
    event.preventDefault();
    void change(async () => {
      const next = start ? new Date(start) : new Date();
      if (isNaN(next.getTime())) throw new Error("Enter a valid start time.");
      request.current ??= { id: crypto.randomUUID(), name: name.trim(), templates: steps, next_at: next.toISOString(), repeat_minutes: repeat || null };
      await api.schedule(room.id, request.current);
      request.current = null;
      setName(""); setSteps([""]); setStart(""); setRepeat(0);
    });
  }

  const form = (
    <Card title="New schedule">
      <form onSubmit={save} className="flex flex-col gap-3">
        {error && <Notice tone="error">{error}</Notice>}
        <Field label="Name"><input className={inputClass} required maxLength={80} value={name} disabled={busy} onChange={e => { setName(e.target.value); request.current = null; }} /></Field>
        {steps.map((job, index) => <div key={index} className="flex items-end gap-2">
          <div className="min-w-0 flex-1"><Field label={`Step ${index + 1}`}>
            <select className={inputClass} required value={job} disabled={busy} onChange={e => {
              setSteps(old => old.map((step, i) => index === i ? e.target.value : step)); request.current = null;
            }}>
              <option value="">Choose a completed job</option>
              {candidates.filter(job => steps.length === 1 || !job.partitions).map(job => <option key={job.id} value={job.id}>{job.name}</option>)}
            </select>
          </Field></div>
          {index > 0 && <button type="button" aria-label={`Remove step ${index + 1}`} title="Remove step" disabled={busy}
            className="flex size-9 items-center justify-center rounded-[6px] text-ink-3 hover:bg-surface-3 hover:text-ink"
            onClick={() => { setSteps(old => old.filter((_, i) => i !== index)); request.current = null; }}><Icon.X size={14} /></button>}
        </div>)}
        <div>
          <Button variant="ghost" disabled={busy || steps.length >= 6 || !candidates.some(job => !job.partitions) || steps.some(id => candidates.find(job => job.id === id)?.partitions != null)}
            onClick={() => { setSteps(old => [...old, ""]); request.current = null; }}><Icon.Plus size={14} /> Add a step</Button>
        </div>
        <div className="grid gap-3 @min-[520px]:grid-cols-2">
          <Field label="Start" hint="Empty: queue now.">
            <input type="datetime-local" className={inputClass} disabled={busy} value={start} onChange={e => { setStart(e.target.value); request.current = null; }} />
          </Field>
          <Field label="Repeat">
            <select className={inputClass} disabled={busy} value={repeat} onChange={e => { setRepeat(+e.target.value); request.current = null; }}>
              <option value={0}>Once</option><option value={60}>Hourly</option><option value={1440}>Daily</option><option value={10080}>Weekly</option>
            </select>
          </Field>
        </div>
        <div><Button type="submit" variant="primary" disabled={busy || !steps.every(Boolean)}>Save schedule</Button></div>
        <p className="text-[11px] leading-relaxed text-ink-3">Later steps reuse completed single jobs. The outputs of the previous step are under <code>/nc/in/project/previous</code>.</p>
      </form>
    </Card>
  );

  return (
    <div className="grid items-stretch gap-5 @min-[820px]:grid-cols-[minmax(0,1fr)_400px]">
      <Card title="Schedules & workflows" pad={false}
        aside={training > 0 ? <button type="button" className="font-medium text-accent hover:underline" onClick={onTraining}>{training} training {training === 1 ? "run" : "runs"} under AI → Train</button> : undefined}>
        {schedules.error ? <div className="p-5"><Notice tone="error">{schedules.error.status === 404 ? "Update the group host to schedule jobs." : schedules.error.message}</Notice></div>
          : !schedules.data ? <p className="p-5 text-xs text-ink-3">Loading…</p>
          : !items.length ? <div className="p-5"><Empty title="Nothing scheduled">Repeat a completed job on a timetable, or chain jobs into a workflow.</Empty></div>
          : <AutomationList items={items} room={room} onJob={onJob} onChanged={schedules.refresh} />}
      </Card>
      {room.my_role !== "viewer" && !schedules.error && form}
    </div>
  );
}
