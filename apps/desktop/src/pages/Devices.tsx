import { useEffect, useState, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { LineChart, type Point } from "../components/LineChart";
import { Bar, Button, Card, Columns, cx, Empty, Grid, imageLabel, KV, Notice, Page, Stack, Stat, StatusBadge, TableWrap, Tag, td, th } from "../components/ui";
import { api } from "../lib/api";
import { ago, bytes, cores, pct, shortId, temp, watts } from "../lib/format";
import { useAgent, usePoll, useTelemetry } from "../lib/store";
import type { DeviceView, HealthState, Layers } from "../lib/types";

// ------------------------------------------------------------------ history (this session)

interface HistPoint {
  t: number;
  cpu: number | null;
  cpuTemp: number | null;
  mem: number | null;
  gpuTemp: number | null;
  gpuUtil: number | null;
}

/** Conditions seen while the app is open, per computer (kept across page switches). */
const HISTORY = new Map<string, HistPoint[]>();
const MAX_POINTS = 720;
const WINDOW_MS = 15 * 60 * 1000;

function record(devices: DeviceView[]) {
  for (const d of devices) {
    const s = d.summary;
    if (!s || !d.last_seen_at || !d.online) continue;
    const t = new Date(d.last_seen_at).getTime();
    const h = HISTORY.get(d.id) ?? [];
    if (h.length && h[h.length - 1]!.t >= t) continue;
    const g = s.gpus[0];
    h.push({
      t,
      cpu: s.cpu_utilization_pct,
      cpuTemp: s.cpu_temperature_c,
      mem: s.memory_total_bytes > 0 ? (s.memory_used_bytes / s.memory_total_bytes) * 100 : null,
      gpuTemp: g?.temperature_c ?? null,
      gpuUtil: g?.utilization_pct ?? null,
    });
    while (h.length > MAX_POINTS) h.shift();
    HISTORY.set(d.id, h);
  }
}

// ------------------------------------------------------------------ helpers

const schedulable = (l: Layers) => Math.max(0, Math.min(l.contributed, l.available + l.utilized) - l.reserved);
const inUse = (l: Layers) => l.utilized + l.reserved;

function plainGpu(name: string): string {
  return name.replace(/^NVIDIA GeForce /, "").replace(/^NVIDIA /, "");
}

function plainCpu(brand: string): string {
  return brand
    .replace(/\(R\)|\(TM\)|\(tm\)/g, "")
    .replace(/\s+CPU\s+@.*$/, "")
    .replace(/\d+(th|rd|nd|st) Gen /, "")
    .replace(/\s+Processor$/, "")
    .replace(/\s+/g, " ")
    .trim();
}

function owner(d: DeviceView): string {
  return d.owner_email.endsWith(".invalid") ? "joined with a code" : d.owner_email;
}

function tempTone(c: number | null | undefined, limit: number): "series" | "warn" | "critical" {
  if (c == null) return "series";
  return c >= limit ? "critical" : c >= limit - 10 ? "warn" : "series";
}

function powerLine(d: DeviceView): { text: string; icon: ReactNode; warn: boolean } {
  const s = d.summary;
  if (!s) return { text: "—", icon: <Icon.Plug size={14} />, warn: false };
  if (!d.inventory?.power.has_battery || s.battery_pct == null) return { text: "Mains power", icon: <Icon.Plug size={14} />, warn: false };
  if (s.on_ac === false) return { text: `On battery · ${s.battery_pct}%`, icon: <Icon.Battery size={14} />, warn: true };
  return { text: `Plugged in · ${s.battery_pct}%`, icon: <Icon.Plug size={14} />, warn: false };
}

function linkTo(d: DeviceView, me: string | null | undefined) {
  return d.summary?.links?.find((l) => l.peer === me)?.link ?? null;
}

function linkText(l: NonNullable<ReturnType<typeof linkTo>>): string {
  const parts: string[] = [];
  if (l.rtt_ms != null) parts.push(`${l.rtt_ms.toFixed(l.rtt_ms < 10 ? 1 : 0)} ms`);
  if (l.throughput_mbps != null) parts.push(`${l.throughput_mbps.toFixed(0)} Mbit/s`);
  if (l.relayed) parts.push("relayed");
  return parts.join(" · ") || "measuring";
}

// ------------------------------------------------------------------ page

export function Devices({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const devices = usePoll(() => (signedIn ? api.devices() : Promise.resolve([] as DeviceView[])), 3000, [signedIn], "devices");
  const [selected, setSelectedState] = useState<string | null>(() => /^#devices\/([0-9a-f-]{36})/.exec(window.location.hash)?.[1] ?? null);
  const setSelected = (id: string | null) => {
    setSelectedState(id);
    window.history.replaceState(null, "", id ? `#devices/${id}` : "#devices");
  };
  const list = devices.data ?? [];

  useEffect(() => {
    if (devices.data) record(devices.data);
  }, [devices.data]);

  const me = status?.device_id;
  const sorted = [...list].sort((a, b) => Number(b.id === me) - Number(a.id === me) || Number(b.online) - Number(a.online) || a.name.localeCompare(b.name));
  const current = sorted.find((d) => d.id === selected) ?? null;

  if (current) return <ComputerDetail d={current} me={me} back={() => setSelected(null)} />;

  const online = list.filter((d) => d.online && !d.revoked);
  const sharedCores = online.reduce((n, d) => n + (d.capacity ? schedulable(d.capacity.cpu_millicores) : 0), 0);
  const sharedMem = online.reduce((n, d) => n + (d.capacity ? schedulable(d.capacity.memory_bytes) : 0), 0);
  const gpus = online.reduce((n, d) => n + (d.capacity?.gpus.filter((g) => g.shared).length ?? 0), 0);

  return (
    <Page title="Computers" subtitle="Computers and headless workers in your groups, with their live conditions." actions={<Button onClick={() => go("rooms")}><Icon.Link size={15} /> Invite a device</Button>}>
      {!signedIn ? (
        <Empty title="Sign in to see your group's devices" />
      ) : devices.error ? (
        <Notice tone="error">{devices.error.message}</Notice>
      ) : (
        <>
          <Grid cols={4}>
            <Stat label="Online" icon={<Icon.Devices size={14} />} value={`${online.length} of ${list.length}`} sub="devices in your groups" />
            <Stat label="Shared processors" icon={<Icon.Chip size={14} />} value={`${cores(sharedCores)} cores`} sub="free for jobs now" />
            <Stat label="Shared memory" icon={<Icon.Memory size={14} />} value={bytes(sharedMem)} sub="free for jobs now" />
            <Stat label="Graphics cards" icon={<Icon.Gpu size={14} />} value={gpus} sub={gpus === 1 ? "shared for GPU jobs" : "shared for GPU jobs"} />
          </Grid>
          <div className="grid grid-cols-1 gap-5 @min-[960px]:grid-cols-2">
            {sorted.map((d) => (
              <ComputerCard key={d.id} d={d} me={me} open={() => setSelected(d.id)} />
            ))}
          </div>
          {list.length === 0 && !devices.loading && <Empty title="No devices yet">Invite a device with a join code from the Groups page.</Empty>}
        </>
      )}
    </Page>
  );
}

const architectureNames: Record<string, string> = { aarch64: "ARM64", arm64: "ARM64", x86_64: "x64", amd64: "x64" };

function Head({ d, me }: { d: DeviceView; me: string | null | undefined }) {
  const arch = architectureNames[d.arch] ?? d.arch;
  return (
    <div className="flex items-start gap-3">
      <span className={cx("flex size-10 shrink-0 items-center justify-center rounded-[6px]", d.online ? "bg-accent-soft text-accent" : "bg-surface-3 text-ink-3")}>
        <Icon.Monitor size={18} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="truncate text-[14px] font-semibold text-ink">{d.name}</span>
          {d.id === me && <Tag tone="accent">This computer</Tag>}
        </div>
        <div className="mt-0.5 text-xs text-ink-2 [overflow-wrap:anywhere]">{[d.os, arch, owner(d)].filter(Boolean).join(" · ")}</div>
      </div>
      <div className="shrink-0">{d.revoked ? <Tag tone="warn">Removed</Tag> : d.online ? <StatusBadge state={d.health} /> : <Tag>Offline · {ago(d.last_seen_at)}</Tag>}</div>
    </div>
  );
}

function Condition({ icon, label, value, bar, max = 100, tone = "series" }: { icon: ReactNode; label: string; value: ReactNode; bar: number | null; max?: number; tone?: "series" | "warn" | "critical" }) {
  return (
    <div className="grid grid-cols-[18px_88px_minmax(0,1fr)] items-center gap-x-3 gap-y-1.5 @min-[520px]:grid-cols-[18px_88px_minmax(0,1fr)_minmax(0,190px)]">
      <span className="text-ink-3">{icon}</span>
      <span className="text-xs text-ink-2">{label}</span>
      <Bar value={bar} max={max} tone={tone === "series" ? "accent" : tone} />
      <span className="num col-span-3 truncate text-right text-xs text-ink @min-[520px]:col-span-1">{value}</span>
    </div>
  );
}

function ComputerCard({ d, me, open }: { d: DeviceView; me: string | null | undefined; open: () => void }) {
  const s = d.summary;
  const inv = d.inventory;
  const g = s?.gpus[0];
  const gi = inv?.gpus[0];
  const power = powerLine(d);
  const link = d.id === me ? null : linkTo(d, me);
  const c = d.capacity;
  // Offline: the last conditions it reported, dimmed (the tag says how old they are).
  const live = !!s;
  return (
    <section className="panel flex min-w-0 flex-col">
      <div className="border-b border-line px-5 py-4">
        <Head d={d} me={me} />
        <div className="mt-3 text-xs text-ink-3">
          {[inv && plainCpu(inv.cpu.brand), inv && `${inv.cpu.logical_cores} threads`, inv && bytes(inv.memory.total_bytes), gi && plainGpu(gi.name), d.os].filter(Boolean).join(" · ")}
        </div>
      </div>
      <div className={cx("flex flex-col gap-3 px-5 py-4", (!live || !d.online) && "opacity-55")}>
        <Condition
          icon={<Icon.Chip size={14} />}
          label="Processor"
          bar={live ? s!.cpu_utilization_pct : null}
          value={live ? `${pct(s!.cpu_utilization_pct)} busy${s!.cpu_temperature_c != null ? ` · ${temp(s!.cpu_temperature_c)}` : ""}` : "—"}
          tone={tempTone(s?.cpu_temperature_c, 90)}
        />
        <Condition
          icon={<Icon.Memory size={14} />}
          label="Memory"
          bar={live ? s!.memory_used_bytes : null}
          max={s?.memory_total_bytes || 1}
          value={live ? `${bytes(s!.memory_used_bytes)} of ${bytes(s!.memory_total_bytes)}` : "—"}
        />
        <Condition
          icon={<Icon.Gpu size={14} />}
          label="Graphics"
          bar={live && g ? (g.utilization_pct ?? (g.vram_used_bytes != null && g.vram_total_bytes ? (g.vram_used_bytes / g.vram_total_bytes) * 100 : null)) : null}
          value={!gi ? "No NVIDIA GPU" : live && g ? [g.utilization_pct != null ? `${pct(g.utilization_pct)} busy` : null, temp(g.temperature_c), g.vram_used_bytes != null ? `${bytes(g.vram_used_bytes)} VRAM` : null].filter(Boolean).join(" · ") : "—"}
          tone={tempTone(g?.temperature_c, gi?.thermal_limits?.slowdown_c ?? 87)}
        />
        <Condition icon={power.icon} label="Power" bar={live && s!.battery_pct != null ? s!.battery_pct : null} value={live ? power.text : "—"} tone={power.warn ? "warn" : "series"} />
      </div>
      <div className="mt-auto flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-t border-line bg-surface-2/50 px-5 py-3 text-xs text-ink-2">
        <span className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1">
          <span className="truncate">
            Shares{" "}
            <b className="font-medium text-ink">
              {c ? `${cores(c.cpu_millicores.contributed)} cores · ${bytes(c.memory_bytes.contributed)}` : "nothing"}
              {c?.gpus.some((x) => x.shared) ? " · GPU" : ""}
            </b>
          </span>
          {link && (
            <span className="flex items-center gap-1.5">
              <Icon.Wifi size={13} /> {linkText(link)}
            </span>
          )}
        </span>
        <button onClick={open} className="flex items-center gap-1 font-medium text-accent hover:underline">
          Details <Icon.ChevronRight size={13} />
        </button>
      </div>
    </section>
  );
}

// ------------------------------------------------------------------ detail

function series(h: HistPoint[], key: keyof Omit<HistPoint, "t">): Point[] {
  return h.map((p) => ({ t: p.t, v: p[key] }));
}

function subsystemName(id: string): string {
  if (id === "cpu") return "Processor";
  if (id === "memory") return "Memory";
  if (id === "power") return "Power";
  if (id === "agent") return "Ncompute agent";
  const m = /^gpu(\d+)$/.exec(id);
  return m ? `Graphics card ${Number(m[1]) + 1}` : id;
}

function subsystemValue(id: string, metric: number | null): string {
  if (metric == null) return "—";
  if (id === "cpu" || id.startsWith("gpu")) return temp(metric);
  if (id === "memory") return `${pct(metric)} in use`;
  if (id === "power") return `${metric.toFixed(0)}% battery`;
  return "—";
}

function ComputerDetail({ d, me, back }: { d: DeviceView; me: string | null | undefined; back: () => void }) {
  const s = d.summary;
  const inv = d.inventory;
  const { history } = useTelemetry();
  // This computer: the agent's own last 15 minutes; others: what this app saw while open.
  const h: HistPoint[] =
    d.id === me && history.length > 1
      ? history.map((x) => ({
          t: new Date(x.at).getTime(),
          cpu: x.cpu.utilization_pct,
          cpuTemp: x.cpu.temperature_c,
          mem: x.memory.total_bytes > 0 ? (1 - x.memory.available_bytes / x.memory.total_bytes) * 100 : null,
          gpuTemp: x.gpus[0]?.temperature_c ?? null,
          gpuUtil: x.gpus[0]?.utilization_pct ?? null,
        }))
      : (HISTORY.get(d.id) ?? []);
  const gi = inv?.gpus[0];
  const g = s?.gpus[0];
  const c = d.capacity;
  const power = powerLine(d);
  const links = s?.links ?? [];
  const names = useDeviceNames();

  return (
    <Page
      title={d.name}
      subtitle={`${owner(d)} · ${d.os} ${d.arch} · agent v${d.agent_version} · ${d.online ? `updated ${ago(d.last_seen_at)}` : `last seen ${ago(d.last_seen_at)}`}`}
      back={
        <button onClick={back} className="flex items-center gap-1.5 text-xs font-medium text-ink-2 hover:text-ink">
          <Icon.Back size={14} /> All computers
        </button>
      }
      actions={d.revoked ? <Tag tone="warn">Removed</Tag> : d.online ? <StatusBadge state={d.health} size="md" /> : <Tag>Offline</Tag>}
    >
      <Grid cols={4}>
        <Stat label="Processor" icon={<Icon.Chip size={14} />} value={s ? pct(s.cpu_utilization_pct) : "—"} sub={s?.cpu_temperature_c != null ? `busy · ${temp(s.cpu_temperature_c)}` : "busy"} />
        <Stat label="Memory" icon={<Icon.Memory size={14} />} value={s ? bytes(s.memory_used_bytes) : "—"} sub={s ? `of ${bytes(s.memory_total_bytes)} in use` : undefined} />
        <Stat
          label="Graphics"
          icon={<Icon.Gpu size={14} />}
          value={g ? temp(g.temperature_c) : "—"}
          sub={gi ? [plainGpu(gi.name), g?.power_w != null ? watts(g.power_w) : null].filter(Boolean).join(" · ") : "No NVIDIA GPU"}
        />
        <Stat label="Power" icon={power.icon} value={s?.battery_pct != null ? `${s.battery_pct}%` : "Mains"} sub={power.text} />
      </Grid>

      <Columns>
        <Stack>
          <Card title="Live conditions" aside={<span>{d.id === me ? "last 15 minutes" : "since this app opened"} · {h.length} readings</span>}>
            <div className="grid grid-cols-1 gap-x-6 gap-y-5 @min-[640px]:grid-cols-2">
              <Chart title="Processor load" points={series(h, "cpu")} unit="%" max={100} />
              <Chart title="Processor temperature" points={series(h, "cpuTemp")} unit="°C" thresholds={[{ value: 95, label: "hot", tone: "throttle" }]} />
              <Chart title="Memory in use" points={series(h, "mem")} unit="%" max={100} />
              <Chart
                title="Graphics temperature"
                points={series(h, "gpuTemp")}
                unit="°C"
                thresholds={gi?.thermal_limits?.slowdown_c ? [{ value: gi.thermal_limits.slowdown_c, label: "slowdown", tone: "throttle" }] : []}
                empty={gi ? undefined : "No NVIDIA GPU"}
              />
            </div>
          </Card>

          <Card title="Health" pad={false}>
            <TableWrap>
              <table className="w-full text-[13px]">
                <thead className="bg-surface-2">
                  <tr>
                    <th className={th}>Part</th>
                    <th className={th}>State</th>
                    <th className={cx(th, "text-right")}>Reading</th>
                    <th className={cx(th, "text-right")}>Limit</th>
                    <th className={th}>Since</th>
                  </tr>
                </thead>
                <tbody>
                  {(s?.subsystems ?? []).map((x) => (
                    <tr key={x.subsystem} className="border-t border-line">
                      <td className={cx(td, "text-ink")}>{subsystemName(x.subsystem)}</td>
                      <td className={td}>
                        <StatusBadge state={x.state as HealthState} />
                        {x.state !== "HEALTHY" && x.reason && <div className="mt-1 text-xs text-ink-2">{x.reason}</div>}
                      </td>
                      <td className={cx(td, "num text-right text-ink")}>{subsystemValue(x.subsystem, x.metric)}</td>
                      <td className={cx(td, "num text-right text-ink-2")}>{x.critical_c != null ? temp(x.critical_c) : "—"}</td>
                      <td className={cx(td, "whitespace-nowrap text-ink-2")}>{ago(x.since)}</td>
                    </tr>
                  ))}
                  {!s?.subsystems?.length && (
                    <tr>
                      <td className={cx(td, "text-ink-3")} colSpan={5}>
                        No health report yet.
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </TableWrap>
          </Card>

          <Card title="Shared with the group" aside={<span>in use · shared · installed</span>}>
            {c ? (
              <div className="flex flex-col gap-4">
                <Share label="Processor" l={c.cpu_millicores} fmt={(v) => `${cores(v)} cores`} />
                <Share label="Memory" l={c.memory_bytes} fmt={(v) => bytes(v)} />
                <Share label="Disk" l={c.storage_bytes} fmt={(v) => bytes(v, 0)} />
                {c.gpus.map((x) => (
                  <Share key={x.uuid} label={`${plainGpu(x.name)} memory`} l={x.vram_bytes} fmt={(v) => bytes(v)} off={!x.shared} />
                ))}
              </div>
            ) : (
              <p className="text-xs text-ink-3">This computer has not reported what it shares.</p>
            )}
          </Card>
        </Stack>

        <Stack>
          <Card title="Hardware">
            {inv ? (
              <KV
                rows={[
                  ["Processor", plainCpu(inv.cpu.brand)],
                  ["Cores", `${inv.cpu.physical_cores ?? "?"} cores · ${inv.cpu.logical_cores} threads`],
                  ["Base clock", inv.cpu.base_mhz ? `${(inv.cpu.base_mhz / 1000).toFixed(2)} GHz` : "—"],
                  ["Memory", `${bytes(inv.memory.total_bytes)} · swap ${bytes(inv.memory.swap_total_bytes)}`],
                  ...(gi
                    ? ([
                        ["Graphics", plainGpu(gi.name)],
                        ["Video memory", bytes(gi.vram_total_bytes)],
                        ["Driver", `${gi.driver_version ?? "—"}${gi.cuda_driver_version ? ` · CUDA ${gi.cuda_driver_version}` : ""}`],
                        ["GPU limits", [gi.power_limit_w ? `${gi.power_limit_w.toFixed(0)} W` : null, gi.thermal_limits?.slowdown_c ? `slows at ${gi.thermal_limits.slowdown_c} °C` : null].filter(Boolean).join(" · ") || "—"],
                      ] as [ReactNode, ReactNode][])
                    : ([["Graphics", "No NVIDIA GPU"]] as [ReactNode, ReactNode][])),
                  ["System", inv.os.version ? (inv.os.version.startsWith(inv.os.name) ? inv.os.version : `${inv.os.name} ${inv.os.version}`) : inv.os.name],
                  ["Battery", inv.power.has_battery ? "yes" : "no"],
                  ["Device ID", <span className="font-mono text-xs">{shortId(d.id, 13)}</span>],
                ]}
              />
            ) : (
              <p className="text-xs text-ink-3">No hardware report yet.</p>
            )}
          </Card>

          <Card title="Network links" pad={false}>
            {links.length === 0 ? (
              <p className="px-5 py-4 text-xs text-ink-3">No measured links yet.</p>
            ) : (
              <ul className="divide-y divide-line">
                {links.map((l) => (
                  <li key={l.peer} className="flex items-center justify-between gap-3 px-5 py-3 text-[13px]">
                    <span className="flex min-w-0 items-center gap-2">
                      <Icon.Wifi size={14} />
                      <span className="truncate text-ink">{l.peer === me ? "This computer" : (names[l.peer] ?? shortId(l.peer))}</span>
                    </span>
                    <span className="num shrink-0 text-xs text-ink-2">
                      {linkText(l.link)}
                      {l.link.loss != null && l.link.loss > 0.001 ? ` · ${(l.link.loss * 100).toFixed(1)}% loss` : ""}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </Card>

          <Card title="Job environments" aside={<span>{s?.cached_images?.length ?? 0} ready</span>} pad={false}>
            <ul className="divide-y divide-line">
              {(s?.cached_images ?? []).map((ref) => {
                const l = imageLabel(ref);
                return (
                  <li key={ref} className="flex items-center gap-3 px-5 py-2.5 text-[13px]">
                    <span className="flex size-7 items-center justify-center rounded-[6px] bg-ok-soft text-ok">
                      <Icon.Check size={14} />
                    </span>
                    <span className="min-w-0 truncate text-ink">
                      {l.name} <span className="text-ink-3">· {l.detail}</span>
                    </span>
                  </li>
                );
              })}
              {!s?.cached_images?.length && <li className="px-5 py-4 text-xs text-ink-3">None reported.</li>}
            </ul>
          </Card>
        </Stack>
      </Columns>
    </Page>
  );
}

function Chart({ title, points, unit, max, thresholds = [], empty }: { title: string; points: Point[]; unit: string; max?: number; thresholds?: { value: number; label: string; tone: "warm" | "throttle" | "critical" }[]; empty?: string }) {
  const last = [...points].reverse().find((p) => p.v != null)?.v;
  return (
    <div className="min-w-0">
      <div className="mb-1 flex items-baseline justify-between gap-2 text-xs">
        <span className="font-medium text-ink">{title}</span>
        <span className="num text-ink-2">{last != null ? `${last.toFixed(0)} ${unit}` : "—"}</span>
      </div>
      <LineChart points={points} unit={unit} min={0} max={max} thresholds={thresholds} windowMs={WINDOW_MS} height={110} emptyText={empty ?? "Collecting readings…"} />
    </div>
  );
}

function Share({ label, l, fmt, off }: { label: string; l: Layers; fmt: (v: number) => string; off?: boolean }) {
  return (
    <div>
      <div className="mb-1.5 flex items-baseline justify-between gap-3 text-xs">
        <span className="text-ink-2">
          {label}
          {off && <span className="text-ink-3"> · not shared</span>}
        </span>
        <span className="num text-ink">
          {fmt(inUse(l))} · {fmt(l.contributed)} <span className="text-ink-3">· {fmt(l.physical)}</span>
        </span>
      </div>
      <div className="relative h-1.5 w-full overflow-hidden rounded-[2px] bg-surface-3">
        <div className="absolute inset-y-0 left-0 rounded-[2px] bg-accent-soft" style={{ width: `${l.physical ? Math.min(100, (l.contributed / l.physical) * 100) : 0}%` }} />
        <div className="absolute inset-y-0 left-0 rounded-[2px] bg-accent" style={{ width: `${l.physical ? Math.min(100, (inUse(l) / l.physical) * 100) : 0}%` }} />
      </div>
    </div>
  );
}

/** Names of the computers in the group, for link rows. */
function useDeviceNames(): Record<string, string> {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const devices = usePoll(() => (signedIn ? api.devices() : Promise.resolve([] as DeviceView[])), 15000, [signedIn], "devices");
  const m: Record<string, string> = {};
  for (const d of devices.data ?? []) m[d.id] = d.name;
  return m;
}
