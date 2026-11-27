import { useRef, useState, type FormEvent } from "react";
import { Button, Card, Field, inputClass, Notice } from "../components/ui";
import { api } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import type { AutomationDraft, JobHistoryItem, RoomView } from "../lib/types";

function when(value: string | null) {
  return value ? new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }) : "None";
}

export function Schedules({ room, history, onJob }: { room: RoomView; history: JobHistoryItem[]; onJob: (id: string) => void }) {
  const { status } = useAgent();
  const schedules = usePoll(() => api.automations(room.id), 2000);
  const [name, setName] = useState("");
  const [steps, setSteps] = useState([""]);
  const [start, setStart] = useState("");
  const [repeat, setRepeat] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const request = useRef<AutomationDraft | null>(null);
  const candidates = history.filter(job => job.state === "SUCCEEDED");
  const caller = room.members.find(member => member.email === status?.control_plane.signed_in_as)?.account_id;
  const manager = room.my_role === "owner" || room.my_role === "admin";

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

  return (
    <Card title="Schedules & workflows">
      <div className="space-y-4">
        {schedules.error && <Notice tone="error">{schedules.error.status === 404 ? "Update the group host to schedule jobs." : schedules.error.message}</Notice>}
        {error && <Notice tone="error">{error}</Notice>}
        {room.my_role !== "viewer" && !schedules.error && <form onSubmit={save} className="space-y-3">
          <Field label="Workflow name"><input className={inputClass} required maxLength={80} value={name} disabled={busy} onChange={e => { setName(e.target.value); request.current = null; }} /></Field>
          <div className="space-y-2">
            {steps.map((job, index) => <div key={index} className="flex items-end gap-2">
              <div className="min-w-0 flex-1"><Field label={`Step ${index + 1}`}>
                <select className={inputClass} required value={job} disabled={busy} onChange={e => {
                  setSteps(old => old.map((step, i) => index === i ? e.target.value : step)); request.current = null;
                }}>
                  <option value="">Choose a completed job</option>
                  {candidates.filter(job => steps.length === 1 || !job.partitions).map(job => <option key={job.id} value={job.id}>{job.name}</option>)}
                </select>
              </Field></div>
              {index > 0 && <Button disabled={busy} onClick={() => { setSteps(old => old.filter((_, i) => i !== index)); request.current = null; }}>Remove</Button>}
            </div>)}
            <Button disabled={busy || steps.length >= 6 || !candidates.some(job => !job.partitions) || steps.some(id => candidates.find(job => job.id === id)?.partitions != null)}
              onClick={() => { setSteps(old => [...old, ""]); request.current = null; }}>Add a step</Button>
            <p className="text-xs text-ink-2">Following steps use inline Python from completed single jobs. Previous outputs are available under <code>/nc/in/project/previous</code>.</p>
          </div>
          <div className="grid gap-2 sm:grid-cols-2">
            <Field label="Start time" hint="Leave empty to queue now.">
              <input type="datetime-local" className={inputClass} disabled={busy} value={start} onChange={e => { setStart(e.target.value); request.current = null; }} />
            </Field>
            <Field label="Repeat">
              <select className={inputClass} disabled={busy} value={repeat} onChange={e => { setRepeat(+e.target.value); request.current = null; }}>
                <option value={0}>Once</option><option value={60}>Hourly</option><option value={1440}>Daily</option><option value={10080}>Weekly</option>
              </select>
            </Field>
          </div>
          <Button type="submit" variant="primary" disabled={busy || !steps.every(Boolean)}>Save schedule</Button>
        </form>}
        {schedules.data?.map(item => {
          const running = item.status === "starting" || item.status === "running";
          const owned = item.owner_id === caller;
          const training = !!item.training_rounds;
          const count = item.training_rounds ?? item.templates.length;
          const stepLabel = training ? "Round" : "Step";
          return <div key={item.id} className="space-y-2 border-t border-line pt-3">
            <div className="flex flex-wrap justify-between gap-2">
              <div className="text-sm font-medium">{item.name}</div>
              <span className="rounded-sm bg-surface-3 px-2 py-0.5 text-xs capitalize">{item.status}</span>
            </div>
            <div className="text-xs text-ink-2">{count} {training ? (count === 1 ? "round" : "rounds") : (count === 1 ? "step" : "steps")}{running ? ` · ${stepLabel} ${item.step + 1} running` : !training ? ` · Next run: ${when(item.next_at)}` : ""}</div>
            {item.message && <p className="text-xs text-ink-2">{item.message}</p>}
            <div className="flex flex-wrap gap-1">
              {item.jobs.slice(0, item.step + 1).map((job, i) => <Button key={job} variant="ghost"
                disabled={item.status === "starting" && i === item.step} onClick={() => onJob(job)}>{stepLabel} {i + 1}</Button>)}
              {owned && room.my_role !== "viewer" && <Button disabled={busy || running} onClick={() => change(() => api.runSchedule(room.id, item.id))}>{training ? "Run again" : "Run now"}</Button>}
              {owned && training && item.status === "failed" && room.my_role !== "viewer" && <Button disabled={busy} onClick={() => change(() => api.resumeTraining(room.id, item.id))}>Retry round</Button>}
              {(owned || manager) && <Button variant="ghost" disabled={busy || running} onClick={() => change(() => api.removeSchedule(room.id, item.id))}>{training ? "Remove training run" : "Remove schedule"}</Button>}
            </div>
          </div>;
        })}
      </div>
    </Card>
  );
}
