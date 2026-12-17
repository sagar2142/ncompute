import { useState, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { AllowModels, ModelStart } from "../components/ModelStart";
import { Bar, Button, Card, Columns, CopyField, cx, Empty, Notice, Page, Stack, Tag } from "../components/ui";
import { WaitingReasons } from "../components/WaitingExplainer";
import { api } from "../lib/api";
import { explainWaiting } from "../lib/explain";
import { ago, bytes, cores } from "../lib/format";
import { missingRights, modelName, serverStatus, type ServerStatus } from "../lib/models";
import { usePoll } from "../lib/store";
import type { GroupModels, ModelCopy, ModelServer, RoomView } from "../lib/types";
import { GroupPicker, noGroupPage, useJobRoom } from "./jobsShared";

const NONE: GroupModels = { servers: [], copies: [] };
export const OLD_HOST = "The group host runs an older Ncompute that does not list AI models. Update it to use this page.";

/** The models of a group, asked while a page shows them. */
export function useModels(room: RoomView | undefined) {
  return usePoll(() => (room ? api.models(room.id) : Promise.resolve(NONE)), 4000, [room?.id], "models");
}

/** Whether a running model answers: asked often until it does, then now and then. */
export function useServiceStatus(server: ModelServer | null) {
  const ask = server?.state === "RUNNING" && !server.stopping && server.can_use ? server.id : null;
  const [ready, setReady] = useState(false);
  const status = usePoll(() => (ask ? api.serviceStatus(ask) : Promise.resolve(null)), ready ? 30000 : 3000, [ask], "service");
  const now = !!status.data?.ready;
  if (now !== ready) setReady(now);
  return status;
}

/** AI → Models: what runs in the group, what it has, and starting another one. */
export function AiModels({ go }: { go: (p: string) => void }) {
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const models = useModels(room);
  const empty = noGroupPage("Models", signedIn, rooms, go);
  if (empty) return empty;
  const canStart = !!room && room.my_role !== "viewer";
  const old = models.error?.status === 404;
  const data = models.data;
  return (
    <Page title="Models" subtitle={room ? `AI models that run on the computers in ${room.name}. Chat with them here, or call them from your own programs.` : undefined}
      actions={<GroupPicker rooms={rooms} room={room} onChange={setRoomId} />}>
      {models.error && <Notice tone={old ? "warn" : "error"}>{old ? OLD_HOST : models.error.message}</Notice>}
      {!old && (
        <Columns>
          <Stack>
            <Card title="Running models" pad={false}>
              {!data ? <p className="p-5 text-xs text-ink-3">{models.error ? "Not known right now." : "Loading…"}</p>
                : data.servers.length === 0 ? <div className="p-5"><Empty title="No model is running">{canStart ? "Choose one and start it. It stays on until someone stops it." : "Ask an owner or admin for the member role to start one."}</Empty></div>
                : <ul className="divide-y divide-line/60">{data.servers.map((s) => <ServerRow key={s.id} server={s} room={room!} go={go} onChanged={models.refresh} />)}</ul>}
            </Card>
            {!!data?.copies.length && (
              <Card title="Downloaded" aside={<span className="num">{bytes(data.copies.reduce((n, c) => n + c.size_bytes * c.computers.length, 0))} in the group</span>} pad={false}>
                <ul className="divide-y divide-line/60">{data.copies.map((c) => <CopyRow key={c.download} copy={c} room={room!} onChanged={models.refresh} />)}</ul>
              </Card>
            )}
          </Stack>
          {room && canStart && <ModelStart key={room.id} room={room} copies={data?.copies ?? []} taught={data?.taught ?? []} onStarted={() => void models.refresh()} />}
        </Columns>
      )}
    </Page>
  );
}

const TONE: Record<ServerStatus["tone"], { chip: string; fg: string; icon: ReactNode }> = {
  ok: { chip: "bg-ok-soft text-ink", fg: "text-ok", icon: <Icon.Check size={11} /> },
  busy: { chip: "bg-accent-soft text-ink", fg: "text-accent", icon: <Icon.Spinner size={11} /> },
  wait: { chip: "bg-surface-3 text-ink-2", fg: "text-ink-3", icon: <Icon.Pause size={11} /> },
  error: { chip: "bg-critical-soft text-ink", fg: "text-critical", icon: <Icon.X size={11} /> },
  off: { chip: "bg-na-soft text-ink-2", fg: "text-ink-3", icon: <Icon.Stop size={11} /> },
};

export function ServerChip({ status }: { status: ServerStatus }) {
  const t = TONE[status.tone];
  return (
    <span className={cx("inline-flex h-[22px] shrink-0 items-center gap-1.5 rounded-[4px] px-1.5 text-[11px] font-medium whitespace-nowrap", t.chip)}>
      <span className={cx("inline-flex", t.fg)} aria-hidden>{t.icon}</span>
      {status.label}
    </span>
  );
}

function ServerRow({ server: s, room, go, onChanged }: { server: ModelServer; room: RoomView; go: (p: string) => void; onChanged: () => Promise<void> }) {
  const service = useServiceStatus(s);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const status = serverStatus(s, service.data ? service.data.ready : null);
  const failed = s.state === "FAILED";
  const forward = service.data?.forward ?? null;
  const waiting = status.waiting ? explainWaiting(status.waiting) : null;
  const missing = missingRights(status.waiting ?? "");
  const packagesOnly = /^Waiting for its .+ packages /.test(status.waiting ?? "");
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setErr(null);
    try { await f(); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  const c = cores(s.cpu_millicores);
  const lines = [
    [s.device_name && `On ${s.device_name}`, `started by ${s.mine ? "you" : s.started_by} ${ago(s.created_at)}`, s.share === "me" && "for your computers only"],
    !failed && [`${s.state === "RUNNING" ? "Holds" : "Needs"} ${bytes(s.memory_bytes)} memory`, s.vram_bytes && `${bytes(s.vram_bytes)} graphics memory`, `${c} ${c === "1" ? "core" : "cores"}`],
    !failed && !!s.answers && [`${s.answers} ${s.answers === 1 ? "answer" : "answers"}`, s.tokens_per_second && `${s.tokens_per_second.toFixed(s.tokens_per_second < 10 ? 1 : 0)} tokens per second`],
  ].filter((l) => !!l).map((l) => (l as (string | false | null | 0 | undefined)[]).filter(Boolean).join(" · "));
  return (
    <li className="flex flex-col gap-3 px-5 py-4">
      <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-3">
        <div className="min-w-[220px] flex-1">
          <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1">
            <span className="min-w-0 text-[14px] font-semibold text-ink [overflow-wrap:anywhere]" title={s.model}>{modelName(s.model).name}</span>
            <ServerChip status={status} />
          </div>
          <div className="num mt-1 flex flex-col gap-0.5 text-xs text-ink-2">{lines.map((l) => <span key={l}>{l.charAt(0).toUpperCase() + l.slice(1)}</span>)}</div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {!failed && s.can_use && <Button variant="primary" disabled={status.tone !== "ok"} onClick={() => go(`chat/${s.id}`)}><Icon.Chat size={13} /> Chat</Button>}
          {!failed && s.can_stop && <Button disabled={busy || s.stopping} onClick={() => void act(async () => { await api.stopService(s.id); await onChanged(); })}><Icon.Stop size={13} /> {s.state === "RUNNING" ? "Stop" : "Cancel"}</Button>}
          <Button variant="ghost" title="Open it as a job: output, resources and placement" onClick={() => go(`workloads/${s.id}`)}>Details</Button>
        </div>
      </div>
      {status.progress !== undefined && <Bar value={status.progress} max={1} tone="accent" />}
      {status.detail && (failed ? <Notice tone="error">{status.detail}</Notice> : <p className="text-xs text-ink-2">{status.detail}</p>)}
      {waiting && (
        <>
          <p className="text-xs text-ink-2">{waiting.headline}</p>
          {(missing.run || missing.download) && room.my_role !== "viewer" ? <AllowModels room={room} missing={missing} packagesOnly={packagesOnly} otherwise={<WaitingReasons explained={waiting} />} /> : <WaitingReasons explained={waiting} />}
        </>
      )}
      {status.tone === "ok" && s.can_use && (forward ? (
        <div className="flex flex-col gap-1.5">
          <CopyField value={`${forward.url}v1`} label="API address" />
          <p className="text-[11px] leading-relaxed text-ink-3">
            For programs on this PC that speak the OpenAI API: use this as the base URL, any API key, and the model name <span className="select-all font-mono">{s.model}</span>.{" "}
            <button type="button" className="font-medium text-accent hover:underline" onClick={() => void act(async () => { await api.closeService(s.id); await service.refresh(); })}>Close the address</button>
          </p>
        </div>
      ) : (
        <button type="button" disabled={busy} className="flex items-center gap-1.5 self-start text-xs font-medium text-accent hover:underline disabled:opacity-50"
          onClick={() => void act(async () => { await api.openService(s.id); await service.refresh(); })}><Icon.Code size={13} /> Use it in your own programs</button>
      ))}
      {err && <Notice tone="error">{err}</Notice>}
    </li>
  );
}

function CopyRow({ copy: c, room, onChanged }: { copy: ModelCopy; room: RoomView; onChanged: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const remove = async () => {
    setBusy(true);
    setErr(null);
    try { await api.removeModel(room.id, c.download); await onChanged(); }
    catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  const kept = c.kept_until && !c.in_use ? `kept until ${new Date(c.kept_until).toLocaleDateString(undefined, { dateStyle: "medium" })} unless used` : null;
  return (
    <li className="flex flex-col gap-2 px-5 py-3">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="min-w-[220px] flex-1">
          <div className="text-[13px] font-medium text-ink [overflow-wrap:anywhere]" title={c.model}>{modelName(c.model).name}</div>
          <div className="num text-xs text-ink-2">{[bytes(c.size_bytes), `on ${c.computers.join(", ")}`, kept].filter(Boolean).join(" · ")}</div>
        </div>
        {c.in_use ? <Tag tone="accent">In use</Tag> : c.can_remove && <Button variant="ghost" disabled={busy} title="Frees the disk space on the group's computers" onClick={() => void remove()}>Remove</Button>}
      </div>
      {err && <Notice tone="error">{err}</Notice>}
    </li>
  );
}
