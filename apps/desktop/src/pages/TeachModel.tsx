import { useMemo, useState, type ChangeEvent } from "react";
import { FilePick } from "../components/FilePick";
import { Icon } from "../components/icons";
import { Check, Option } from "../components/ModelStart";
import { ComputerPicker, placementFor } from "../components/ServicePanel";
import { Button, Card, Columns, cx, Field, inputClass, Notice, Page, Segmented, Stack, Tag } from "../components/ui";
import { api } from "../lib/api";
import { EXAMPLE_KINDS, examplesOf, oneLine, type Examples } from "../lib/examples";
import { bytes } from "../lib/format";
import { base64 } from "../lib/jobWorkspace";
import { modelName } from "../lib/models";
import { DEFAULT_MODEL, validModelId } from "../lib/services";
import { useAgent } from "../lib/store";
import { ableToTeach, EFFORTS, helperSpec, sharedVram, teachNeeds, teachRequest, teachSpec, validTaughtName, type Effort, type TeachOptions } from "../lib/teach";
import type { ModelCopy, RoomView, TaughtModel } from "../lib/types";

const OTHER = "other";
const MAX_BYTES = 8 * 1024 * 1024;
/** Good ones to start from, and the least graphics memory they are taught in. */
const BASES = [
  { id: DEFAULT_MODEL, size: "1 GB", note: "Quick to teach, for short and simple answers" },
  { id: "Qwen/Qwen2.5-1.5B-Instruct", size: "3.1 GB", note: "Better answers, takes a few times as long" },
  { id: "Qwen/Qwen2.5-3B-Instruct", size: "6.2 GB", note: "The best answers, for cards with 4 GB or more" },
];
const PLACEHOLDER = `Q: When are you open?
A: Every day from 8 to 5, except on Sundays.

Q: Can I bring my dog?
A: Yes, dogs are welcome on the terrace.`;

interface Picked { name: string; size: number; data: string; read: Examples }

/** What was typed stays while the app is open: leaving the page does not lose it. */
let draft = "";

