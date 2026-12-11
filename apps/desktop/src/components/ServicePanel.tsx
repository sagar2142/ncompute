import { useEffect, useState, type ReactNode } from "react";
import { api, openLocalUrl } from "../lib/api";
import { DEFAULT_MODEL, MODELS, modelOf, modelRequest, notebookSpec, serviceKind, serviceUrl, validModelId } from "../lib/services";
import { usePoll } from "../lib/store";
import type { JobView, RoomView, ServiceShare } from "../lib/types";
import { Icon } from "./icons";
import { Button, Card, Field, inputClass, KV, Notice, Toggle } from "./ui";

const ACTIVE = ["PENDING", "SCHEDULED", "RUNNING", "CHECKPOINTING", "MIGRATING"];

/**
 * A running service on the job's page: whether it is ready, a button that opens it here (the
 * app forwards a port of this computer to it), its address, and Stop (keeping its files).
 */
export function ServiceCard({ job, onChanged }: { job: JobView; onChanged: () => void }) {
  const kind = serviceKind(job);
  const active = ACTIVE.includes(job.state);
  const status = usePoll(() => (active ? api.serviceStatus(job.id) : Promise.resolve(null)), 3000, [job.id, active]);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  if (!kind || !job.spec.service) return null;
  const st = status.data;
  const forward = st?.forward ?? null;
  const url = forward ? serviceUrl(job, forward.url) : null;
  const shared = job.spec.service.share === "group";

  const open = async (browser: boolean) => {
    setBusy(true);
    setErr(null);
    try {
      const fwd = await api.openService(job.id);
      const address = serviceUrl(job, fwd.url);
      if (browser) await openLocalUrl(address);
      else {
        await navigator.clipboard.writeText(address).catch(() => undefined);
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      }
      void status.refresh();
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  const stop = async () => {
    setBusy(true);
    setErr(null);
    try { await api.stopService(job.id); onChanged(); }
    catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };

  const title = kind === "notebook" ? "Notebook" : kind === "model" ? "Shared model" : "Service";
  const state = job.stopping ? "Stopping; its files are being saved"
    : !active ? (job.state === "SUCCEEDED" ? "Stopped; its files are kept" : "Not running")
    : job.state !== "RUNNING" ? "Waiting to start"
    : st?.ready ? `Ready on ${st.holder_name ?? "a computer of the group"}`
    : `Starting on ${job.lease_holder_name ?? "a computer of the group"}…`;
  return (
    <Card title={title} aside={<span className="text-xs text-ink-2">{shared ? "Shared with the group" : "Only your computers"}</span>}>
      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center gap-2 text-[13px] text-ink">
          <span className={st?.ready && active && !job.stopping ? "text-ok" : "text-ink-3"}>{st?.ready && active ? <Icon.Check size={14} /> : <Icon.Spinner size={14} />}</span>
          <span>{state}</span>
        </div>
        {st?.reason && active && !st.ready && <p className="text-xs text-ink-2">{st.reason}</p>}
        {kind === "model" && (
          <KV rows={[
            ["Model", modelOf(job)],
            ["API", url ?? "Open it to get an address on this computer"],
            ["Use it", <span key="use">OpenAI-compatible: <code className="font-mono text-[11px]">base_url</code> = the API address, any API key, model <code className="font-mono text-[11px]">{modelOf(job)}</code></span>],
          ]} />
        )}
        {kind !== "model" && url && <KV rows={[["Address", <code key="u" className="break-all font-mono text-[11px]">{forward!.url}</code>]]} />}
        {forward?.last_error && <Notice tone="warn">Last connection failed: {forward.last_error}</Notice>}
        {err && <Notice tone="error">{err}</Notice>}
        {active && !job.stopping && (
          <div className="flex flex-wrap gap-2">
            {kind === "model"
              ? <Button variant="primary" disabled={busy || !st?.ready} onClick={() => void open(false)}>{copied ? <Icon.Check size={13} /> : <Icon.Copy size={13} />} Copy API address</Button>
              : <Button variant="primary" disabled={busy || !st?.ready} onClick={() => void open(true)}><Icon.Link size={13} /> Open {kind === "notebook" ? "notebook" : "in browser"}</Button>}
            <Button disabled={busy} onClick={() => void stop()}><Icon.Stop size={13} /> Stop and keep files</Button>
          </div>
        )}
        <p className="text-[11px] text-ink-3">
          {kind === "notebook" ? "Runs your code in an isolated container on that computer; files you save in its folder are kept when you stop it."
            : kind === "model" ? "Members open it from this page on their own computer; requests travel over the group's encrypted connections."
            : "The app forwards a port of this computer to it over the group's encrypted connections."}
        </p>
      </div>
    </Card>
  );
}

function numberOr(value: string, fallback: number, min: number, max: number): number {
  const n = Number(value);
  return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
}

function ComputerPicker({ room, value, onChange }: { room: RoomView; value: string; onChange: (id: string) => void }) {
  return (
    <Field label="Computer">
      <select className={inputClass} value={value} onChange={(e) => onChange(e.target.value)}>
        <option value="">Any in the group</option>
        {room.devices.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
      </select>
    </Field>
  );
}

const placementFor = (device: string) => ({
  placement: { prefer_device: null, avoid_devices: [], pin_device: device || null, only_devices: device ? [device] : [] },
});

/** Start JupyterLab on a computer of the group. */
export function NotebookStart({ room, onStarted, onCancel }: { room: RoomView; onStarted: (id: string) => void; onCancel: () => void }) {
  const [device, setDevice] = useState("");
  const [gpu, setGpu] = useState(false);
  const [pytorch, setPytorch] = useState(false);
  const [cpu, setCpu] = useState("2");
  const [memory, setMemory] = useState("4");
  const [packages, setPackages] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const start = async () => {
    setBusy(true);
    setErr(null);
    try {
      const spec = notebookSpec({ gpu, pytorch, cpu: numberOr(cpu, 2, 0.5, 64), memoryGiB: numberOr(memory, 4, 1, 256),
        packages: packages.split(/[\s,]+/).filter(Boolean), where: placementFor(device) });
      const job = await api.submitJob(room.id, spec);
      onStarted(job.id);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); setBusy(false); }
  };
  return (
    <Card title="Start a notebook">
      <div className="flex flex-col gap-4">
        <p className="text-xs text-ink-2">JupyterLab runs on a computer of {room.name} in an isolated container, for you only. It keeps running until you stop it; notebooks you save are kept as the job's files.</p>
        <div className="grid gap-3 sm:grid-cols-3">
          <ComputerPicker room={room} value={device} onChange={setDevice} />
          <Field label="CPU cores"><input className={inputClass} inputMode="decimal" value={cpu} onChange={(e) => setCpu(e.target.value)} /></Field>
          <Field label="Memory (GiB)"><input className={inputClass} inputMode="decimal" value={memory} onChange={(e) => setMemory(e.target.value)} /></Field>
        </div>
        <Field label="More packages" hint="Installed once for the group, like pandas matplotlib scikit-learn.">
          <input className={inputClass} value={packages} placeholder="pandas matplotlib" onChange={(e) => setPackages(e.target.value)} />
        </Field>
        <div className="flex flex-wrap gap-5">
          <SwitchLabel text="PyTorch"><Toggle checked={pytorch || gpu} disabled={gpu} onChange={setPytorch} label="PyTorch" /></SwitchLabel>
          <SwitchLabel text="GPU (CUDA)"><Toggle checked={gpu} onChange={setGpu} label="GPU (CUDA)" /></SwitchLabel>
        </div>
        {err && <Notice tone="error">{err}</Notice>}
        <div className="flex gap-2">
          <Button variant="primary" disabled={busy} onClick={() => void start()}><Icon.Play size={13} /> Start notebook</Button>
          <Button variant="ghost" onClick={onCancel}>Cancel</Button>
        </div>
      </div>
    </Card>
  );
}

/** Share a chat model with the group: downloaded once, served with an OpenAI-compatible API. */
export function ModelStart({ room, onStarted, onCancel }: { room: RoomView; onStarted: (id: string) => void; onCancel: () => void }) {
  const [model, setModel] = useState(DEFAULT_MODEL);
  const [device, setDevice] = useState("");
  const [gpu, setGpu] = useState(false);
  const [share, setShare] = useState<ServiceShare>("group");
  const [cpu, setCpu] = useState("2");
  const [memory, setMemory] = useState("4");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [earlier, setEarlier] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setEarlier(null);
    // A download of this model the group already has: its files come from the group's computers.
    void api.jobHistory(room.id).then(async (jobs) => {
      for (const j of jobs) {
        if (j.name !== `Model download: ${model}` || j.state !== "SUCCEEDED") continue;
        const full = await api.job(j.id);
        if (full.objects?.some((o) => o.name === "model" && o.holders.length > 0)) {
          if (live) setEarlier(j.id);
          return;
        }
      }
    }).catch(() => undefined);
    return () => { live = false; };
  }, [room.id, model]);
  const valid = validModelId(model.trim());
  const start = async () => {
    setBusy(true);
    setErr(null);
    try {
      const req = modelRequest(model.trim(), { gpu, share, cpu: numberOr(cpu, 2, 1, 64), memoryGiB: numberOr(memory, 4, 1, 256),
        where: placementFor(device) }, earlier);
      if ("job" in req) onStarted((await api.submitJob(room.id, req.job)).id);
      else {
        const p = await api.submitPipeline(room.id, req.pipeline);
        onStarted(p.steps.find((s) => s.key === "serve")!.job.id);
      }
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); setBusy(false); }
  };
  return (
    <Card title="Share an AI model">
      <div className="flex flex-col gap-4">
        <p className="text-xs text-ink-2">Runs a chat model from Hugging Face on a computer of {room.name} and serves it with an OpenAI-compatible API. Members use it from their own computer, so tools that speak the OpenAI API work without an account or the internet.</p>
        <Field label="Model" error={valid ? null : "A Hugging Face model name, like Qwen/Qwen2.5-0.5B-Instruct"}
          hint={earlier ? "The group already has it: no download." : "Downloaded once by a computer whose owner allows network access, then kept by the group."}>
          <input className={inputClass} value={model} list="nc-models" onChange={(e) => setModel(e.target.value)} spellCheck={false} />
          <datalist id="nc-models">{MODELS.map((m) => <option key={m.id} value={m.id}>{`${m.size} · ${m.note}`}</option>)}</datalist>
        </Field>
        <div className="grid gap-3 sm:grid-cols-3">
          <ComputerPicker room={room} value={device} onChange={setDevice} />
          <Field label="CPU cores"><input className={inputClass} inputMode="decimal" value={cpu} onChange={(e) => setCpu(e.target.value)} /></Field>
          <Field label="Memory (GiB)" hint="About 4 × the model's size on a CPU."><input className={inputClass} inputMode="decimal" value={memory} onChange={(e) => setMemory(e.target.value)} /></Field>
        </div>
        <div className="flex flex-wrap gap-5">
          <SwitchLabel text="GPU (CUDA)"><Toggle checked={gpu} onChange={setGpu} label="GPU (CUDA)" /></SwitchLabel>
          <SwitchLabel text="Everyone in the group can use it"><Toggle checked={share === "group"} onChange={(v) => setShare(v ? "group" : "me")} label="Everyone in the group can use it" /></SwitchLabel>
        </div>
        {err && <Notice tone="error">{err}</Notice>}
        <div className="flex gap-2">
          <Button variant="primary" disabled={busy || !valid} onClick={() => void start()}><Icon.Play size={13} /> Start model</Button>
          <Button variant="ghost" onClick={onCancel}>Cancel</Button>
        </div>
      </div>
    </Card>
  );
}

/** A switch with its name beside it (clicking the name flips it too). */
function SwitchLabel({ text, children }: { text: string; children: ReactNode }) {
  return (
    <label className="flex cursor-pointer items-center gap-2 text-[13px] text-ink-2">
      {children}
      <span>{text}</span>
    </label>
  );
}
