import { useState, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { InviteShare } from "../components/InviteShare";
import { Bar, Button, Card, Columns, CopyField, cx, Empty, Grid, imageLabel, Modal, Notice, Page, Progress, StatusBadge, Tag, Toggle } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { bytes, duration, gpuLine, gpuResting, pct, temp } from "../lib/format";
import { useAgent, usePoll, useTelemetry } from "../lib/store";
import type { DeviceView, JoinCodeResponse, LocalTask, Notification, RoomView, SharingPolicy } from "../lib/types";
import { useAccountName } from "./Auth";

/** Home: this computer (am I sharing, is it healthy, what runs here) and the group. */
export function Home({ go }: { go: (p: string) => void }) {
  const { status, inventory } = useAgent();
  const { latest } = useTelemetry();
  const signedIn = !!status?.control_plane.signed_in_as;
  const policy = usePoll(() => api.sharing(), 4000, [], "sharing");
  const engine = usePoll(() => api.engine(), 3000, [], "engine");
  const tasks = usePoll(() => api.localTasks(), 3000, [], "tasks");
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 6000, [signedIn], "rooms");
  const devices = usePoll(() => (signedIn ? api.devices() : Promise.resolve([] as DeviceView[])), 5000, [signedIn], "devices");
  const notes = usePoll(() => api.notifications(), 6000, [], "notifications");
  const [inviteFor, setInviteFor] = useState<RoomView | null>(null);
  const [sharingError, setSharingError] = useState<string | null>(null);
  const { name } = useAccountName();

  const p = policy.data;
  const s = latest?.sample;
  const gpuSample = s?.gpus[0];
  const gpuInfo = inventory?.gpus[0];
  const room = rooms.data?.[0];
  const images = (engine.data?.images ?? []).filter((i) => i.state !== "not_needed");
  const imagesReady = images.filter((i) => i.state === "ready").length;
  // Only environments on their way (or stuck): one no computer in the group has yet waits
  // quietly on This PC → Engine instead of showing an endless bar here.
  const fetching = images.filter((i) => i.state === "preparing" || i.state === "downloading" || i.state === "loading" || i.state === "failed");
  const running = tasks.data ?? [];
  const live = new Map((devices.data ?? []).map((d) => [d.id, d]));

  const toggle = async (on: boolean) => {
    if (!p) return;
    setSharingError(null);
    try {
      await api.saveSharing({ ...p, enabled: on });
    } catch (error) {
      setSharingError(error instanceof Error ? error.message : String(error));
    }
    await policy.refresh();
  };

  const memUsed = s ? s.memory.total_bytes - s.memory.available_bytes : null;
  return (
    <Page
      title={`${greeting()}, ${name.split(" ")[0]}`}
      subtitle={
        <>
          {status?.device_name ?? "This computer"}
          {room ? (
            <>
              {" "}
              · sharing with <b className="font-medium text-ink">{room.name}</b>
            </>
          ) : (
            " · not in a group yet"
          )}
        </>
      }
    >
      {sharingError && <Notice tone="error">{sharingError}</Notice>}
      {/* Sharing state */}
      <section className="panel overflow-hidden">
        <div className="flex flex-wrap items-center gap-x-5 gap-y-4 px-5 py-5 @min-[640px]:px-6">
          <div className={cx("flex size-12 shrink-0 items-center justify-center rounded-[8px]", p?.enabled ? "bg-accent text-white" : "bg-surface-3 text-ink-3")}>
            {p?.enabled ? <Icon.Bolt size={22} /> : <Icon.Pause size={22} />}
          </div>
          <div className="min-w-[220px] flex-1">
            <div className="flex flex-wrap items-center gap-2.5">
              <h2 className="text-[17px] font-semibold tracking-[-0.01em] text-ink">{p?.enabled ? "Sharing is on" : "Sharing is paused"}</h2>
              {latest && <StatusBadge state={latest.health.overall} />}
            </div>
            <p className="mt-1 text-[13px] text-ink-2">{p ? limits(p, gpuInfo?.name) : "…"}</p>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="ghost" onClick={() => go("sharing")}>
              <Icon.Sliders size={15} /> Limits
            </Button>
            <div className="flex h-8 items-center gap-2.5 rounded-[6px] bg-surface-3 px-2.5">
              <span className="text-xs font-medium text-ink">{p?.enabled ? "On" : "Off"}</span>
              <Toggle checked={!!p?.enabled} onChange={toggle} label="Share this computer" disabled={!p} />
            </div>
          </div>
        </div>
        <div className="grid grid-cols-1 divide-y divide-line border-t border-line bg-surface-2/60 @min-[720px]:grid-cols-3 @min-[720px]:divide-x @min-[720px]:divide-y-0">
          <Strip icon={<Icon.Engine size={15} />} label="Engine">
            {engine.data?.available ? (
              <span className="text-ink">Running{engine.data.gpu ? " · GPU ready" : ""}</span>
            ) : (
              <span className="text-ink-2">{engineLine(engine.data?.status?.state)}</span>
            )}
          </Strip>
          <Strip icon={<Icon.Box size={15} />} label="Job environments">
            {images.length === 0 ? (
              <span className="text-ink-2">{engine.data?.kind === "docker" ? "From Docker" : "—"}</span>
            ) : (
              <span className={imagesReady === images.length ? "text-ink" : "text-ink-2"}>
                {imagesReady} of {images.length} ready
              </span>
            )}
          </Strip>
          <Strip icon={<Icon.Jobs size={15} />} label="Running here">
            <span className="text-ink">{running.length === 0 ? "Nothing right now" : `${running.length} job${running.length > 1 ? "s" : ""}`}</span>
          </Strip>
        </div>
      </section>

      {/* This computer, live */}
      <Grid cols={4}>
        <Gauge icon={<Icon.Chip size={14} />} label="Processor" value={s ? s.cpu.utilization_pct : null} detail={s ? `${pct(s.cpu.utilization_pct)} busy${s.cpu.temperature_c ? ` · ${temp(s.cpu.temperature_c)}` : ""}` : "—"} />
        <Gauge
          icon={<Icon.Memory size={14} />}
          label="Memory"
          value={s && memUsed !== null ? (memUsed / s.memory.total_bytes) * 100 : null}
          detail={s && memUsed !== null ? `${bytes(memUsed)} of ${bytes(s.memory.total_bytes)}` : "—"}
        />
        <Gauge
          icon={<Icon.Gpu size={14} />}
          label="Graphics"
          value={gpuSample?.utilization_pct ?? null}
          none={gpuSample && gpuResting(gpuSample) ? "Idle" : undefined}
          detail={gpuSample ? gpuLine(gpuSample) : "No NVIDIA GPU"}
        />
        <Gauge
          icon={s?.power.on_ac === false ? <Icon.Battery size={14} /> : <Icon.Plug size={14} />}
          label="Power"
          value={s?.power.battery_pct ?? null}
          detail={s ? (s.power.on_ac === false ? `On battery · ${s.power.battery_pct ?? "?"}%` : s.power.battery_present ? `Plugged in · ${s.power.battery_pct ?? "?"}%` : "Mains power") : "—"}
          warn={s?.power.on_ac === false}
        />
      </Grid>

      <Columns>
        <Card
          title={room ? room.name : "Your group"}
          aside={
            room && (room.my_role === "owner" || room.my_role === "admin") ? (
              <Button variant="primary" onClick={() => setInviteFor(room)}>
                <Icon.Link size={15} /> Invite a device
              </Button>
            ) : undefined
          }
          pad={false}
        >
          {!room ? (
            <div className="p-5">
              <Empty title={signedIn ? "No group yet" : "Not connected"} action={<Button onClick={() => go("rooms")}>Open groups</Button>}>
                Groups are private: only computers with a join code from the group's host can come in.
              </Empty>
            </div>
          ) : (
            <>
              <div className="border-b border-line px-5 py-2.5 text-xs text-ink-2">
                {room.devices.filter((d) => d.online).length} of {room.devices.length} computers online · {room.members.length} {room.members.length === 1 ? "person" : "people"}
              </div>
              <ul className="divide-y divide-line">
                {room.devices.map((d) => {
                  const x = live.get(d.id) ?? d;
                  return (
                    <li key={d.id}>
                      <button onClick={() => go(`devices/${x.id}`)} className="flex w-full items-center gap-3 px-5 py-3 text-left hover:bg-surface-2" title={`${x.name}: details`}>
                        <span className={cx("flex size-9 shrink-0 items-center justify-center rounded-[6px]", x.online ? "bg-accent-soft text-accent" : "bg-surface-3 text-ink-3")}>
                          <Icon.Monitor size={16} />
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-2">
                            <span className="truncate text-[13px] font-medium text-ink">{x.name}</span>
                            {x.id === status?.device_id && <Tag tone="accent">This computer</Tag>}
                          </div>
                          <div className="num mt-0.5 text-[11px] text-ink-3">{conditionLine(x)}</div>
                        </div>
                        {x.online ? <StatusBadge state={x.health} /> : <Tag>Offline</Tag>}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </>
          )}
        </Card>

        <Card title="Recent activity">
          {(notes.data ?? []).length === 0 ? (
            <p className="text-xs text-ink-3">Nothing yet.</p>
          ) : (
            <ul className="flex flex-col gap-2.5">
              {(notes.data ?? []).slice(-6).reverse().map((n, i) => (
                <Activity key={i} n={n} />
              ))}
            </ul>
          )}
        </Card>
      </Columns>

      {/* What this computer is doing for the group: one row, cards of equal height. */}
      <div className={cx("grid grid-cols-1 items-stretch gap-5", fetching.length > 0 && "@min-[820px]:grid-cols-2")}>
        <Card title="Running on this computer" aside={<button className="font-medium text-accent hover:underline" onClick={() => go("workloads")}>All jobs</button>}>
          {running.length === 0 ? (
            <p className="flex items-center gap-2.5 text-xs text-ink-3">
              <Icon.Jobs size={14} /> No jobs from the group are running here right now.
            </p>
          ) : (
            <div className={cx("grid grid-cols-1 gap-x-8 gap-y-3", fetching.length === 0 && "@min-[820px]:grid-cols-2")}>
              {running.slice(0, 4).map((t) => (
                <TaskRow key={t.job_id} t={t} />
              ))}
            </div>
          )}
        </Card>
        {fetching.length > 0 && (
          <Card title="Getting job environments">
            <div className="flex flex-col gap-3">
              {fetching.map((i) => (
                <div key={i.reference}>
                  <div className="flex justify-between text-xs">
                    <span className="font-medium text-ink">{imageLabel(i.reference).name}</span>
                    <span className="text-ink-3">{i.state === "downloading" ? `${bytes(i.done)} / ${bytes(i.total)}` : i.state.replace("_", " ")}</span>
                  </div>
                  <div className="mt-1.5">{i.state === "downloading" ? <Progress value={i.done} max={i.total} /> : <Progress />}</div>
                </div>
              ))}
            </div>
          </Card>
        )}
      </div>
      {inviteFor && <InviteDialog room={inviteFor} onClose={() => setInviteFor(null)} />}
    </Page>
  );
}

/** One line of live conditions for a computer in the group. */
function conditionLine(d: DeviceView): string {
  const s = d.summary;
  if (!d.online || !s) return d.inventory ? deviceLine(d) : "offline";
  const parts = [`CPU ${pct(s.cpu_utilization_pct)}${s.cpu_temperature_c != null ? ` ${temp(s.cpu_temperature_c)}` : ""}`];
  parts.push(`memory ${bytes(s.memory_used_bytes)} of ${bytes(s.memory_total_bytes)}`);
  const g = s.gpus[0];
  if (g) parts.push(`GPU ${temp(g.temperature_c)}`);
  if (s.battery_pct != null) parts.push(s.on_ac === false ? `battery ${s.battery_pct}%` : `plugged in ${s.battery_pct}%`);
  return parts.join(" · ");
}

function greeting(): string {
  const h = new Date().getHours();
  return h < 12 ? "Good morning" : h < 18 ? "Good afternoon" : "Good evening";
}

function limits(p: SharingPolicy, gpuName?: string): string {
  const parts = [`up to ${p.cpu.max_cores} cores`, `${bytes(p.memory.max_bytes)} memory`];
  if (p.workloads.allow_gpu && p.gpus.some((g) => g.shared)) parts.push(`${gpuName ?? "GPU"} shared`);
  parts.push(p.power.allow_on_battery ? "also on battery" : "never on battery");
  return parts.join(" · ");
}

function engineLine(state?: string): string {
  switch (state) {
    case "installing":
      return "Setting up…";
    case "starting":
    case "checking":
      return "Starting…";
    case "wsl_missing":
      return "Needs Windows virtualization";
    case "restart_required":
      return "Restart Windows to finish";
    case "failed":
      return "Stopped (see Engine)";
    default:
      return "Not running";
  }
}

function deviceLine(d: RoomView["devices"][number]): string {
  const inv = d.inventory;
  const parts: string[] = [];
  if (inv) parts.push(`${inv.cpu.logical_cores} threads`, bytes(inv.memory.total_bytes));
  if (inv?.gpus[0]) parts.push(inv.gpus[0].name.replace("NVIDIA GeForce ", ""));
  parts.push(d.owner_email.endsWith(".invalid") ? "joined with a code" : d.owner_email);
  return parts.join(" · ");
}

function Strip({ icon, label, children }: { icon: ReactNode; label: string; children: ReactNode }) {
  return (
    <div className="flex items-center gap-3 px-5 py-3 @min-[640px]:px-6">
      <span className="text-ink-3">{icon}</span>
      <span className="text-xs text-ink-3">{label}</span>
      <span className="ml-auto truncate text-[13px] font-medium">{children}</span>
    </div>
  );
}

function Gauge({ icon, label, value, none = "—", detail, warn }: { icon: ReactNode; label: string; value: number | null; /** Shown without a value. */ none?: string; detail: string; warn?: boolean }) {
  const v = value === null ? null : Math.max(0, Math.min(100, value));
  return (
    <div className="panel min-w-0 px-5 py-4">
      <div className="flex items-center justify-between gap-2">
        <span className="flex items-center gap-2 text-xs text-ink-2">
          <span className="text-ink-3">{icon}</span>
          {label}
        </span>
        <span className="num text-[20px] font-semibold tracking-[-0.01em] text-ink">{v === null ? none : `${Math.round(v)}%`}</span>
      </div>
      <div className="mt-3">
        <Bar value={v} tone={warn ? "warn" : "accent"} />
      </div>
      <div className="mt-2 truncate text-xs text-ink-2">{detail}</div>
    </div>
  );
}

function TaskRow({ t }: { t: LocalTask }) {
  const f = t.progress?.fraction ?? null;
  return (
    <div>
      <div className="flex justify-between gap-3 text-xs">
        <span className="truncate font-medium text-ink">{t.name}</span>
        <span className="num shrink-0 text-ink-3">{f !== null ? pct(f * 100) : `running for ${duration(t.running_for_s)}`}</span>
      </div>
      {/* A job that reports no progress gets no bar: one that only moves says nothing and costs power for hours. */}
      {f !== null && <div className="mt-1.5"><Progress value={f} max={1} tone="ok" /></div>}
    </div>
  );
}

function Activity({ n }: { n: Notification }) {
  const tone = n.severity === "critical" ? "text-critical" : n.severity === "warning" ? "text-throttle" : "text-ink-3";
  return (
    <li className="flex gap-2.5 text-xs">
      <span className={cx("mt-0.5", tone)}>{n.severity === "info" ? <Icon.Check size={13} /> : <Icon.Alert size={13} />}</span>
      <span className="min-w-0 flex-1 text-ink-2">{n.message}</span>
      <span className="num shrink-0 text-ink-3">{new Date(n.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}</span>
    </li>
  );
}

export function InviteDialog({ room, onClose }: { room: RoomView; onClose: () => void }) {
  const [worker, setWorker] = useState(false);
  const [code, setCode] = useState<JoinCodeResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const make = async () => {
    setBusy(true);
    setError(null);
    try {
      setCode(await api.joinCode(room.id));
    } catch (e) {
      setError(e instanceof AgentError ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      title={`Invite a device to ${room.name}`}
      onClose={onClose}
      footer={
        <Button variant={code ? "secondary" : "primary"} onClick={code ? onClose : make} disabled={busy}>
          {code ? "Done" : busy ? "Creating…" : "Create join code"}
        </Button>
      }
    >
      <div className="mb-3 flex gap-1" aria-label="Device type">
        <Button variant={worker ? "ghost" : "primary"} aria-pressed={!worker} onClick={() => setWorker(false)}>Windows app</Button>
        <Button variant={worker ? "primary" : "ghost"} aria-pressed={worker} onClick={() => setWorker(true)}>Linux worker</Button>
      </div>
      {worker ? (
        <div className="space-y-2 text-[13px] leading-relaxed text-ink-2">
          <p>Use the Linux worker kit for your device. Choose arm64 for a 64-bit Raspberry Pi or amd64 for an x86 Linux server.</p>
          <p>On the device, run <code>./ncompute-worker run</code>. In another terminal, run <code>./ncompute-worker join --name "Your name"</code> and paste the join code.</p>
          <p>When the worker is online, check its resources under <b>Devices</b>.</p>
        </div>
      ) : (
        <p className="text-[13px] leading-relaxed text-ink-2">
          Send the invite link: it opens Ncompute on the other computer with the code filled in. Or open Ncompute there, choose <b>Join a group</b>, and
          paste the code. The code includes what the app needs to verify the group host.
        </p>
      )}
      {code && (
        <div className="mt-4">
          {worker ? (
            <div className="flex flex-col gap-2">
              <CopyField value={code.join_code} label="Join code" />
              <p className="text-[11px] text-ink-3">Valid for 7 days, up to 10 devices. Send the code privately.</p>
            </div>
          ) : (
            <InviteShare code={code.join_code} group={room.name} expiresAt={code.expires_at}>
              <p className="text-[11px] text-ink-3">Valid for 7 days, up to 10 devices.</p>
            </InviteShare>
          )}
        </div>
      )}
      {error && (
        <div className="mt-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
    </Modal>
  );
}