export function TeachModel({ room, copies, taught, onStarted, onBack }: {
  room: RoomView; copies: ModelCopy[]; taught: TaughtModel[]; onStarted: () => void; onBack: () => void;
}) {
  const me = useAgent().status?.device_id;
  const [from, setFrom] = useState<"typed" | "files">("typed");
  const [typed, setTypedState] = useState(draft);
  const [files, setFiles] = useState<Picked[]>([]);
  const [choice, setChoice] = useState<string>(DEFAULT_MODEL);
  const [other, setOther] = useState("");
  const [name, setName] = useState("");
  const [effort, setEffort] = useState<Effort>("normal");
  const [device, setDevice] = useState("");
  const [several, setSeveral] = useState(false);
  const [without, setWithout] = useState<string[]>([]);
  const [gpuChoice, setGpuChoice] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const setTyped = (v: string) => { draft = v; setTypedState(v); };

  const typedRead = useMemo(() => examplesOf("examples.txt", typed), [typed]);
  const read: Examples = from === "typed" ? { ...typedRead, problems: typedRead.problems.map((p) => p.replace(/^examples\.txt, e/, "E")) }
    : { examples: files.flatMap((f) => f.read.examples), problems: files.flatMap((f) => f.read.problems) };
  const count = read.examples.length;
  const pairs = read.examples.filter((e) => "messages" in e).length;

  const model = choice === OTHER ? other.trim() : choice;
  const valid = validModelId(model);
  const copy = copies.find((c) => c.model === model);
  const shared = sharedVram(room, device);
  const onCard = teachNeeds(model, true, shared, copy?.size_bytes);
  // Without a card it takes many times longer: only when asked for, or when no card has room.
  const gpu = gpuChoice ?? shared >= onCard.vramMiB!;
  const able = ableToTeach(room, model, gpu, copy?.size_bytes);
  const team = several && able.length > 1 ? able.filter((d) => !without.includes(d.device.id)) : [];
  // Several take the same amount each, what the smallest card has room for: then any of them can be the one that trains.
  const needs = !gpu ? teachNeeds(model, false, 0, copy?.size_bytes)
    : team.length ? teachNeeds(model, true, Math.min(...team.map((d) => d.vramMiB)), copy?.size_bytes) : onCard;
  const title = name.trim();
  const taken = taught.some((t) => t.name.toLowerCase() === title.toLowerCase() && t.state !== "FAILED");
  const lacks = !count ? "Add some examples first." : !title ? "Give it a name first." : !validTaughtName(title) || taken ? "Choose another name first."
    : !valid ? "Name the model to start from first." : several && able.length > 1 && !team.length ? "Choose a computer first." : null;
  const options: TeachOptions = { name: title || "model", effort, vramMiB: needs.vramMiB, cpu: 2, memoryGiB: needs.memoryGiB, 
    where: team.length ? { placement: { prefer_device: null, avoid_devices: [], pin_device: null, only_devices: team.map((d) => d.device.id) } } : placementFor(device) };
  const key = JSON.stringify([model, options]);
  // `key` captures every input.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const spec = useMemo(() => (valid ? teachSpec(model, options, null) : null), [key, valid]);

  const pick = async (e: ChangeEvent<HTMLInputElement>) => {
    const list = [...(e.target.files ?? [])];
    e.target.value = "";
    setErr(null);
    if (list.reduce((n, f) => n + f.size, 0) > MAX_BYTES) { setErr("Choose files of up to 8 MB together."); return; }
    setFiles(await Promise.all(list.map(async (f) => {
      const data = await f.arrayBuffer();
      return { name: f.name, size: f.size, data: base64(data), read: examplesOf(f.name, decode(data)) };
    })));
  };

  const start = async () => {
    setBusy(true);
    setErr(null);
    try {
      const sent = from === "typed" ? { "examples.txt": base64(new TextEncoder().encode(typed).buffer as ArrayBuffer) } : Object.fromEntries(files.map((f) => [f.name, f.data]));
      const started = await api.submitPipeline(room.id, teachRequest(model, options, copy?.download ?? null, sent));
      if (from === "typed") setTyped("");
      const training = started.steps.find((s) => s.key === "teach")!.job;
      const helper = team.length > 1 ? helperSpec(training) : null;
      if (helper) await Promise.all(team.slice(1).map(() => api.submitJob(room.id, helper)));
      onStarted();
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); setBusy(false); }
  };

  return (
    <Page title="Teach a model" subtitle="Start from a ready model and practise with your own examples (fine-tuning). It takes some minutes on a graphics card; then you chat with the result."
      back={<button className="flex items-center gap-1.5 text-xs text-ink-2 hover:text-ink" onClick={onBack}><Icon.Back size={13} /> Train</button>}>
      <Columns>
        <Stack>
          <Card title="Your examples" aside={count > 0 && <span className="num">{count} {count === 1 ? "example" : "examples"}</span>}>
            <div className="flex flex-col gap-4">
              <Segmented label="Where the examples come from" value={from} onChange={setFrom} options={[{ value: "typed", label: "Write them here" }, { value: "files", label: "From files" }]} />
              {from === "typed" ? (
                <Field label="Questions and the answers you want" hint="Start each question with Q: and each answer with A:. Ask the same thing in different words, so it learns the meaning and not the sentence.">
                  <textarea className={cx(inputClass, "min-h-[240px] resize-y py-2.5 leading-relaxed")} value={typed} placeholder={PLACEHOLDER} spellCheck={false} onChange={(e) => setTyped(e.target.value)} />
                </Field>
              ) : (
                <>
                  <FilePick icon={<Icon.Layers size={16} />} button={files.length ? "Choose others" : "Choose files"} multiple accept={EXAMPLE_KINDS.join(",")}
                    title={files.length ? files.map((f) => f.name).join(", ") : "A table, JSON or text"}
                    detail={files.length ? bytes(files.reduce((n, f) => n + f.size, 0)) : "CSV, JSONL, JSON, TXT or MD, up to 8 MB"} onChange={(e) => void pick(e)} />
                  <p className="text-[11px] leading-relaxed text-ink-3">A table needs the columns question and answer. Conversations exported from chat tools work too. A plain text teaches the way it is written.</p>
                </>
              )}
              <Preview read={read} pairs={pairs} typed={from === "typed"} />
            </div>
          </Card>
        </Stack>
        <Card title="Teach">
          <div className="@container flex flex-col gap-4">
            <Field label="Name" error={title && !validTaughtName(title) ? "Letters, digits, spaces and . _ - only, up to 40" : taken ? "The group has one with this name: choose another" : null} hint="What the taught model is called in Chat.">
              <input className={inputClass} value={name} maxLength={40} placeholder="Shop helper" onChange={(e) => setName(e.target.value)} />
            </Field>
            <div className="flex flex-col gap-1.5">
              <span className="text-xs font-medium text-ink">Model to start from</span>
              <div role="radiogroup" aria-label="Model to start from" className="flex flex-col gap-1.5">
                {BASES.map((m) => (
                  <Option key={m.id} on={choice === m.id} onClick={() => setChoice(m.id)} title={modelName(m.id).name} sub={m.note}
                    aside={copies.some((c) => c.model === m.id) ? <Tag tone="accent">In the group</Tag> : <span className="num text-[11px] text-ink-3">{m.size}</span>} />
                ))}
                <Option on={choice === OTHER} onClick={() => setChoice(OTHER)} title="Another model" sub="Any chat model from Hugging Face" />
              </div>
            </div>
            {choice === OTHER && (
              <Field label="Model name" error={other && !valid ? "A Hugging Face model name, like Qwen/Qwen2.5-0.5B-Instruct" : null} hint="The original one: not a GPTQ, AWQ or GGUF version.">
                <input className={inputClass} value={other} placeholder="owner/model" spellCheck={false} autoFocus onChange={(e) => setOther(e.target.value)} />
              </Field>
            )}
            <div className="flex flex-col gap-1.5">
              <span className="text-xs font-medium text-ink">How long to practise</span>
              <Segmented label="How long to practise" value={effort} onChange={setEffort} options={[...EFFORTS]} />
              <p className="text-[11px] leading-relaxed text-ink-3">Normal suits most lists. Practising longer does not make the answers to a short list better.</p>
            </div>
            <div className="grid gap-3 @min-[420px]:grid-cols-2">
              <div className="flex flex-col gap-1.5">
                <span className="text-xs font-medium text-ink">Runs on</span>
                <Segmented label="Runs on" value={gpu ? "gpu" : "cpu"} onChange={(v) => setGpuChoice(v === "gpu")} options={[{ value: "gpu", label: "Graphics card" }, { value: "cpu", label: "Processor" }]} />
              </div>
              {able.length > 1 ? (
                <div className="flex flex-col gap-1.5">
                  <span className="text-xs font-medium text-ink">Computers</span>
                  <Segmented label="Computers" value={several ? "several" : "one"} onChange={(v) => { setSeveral(v === "several"); setDevice(""); }} options={[{ value: "one", label: "One" }, { value: "several", label: "Several at once" }]} />
                </div>
              ) : <ComputerPicker room={room} value={device} onChange={(id) => { setDevice(id); setGpuChoice(null); }} />}
            </div>
            {able.length > 1 && !several && <ComputerPicker room={room} value={device} onChange={(id) => { setDevice(id); setGpuChoice(null); }} />}
            {able.length > 1 && several && (
              <div className="flex flex-col gap-1.5">
                <div className="flex flex-col rounded-[6px] bg-surface-2 py-1">
                  {able.map(({ device: d, vramMiB }) => (
                    <label key={d.id} className="flex items-center gap-2.5 px-3 py-1.5 text-[13px] hover:bg-surface-3">
                      <input type="checkbox" className="size-4 shrink-0 accent-[var(--accent)]" checked={!without.includes(d.id)}
                        onChange={(e) => setWithout((old) => (e.target.checked ? old.filter((id) => id !== d.id) : [...old, d.id]))} />
                      <span className="min-w-0 flex-1 truncate text-ink">{d.name}{d.id === me && <span className="text-ink-3"> · this PC</span>}</span>
                      {gpu && <span className="num shrink-0 text-[11px] text-ink-3">{gib(vramMiB)} GiB shared</span>}
                    </label>
                  ))}
                </div>
                <p className="text-[11px] leading-relaxed text-ink-3">Each does a part of every step, as large as it is fast. That saves time with long examples or a larger model. With short questions and the smallest model, one computer is about as fast.</p>
              </div>
            )}
            <p className="num text-xs text-ink-2">{team.length > 1 ? "Each uses" : "Uses"} {needs.memoryGiB} GiB memory{gpu ? `, ${gib(needs.vramMiB!)} GiB graphics memory` : ""} and 2 cores while it trains.{!gpu && " Without a graphics card this takes many times longer."}</p>
            <Check room={room} model={model} spec={spec} download={!copy} hereToo={team.length ? team.some((d) => d.device.id === me) : !device || device === me} />
            {err && <Notice tone="error">{err}</Notice>}
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2"><Button variant="primary" disabled={busy || !!lacks} onClick={() => void start()}><Icon.Play size={13} /> {copy ? "Teach it" : "Download and teach"}</Button>{lacks && <span className="text-xs text-ink-2">{lacks}</span>}</div>
            <p className="text-[11px] leading-relaxed text-ink-3">The examples are sent to {team.length > 1 ? "the computers that train" : "the computer that trains"} and stay with the job: members of {room.name} can see them. Nothing goes to an outside service.</p>
          </div>
        </Card>
      </Columns>
    </Page>
  );
}

