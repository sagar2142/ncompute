import { useEffect, useMemo, useState, type ReactNode } from "react";
import { api } from "../lib/api";
import { summarizeFit } from "../lib/estimate";
import { bytes } from "../lib/format";
import { giveRights, gpuFor, missingRights, modelName, modelNeeds, rightsOf, type ModelRights } from "../lib/models";
import { copyOf, DEFAULT_MODEL, downloadSpec, MODELS, modelRequest, numberOr, serveSpec, taughtOf, validModelId, type ModelOptions } from "../lib/services";
import { useAgent, usePoll } from "../lib/store";
import { isSmall, sharedVram, taughtNeeds } from "../lib/teach";
import type { JobSpec, ModelCopy, RoomView, ServiceShare, TaughtModel } from "../lib/types";
import { Icon } from "./icons";
import { ComputerPicker, placementFor, SwitchLabel } from "./ServicePanel";
import { Button, Card, cx, Field, inputClass, Notice, Segmented, Tag, Toggle } from "./ui";

const OTHER = "other";

/** Share a chat model with the group: choose one, see where it fits, start it. */
export function ModelStart({ room, copies, taught, onStarted }: { room: RoomView; copies: ModelCopy[]; taught: TaughtModel[]; onStarted: () => void }) {
  const me = useAgent().status?.device_id;
  const [choice, setChoice] = useState<string>(DEFAULT_MODEL);
  const [typed, setTyped] = useState("");
  const [device, setDevice] = useState("");
  const [gpuChoice, setGpuChoice] = useState<boolean | null>(null);
  const [share, setShare] = useState<ServiceShare>("group");
  const [more, setMore] = useState(false);
  const [cpu, setCpu] = useState("2");
  // Empty until typed: the memory the model needs is worked out from its size.
  const [memory, setMemory] = useState<string | null>(null);
  const [vram, setVram] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  // One the group taught: its model, with what it learned (its job is the choice).
  const own = taught.filter((t) => t.state === "SUCCEEDED" && t.computers.length > 0);
  const chosen = own.find((t) => t.job === choice);
  const add = chosen && taughtOf(chosen);
  const model = chosen?.base ?? (choice === OTHER ? typed.trim() : choice);
  const valid = validModelId(model);
  const copy = copyOf(copies, model, add?.revision);
  const onCard = modelNeeds(model, true, copy?.size_bytes);
  // A graphics card is many times faster: use one when there is one with room for the model.
  const candidates = device ? { ...room, devices: room.devices.filter((d) => d.id === device) } : room;
  const { gpu, needs } = add ? taughtNeeds(model, sharedVram(room, device), gpuChoice, copy?.size_bytes)
    : gpuChoice ?? gpuFor(candidates, onCard.vramMiB!) ? { gpu: true, needs: onCard } : { gpu: false, needs: modelNeeds(model, false, copy?.size_bytes) };
  const options: ModelOptions = {
    vramMiB: gpu ? Math.round(numberOr(vram ?? "", needs.vramMiB! / 1024, 0.5, 256) * 1024) : null,
    cpu: numberOr(cpu, 2, 1, 64),
    memoryGiB: numberOr(memory ?? "", needs.memoryGiB, 1, 256),
    share,
    where: placementFor(device),
  };
  if (add && isSmall(model, options.vramMiB, copy?.size_bytes)) options.small = true;
  const key = JSON.stringify([model, options, add]);
  // `key` captures every input.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const spec = useMemo(() => (valid ? serveSpec(model, options, [], add) : null), [key, valid]);
  const automatic = () => { setMemory(null); setVram(null); };
  const pick = (id: string) => { setChoice(id); setErr(null); automatic(); };

  const start = async () => {
    setBusy(true);
    setErr(null);
    try {
      const req = modelRequest(model, options, copy?.download ?? null, add);
      if ("job" in req) await api.submitJob(room.id, req.job);
      else await api.submitPipeline(room.id, req.pipeline);
      onStarted();
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };

  // Other models the group already has come first: they start without a download.
  const listed = [
    ...copies.filter((c) => !MODELS.some((m) => m.id === c.model)).map((c) => ({ id: c.model, size: bytes(c.size_bytes), note: "Downloaded earlier" })),
    ...MODELS,
  ];
  return (
    <Card title="Start a model">
      <div className="@container flex flex-col gap-4">
        <div role="radiogroup" aria-label="Model" className="flex flex-col gap-1.5">
          {own.map((t) => (
            <Option key={t.job} on={choice === t.job} onClick={() => pick(t.job)} title={t.name} sub={`Taught by ${t.mine ? "you" : t.taught_by}, from ${modelName(t.base).name}`} aside={<Tag tone="accent">Taught</Tag>} />
          ))}
          {listed.map((m) => (
            <Option key={m.id} on={choice === m.id} onClick={() => pick(m.id)} title={modelName(m.id).name} sub={m.note}
              aside={copies.some((c) => c.model === m.id) ? <Tag tone="accent">In the group</Tag> : <span className="num text-[11px] text-ink-3">{m.size}</span>} />
          ))}
          <Option on={choice === OTHER} onClick={() => pick(OTHER)} title="Another model" sub="Any chat model from Hugging Face" />
        </div>
        {choice === OTHER && (
          <Field label="Model name" error={typed && !valid ? "A Hugging Face model name, like Qwen/Qwen2.5-0.5B-Instruct" : null} hint="Owner and name, as in its address on huggingface.co.">
            <input className={inputClass} value={typed} placeholder="owner/model" spellCheck={false} autoFocus onChange={(e) => { setTyped(e.target.value); automatic(); }} />
          </Field>
        )}
        <div className="grid gap-3 @min-[420px]:grid-cols-2">
          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-ink">Runs on</span>
            <Segmented label="Runs on" value={gpu ? "gpu" : "cpu"} onChange={(v) => { setGpuChoice(v === "gpu"); automatic(); }}
              options={[{ value: "gpu", label: "Graphics card" }, { value: "cpu", label: "Processor" }]} />
          </div>
          <ComputerPicker room={room} value={device} onChange={(id) => { setDevice(id); setGpuChoice(null); }} />
        </div>
        <SwitchLabel text="Everyone in the group can use it"><Toggle checked={share === "group"} onChange={(v) => setShare(v ? "group" : "me")} label="Everyone in the group can use it" /></SwitchLabel>
        <div className="flex flex-col gap-3">
          <button type="button" aria-expanded={more} className="flex items-center gap-1.5 self-start text-left text-xs text-ink-2 hover:text-ink" onClick={() => setMore((v) => !v)}>
            <span className={cx("inline-flex", more && "rotate-90")}><Icon.ChevronRight size={12} /></span>
            <span>Uses {options.memoryGiB} GiB memory{gpu ? `, ${options.vramMiB! / 1024} GiB graphics memory` : ""} and {options.cpu} {options.cpu === 1 ? "core" : "cores"}{options.small && ". Held in 4 bits to fit the card, so it answers more slowly"}</span>
          </button>
          {more && (
            <div className={cx("grid gap-3", gpu ? "@min-[420px]:grid-cols-3" : "@min-[420px]:grid-cols-2")}>
              <Field label="Memory (GiB)"><input className={inputClass} inputMode="decimal" value={memory ?? String(needs.memoryGiB)} onChange={(e) => setMemory(e.target.value)} /></Field>
              {gpu && <Field label="Graphics (GiB)"><input className={inputClass} inputMode="decimal" value={vram ?? String(needs.vramMiB! / 1024)} onChange={(e) => setVram(e.target.value)} /></Field>}
              <Field label="CPU cores"><input className={inputClass} inputMode="decimal" value={cpu} onChange={(e) => setCpu(e.target.value)} /></Field>
            </div>
          )}
        </div>
        <Check room={room} model={model} spec={spec} download={!copy} hereToo={!device || device === me} />
        {err && <Notice tone="error">{err}</Notice>}
        <div><Button variant="primary" disabled={busy || !valid} onClick={() => void start()}><Icon.Play size={13} /> {copy ? "Start" : "Download and start"}</Button></div>
        <p className="text-[11px] leading-relaxed text-ink-3">
          {copy ? "The group has this model, so nothing is downloaded." : "It is downloaded once, checked, and then shared between the group's computers."} It holds its memory until someone stops it.
        </p>
      </div>
    </Card>
  );
}

export function Option({ on, onClick, title, sub, aside }: { on: boolean; onClick: () => void; title: string; sub: string; aside?: ReactNode }) {
  return (
    <button type="button" role="radio" aria-checked={on} onClick={onClick}
      className={cx("flex w-full items-center gap-3 rounded-[6px] px-3 py-2 text-left transition-colors", on ? "bg-accent-soft" : "bg-surface-2 hover:bg-surface-3")}>
      <span className={cx("flex size-4 shrink-0 items-center justify-center rounded-[4px]", on ? "bg-accent text-accent-fg" : "bg-line-strong/70")} aria-hidden>{on && <Icon.Check size={11} />}</span>
      <span className="min-w-0 flex-1">
        <span className="block text-[13px] font-medium text-ink [overflow-wrap:anywhere]">{title}</span>
        <span className="block text-[11px] text-ink-2">{sub}</span>
      </span>
      {aside && <span className="shrink-0">{aside}</span>}
    </button>
  );
}

type Fit = { ok: boolean; headline: string; detail: string | null; missing: ModelRights };
const NOTHING: ModelRights = { run: false, download: false };

/**
 * Before starting: where the model fits, whether some computer may download it, and what this
 * computer could allow to make it work. Two dry runs once the form rests, and again
 * now and then: computers come and go, and owners change what they allow.
 */
export function Check({ room, model, spec, download, hereToo }: { room: RoomView; model: string; spec: JobSpec | null; download: boolean; hereToo: boolean }) {
  // `key` captures every input; what is typed is asked once it rests.
  const key = JSON.stringify([room.id, spec, download]);
  const [rested, setRested] = useState<string | null>(null);
  useEffect(() => {
    const t = setTimeout(() => setRested(key), 600);
    return () => clearTimeout(t);
  }, [key]);
  const ask = async (): Promise<{ key: string; fit: Fit } | null> => {
    if (!spec || rested !== key) return null;
    const [serve, fetch] = await Promise.all([api.estimateJob(room.id, spec), download ? api.estimateJob(room.id, downloadSpec(model)) : null]);
    const run = serve.decision.chosen ? NOTHING : missingRights(serve.decision.summary);
    const get = !fetch || fetch.decision.chosen ? NOTHING : missingRights(fetch.decision.summary);
    const missing = { run: run.run, download: run.download || get.download || missingRights(serve.packages_wait ?? "").download };
    const serves = summarizeFit(serve);
    if (!serves.ok || !fetch || fetch.decision.chosen) return { key, fit: { ...serves, missing } };
    return { key, fit: { ...summarizeFit(fetch), headline: "No computer can download it right now.", missing } };
  };
  const [soon, setSoon] = useState(false);
  const answer = usePoll(ask, soon ? 4000 : 15000, [rested]);
  const fit = answer.data?.key === key ? answer.data.fit : undefined;
  const missing = fit && { run: fit.missing.run && hereToo, download: fit.missing.download };
  const blocked = !!missing && (missing.run || missing.download);
  if (blocked !== soon) setSoon(blocked);
  if (!spec || (answer.error && !fit)) return null; // a group host without estimates: say nothing
  const line = (
    <div className={cx("flex items-start gap-2.5 rounded-[6px] px-3 py-2.5 text-xs", fit && !fit.ok ? "bg-warm/10" : "bg-surface-2")} aria-live="polite">
      <span className={cx("mt-px", fit && !fit.ok ? "text-warm" : "text-ink-2")}>{!fit ? <Icon.Spinner size={14} /> : fit.ok ? <Icon.Info size={14} /> : <Icon.Alert size={14} />}</span>
      <div className="min-w-0">
        <div className="font-medium text-ink">{fit ? fit.headline : "Looking for a computer…"}</div>
        {fit?.detail && <div className="mt-0.5 text-ink-2">{fit.detail} You can start it anyway: it waits until one can.</div>}
      </div>
    </div>
  );
  return blocked ? <AllowModels room={room} missing={missing} packagesOnly={!download} otherwise={line} /> : line;
}

/**
 * One click to let this computer run models, or fetch them for the group, when nobody does yet.
 * `otherwise`: shown when this computer allows it already, so something else is in the way.
 * `packagesOnly`: the group has the model, only the packages to run it are missing.
 */
export function AllowModels({ room, missing, packagesOnly, otherwise }: { room: RoomView; missing: ModelRights; packagesOnly: boolean; otherwise: ReactNode }) {
  const policy = usePoll(() => api.sharing(), 4000, [], "sharing");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  // The group host hears of a change with the next report of this computer.
  const [told, setTold] = useState(false);
  useEffect(() => {
    if (!told) return;
    const t = setTimeout(() => setTold(false), 10000);
    return () => clearTimeout(t);
  }, [told]);
  const p = policy.data;
  if (!p) return otherwise;
  const has = rightsOf(p);
  const give = { run: missing.run && !has.run, download: missing.download && !has.download };
  const allow = async () => {
    setBusy(true);
    setErr(null);
    try {
      await api.saveSharing(giveRights(await api.sharing(), give));
      await policy.refresh();
      setTold(true);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  if (!give.run && !give.download) {
    if (!p.enabled) return <Notice tone="warn">This PC allows it, but its sharing is paused. Turn it on at the top of the window.</Notice>;
    return told ? <Notice>This PC allows it now. The group host hears about it within a few seconds.</Notice> : otherwise;
  }
  return (
    <Notice tone="warn">
      <div className="flex flex-col items-start gap-2">
        {give.run && <span>No computer in {room.name} allows AI jobs (the PyTorch environment) yet. If you allow them here, this PC runs them in isolated containers, within your sharing limits.</span>}
        {give.download && <span>{packagesOnly
          ? <>The group has the model, but not the Python packages that run it there. One computer installs them for everyone, and none in {room.name} allows that yet. If you allow it here, this PC fetches them, and models from Hugging Face when someone asks for one.</>
          : <>One computer downloads a model for everyone, and none in {room.name} allows that yet. If you allow it here, this PC fetches models from Hugging Face, and the Python packages they need.</>} Jobs reach no other address through it.</span>}
        <Button disabled={busy} onClick={() => void allow()}>Let this PC {give.run && give.download ? "run and download" : give.run ? "run" : "download"} models</Button>
        {err && <span>{err}</span>}
      </div>
    </Notice>
  );
}