/** MiB as GiB, like 3.2. */
const gib = (mib: number) => Math.round(mib / 102.4) / 10;

/** Text as people save it: UTF-8, or what older Windows programs write. */
function decode(data: ArrayBuffer): string {
  try { return new TextDecoder("utf-8", { fatal: true }).decode(data); }
  catch { return new TextDecoder("windows-1252").decode(data); }
}

function Preview({ read, pairs, typed }: { read: Examples; pairs: number; typed: boolean }) {
  const { examples, problems } = read;
  if (!examples.length && !problems.length) return null;
  return (
    <div className="flex flex-col gap-3" aria-live="polite">
      {examples.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {examples.slice(0, 3).map((e, i) => {
            const { ask, reply } = oneLine(e);
            return (
              <li key={i} className="rounded-[6px] bg-surface-2 px-3 py-2 text-xs">
                {ask !== null && <div className="truncate font-medium text-ink">{ask}</div>}
                <div className="truncate text-ink-2">{reply}</div>
              </li>
            );
          })}
          {examples.length > 3 && <li className="num px-3 text-[11px] text-ink-3">and {examples.length - 3} more</li>}
        </ul>
      )}
      {problems.length > 0 && (
        <Notice tone="warn">
          {problems.length} {problems.length === 1 ? "part is" : "parts are"} left out:
          <ul>{problems.slice(0, 3).map((p) => <li key={p} className="[overflow-wrap:anywhere]">{p}</li>)}{problems.length > 3 && <li>and {problems.length - 3} more</li>}</ul>
        </Notice>
      )}
      {examples.length > 0 && examples.length < 10 && pairs > 0 && <Notice>It can start with {examples.length}, but 20 or more work better: from 10 on, some are kept aside to check whether it really learned.</Notice>}
      {examples.length > 0 && pairs === 0 && <Notice>{typed ? "No Q: and A: lines found, so this" : "This"} teaches the way the text is written, not how to answer questions.</Notice>}
    </div>
  );
}
