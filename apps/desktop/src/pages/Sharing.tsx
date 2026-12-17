import { useEffect, useState } from "react";
import { Button, Card, Field, Grid, inputClass, Notice, Page, Tag, Toggle } from "../components/ui";
import { useSharing } from "../components/SharingSwitch";
import { api, AgentError } from "../lib/api";
import { bytes, GiB } from "../lib/format";
import { NODE_IMAGE, PYTHON_IMAGE, PYTORCH_CPU_IMAGE } from "../lib/jobRuntimes";
import { rebase } from "../lib/sharingState";
import { useAgent } from "../lib/store";
import type { SharingPolicy, StoreStatus } from "../lib/types";

const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const hhmm = (m: number) => `${String(Math.floor(m / 60)).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
const toMin = (s: string) => {
  const [h, m] = s.split(":").map(Number);
  return (h ?? 0) * 60 + (m ?? 0);
};

export function Sharing() {
  const { inventory } = useAgent();
  const { policy: live, state } = useSharing();
  const [policy, setPolicy] = useState<SharingPolicy | null>(null);
  const [saved, setSaved] = useState<SharingPolicy | null>(null);
  const [msg, setMsg] = useState<{ tone: "info" | "error"; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [store, setStore] = useState<StoreStatus | null>(null);

  useEffect(() => {
    api.storage().then(setStore).catch(() => setStore(null));
  }, []);

  // First load, and changes made elsewhere while this page is open (the switch at the top).
  const now = live.data;
  useEffect(() => {
    if (!now || (saved && now.version <= saved.version)) return;
    setPolicy((p) => (p && saved ? rebase(p, saved, now) : now));
    setSaved(now);
  }, [now, saved]);

  if (!policy || !inventory) return <Page title="Sharing">
    {live.error ? <Notice tone="error">{live.error.message}</Notice> : "Loading…"}
  </Page>;
  const dirty = JSON.stringify(policy) !== JSON.stringify(saved);
  const set = (f: (p: SharingPolicy) => void) =>
    setPolicy((p) => {
      const c = structuredClone(p!);
      f(c);
      return c;
    });

  const save = async () => {
    setBusy(true);
    setMsg(null);
    try {
      const p = await api.saveSharing(rebase(policy, saved ?? policy, await api.sharing()));
      setPolicy(p);
      setSaved(p);
      void live.refresh();
      setMsg({ tone: "info", text: `Saved (version ${p.version}). Limits apply on this computer immediately.` });
    } catch (e) {
      setMsg({ tone: "error", text: e instanceof AgentError ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const stop = async () => {
    if (!confirm("Stop all remote workloads now and turn sharing off?")) return;
    setStopping(true);
    setMsg(null);
    try {
      const r = await api.emergencyStop();
      setMsg({ tone: "info", text: `Stopped ${r.stopped_workloads} workload(s). Sharing is off.` });
      setPolicy(current => current && { ...current, enabled: false });
      const p = await api.sharing().catch(() => null);
      if (p) {
        setPolicy(p);
        setSaved(p);
      }
      void live.refresh();
    } catch (error) {
      setMsg({ tone: "error", text: error instanceof Error ? error.message : String(error) });
    } finally {
      setStopping(false);
    }
  };

  const memTotal = inventory.memory.total_bytes;

  return (
    <Page
      title="Sharing"
      subtitle="You decide what other members can use. Limits are enforced on this computer, even when it is offline."
      actions={
        <>
          <Button variant="stop" onClick={stop} disabled={stopping}>{stopping ? "Stopping…" : "Emergency stop"}</Button>
          <Button variant="primary" onClick={save} disabled={!dirty || busy || stopping}>
            {busy ? "Saving…" : "Save changes"}
          </Button>
        </>
      }
    >
      {msg && <Notice tone={msg.tone === "error" ? "error" : "info"}>{msg.text}</Notice>}

      <Card>
        <div className="flex items-center justify-between gap-4">
          <div>
            <div className="text-[14px] font-semibold text-ink">Share this computer</div>
            <div className="text-xs text-ink-2">
              Off by default. While off, nothing runs here for anyone else, whatever the limits below say.
            </div>
          </div>
          <Toggle label="Share this computer" checked={policy.enabled} onChange={(v) => set((p) => (p.enabled = v))} />
        </div>
        {state && state.kind !== "on" && state.kind !== "off" && (
          <div className="mt-3">
            <Notice tone={state.kind === "battery" || state.kind === "battery-low" || state.kind === "held" ? "warn" : "info"}>
              {state.title}. {state.detail}
              {state.kind === "battery" && " To share now, turn on “Allow work while on battery” below."}
            </Notice>
          </div>
        )}
      </Card>

      <OwnerUseCard policy={policy} set={set} />

      <Grid cols={2}>
        <Card title="CPU & memory">
          <div className="flex flex-col gap-4">
            <Field label={`CPU cores: ${policy.cpu.max_cores} of ${inventory.cpu.logical_cores}`}>
              <input type="range" min={0} max={inventory.cpu.logical_cores} value={policy.cpu.max_cores} onChange={(e) => set((p) => (p.cpu.max_cores = +e.target.value))} className="accent-[var(--accent)]" />
            </Field>
            <Field label={`Maximum utilization of shared cores: ${policy.cpu.max_utilization_pct}%`} hint="Container CPU quota is scaled by this percentage.">
              <input type="range" min={10} max={100} step={5} value={policy.cpu.max_utilization_pct} onChange={(e) => set((p) => (p.cpu.max_utilization_pct = +e.target.value))} className="accent-[var(--accent)]" />
            </Field>
            <Field label={`Memory: ${bytes(policy.memory.max_bytes)} of ${bytes(memTotal, 0)}`}>
              <input type="range" min={0} max={Math.floor(memTotal / GiB)} value={Math.floor(policy.memory.max_bytes / GiB)} onChange={(e) => set((p) => (p.memory.max_bytes = +e.target.value * GiB))} className="accent-[var(--accent)]" />
            </Field>
            <Field
              label="Storage for artifacts & checkpoints (GiB)"
              hint={`0 = no cap. Above the cap, the oldest checkpoint copies kept for other devices are removed first; checkpoints of work running here are never removed.${store ? ` In use now: ${bytes(store.usage_bytes)}${store.last?.over_quota ? " (above the cap: only recent or in-use data is left)" : ""}.` : ""}`}
            >
              <input type="number" min={0} className={inputClass} value={Math.round(policy.storage.max_bytes / GiB)} onChange={(e) => set((p) => (p.storage.max_bytes = Math.max(0, +e.target.value) * GiB))} />
            </Field>
          </div>
        </Card>

        <Card title="GPUs">
          {inventory.gpus.length === 0 ? (
            <p className="text-xs text-ink-2">No NVIDIA GPU detected on this computer.</p>
          ) : (
            <div className="flex flex-col gap-4">
              <div className="flex items-center justify-between">
                <span className="text-[13px] text-ink">Allow GPU workloads</span>
                <Toggle label="Allow GPU workloads" checked={policy.workloads.allow_gpu} onChange={(v) => set((p) => (p.workloads.allow_gpu = v))} />
              </div>
              {inventory.gpus.map((g) => {
                const share = policy.gpus.find((x) => x.uuid === g.uuid);
                const upsert = (f: (s: SharingPolicy["gpus"][number]) => void) =>
                  set((p) => {
                    let s = p.gpus.find((x) => x.uuid === g.uuid);
                    if (!s) {
                      s = { uuid: g.uuid, shared: false, max_vram_bytes: 0, max_power_w: null };
                      p.gpus.push(s);
                    }
                    f(s);
                  });
                return (
                  <div key={g.uuid} className="flex flex-col gap-3 rounded-md bg-surface-2 p-3">
                    <div className="flex items-center justify-between">
                      <span className="text-[13px] font-medium text-ink">{g.name}</span>
                      <Toggle label={`Share ${g.name}`} checked={!!share?.shared} onChange={(v) => upsert((s) => (s.shared = v))} />
                    </div>
                    <Field label={`VRAM: ${bytes(share?.max_vram_bytes ?? 0)} of ${bytes(g.vram_total_bytes, 0)}`}>
                      <input type="range" min={0} max={g.vram_total_bytes} step={256 * 1024 * 1024} value={share?.max_vram_bytes ?? 0} onChange={(e) => upsert((s) => (s.max_vram_bytes = +e.target.value))} className="accent-[var(--accent)]" />
                    </Field>
                    <Field label="Power cap for Ncompute work (W)" hint={`Admission limit only; the driver limit (${g.power_limit_w ?? "—"} W) is never changed.`}>
                      <input type="number" min={0} className={inputClass} placeholder="no cap" value={share?.max_power_w ?? ""} onChange={(e) => upsert((s) => (s.max_power_w = e.target.value === "" ? null : +e.target.value))} />
                    </Field>
                  </div>
                );
              })}
            </div>
          )}
        </Card>
      </Grid>

      <Grid cols={2}>
        <Card title="Thermal & power">
          <div className="flex flex-col gap-4">
            <Field label="Maximum GPU temperature (°C)" hint="Leave empty to use the GPU's own limits. A lower value makes Ncompute back off earlier.">
              <input type="number" className={inputClass} placeholder="hardware limits" value={policy.thermal.max_gpu_temp_c ?? ""} onChange={(e) => set((p) => (p.thermal.max_gpu_temp_c = e.target.value === "" ? null : +e.target.value))} />
            </Field>
            <Field label="Maximum CPU temperature (°C)">
              <input type="number" className={inputClass} placeholder="hardware limits" value={policy.thermal.max_cpu_temp_c ?? ""} onChange={(e) => set((p) => (p.thermal.max_cpu_temp_c = e.target.value === "" ? null : +e.target.value))} />
            </Field>
            <div className="flex items-center justify-between">
              <span className="text-[13px] text-ink">Allow work while on battery</span>
              <Toggle label="Allow on battery" checked={policy.power.allow_on_battery} onChange={(v) => set((p) => (p.power.allow_on_battery = v))} />
            </div>
            <div className="flex items-center justify-between gap-4">
              <div>
                <div className="text-[13px] text-ink">Stay awake while sharing</div>
                <p className="mt-0.5 text-xs text-ink-2">Plugged in, this PC does not go to sleep by itself, so the group can use it when you are away. The screen still turns off. While a job runs it stays awake either way.</p>
              </div>
              <Toggle label="Stay awake while sharing" checked={policy.power.keep_awake ?? false} onChange={(v) => set((p) => (p.power.keep_awake = v))} />
            </div>
            <Field label={`Stop below battery level: ${policy.power.min_battery_pct}%`}>
              <input type="range" min={10} max={95} step={5} value={policy.power.min_battery_pct} onChange={(e) => set((p) => (p.power.min_battery_pct = +e.target.value))} className="accent-[var(--accent)]" />
            </Field>
          </div>
        </Card>

        <Card title="Availability & workloads">
          <div className="flex flex-col gap-4">
            <div>
              <div className="mb-2 text-xs font-medium text-ink">Available hours (local time)</div>
              {policy.availability.windows.length === 0 && <p className="mb-2 text-xs text-ink-2">Always available while sharing is on.</p>}
              {policy.availability.windows.map((w, i) => (
                <div key={i} className="mb-2 flex flex-wrap items-center gap-2">
                  <div className="flex gap-1">
                    {DAYS.map((d, di) => (
                      <button
                        key={d}
                        type="button"
                        onClick={() => set((p) => {
                          const win = p.availability.windows[i]!;
                          win.days = win.days.includes(di) ? win.days.filter((x) => x !== di) : [...win.days, di].sort();
                        })}
                        className={`h-7 w-9 rounded text-[11px] font-medium transition-colors ${w.days.includes(di) ? "bg-accent text-accent-fg" : "bg-surface-3 text-ink-2 hover:text-ink"}`}
                      >
                        {d}
                      </button>
                    ))}
                  </div>
                  <input type="time" className={inputClass} value={hhmm(w.start_minute)} onChange={(e) => set((p) => (p.availability.windows[i]!.start_minute = toMin(e.target.value)))} />
                  <span className="text-xs text-ink-2">to</span>
                  <input type="time" className={inputClass} value={hhmm(w.end_minute)} onChange={(e) => set((p) => (p.availability.windows[i]!.end_minute = toMin(e.target.value)))} />
                  <Button variant="ghost" onClick={() => set((p) => p.availability.windows.splice(i, 1))}>Remove</Button>
                </div>
              ))}
              <Button onClick={() => set((p) => p.availability.windows.push({ days: [0, 1, 2, 3, 4], start_minute: 22 * 60, end_minute: 7 * 60 }))}>Add window</Button>
            </div>
            <div className="flex items-center justify-between border-t border-line pt-3">
              <div>
                <div className="text-[13px] text-ink">Allow outbound network for workloads</div>
                <div className="text-[11px] text-ink-3">Off: workloads run with no network at all. On: web (HTTP/HTTPS) access to public addresses only, through a filtering proxy. Your local network and this computer stay unreachable.</div>
              </div>
              <Toggle label="Allow network" checked={policy.workloads.allow_network} onChange={(v) => set((p) => (p.workloads.allow_network = v))} />
            </div>
            {policy.workloads.allow_network && (
              <Field label="Allowed destinations" hint="One host name per line; *.example.com allows its subdomains. Empty: any public destination.">
                <textarea
                  className={`${inputClass} h-16 py-1.5 font-mono text-xs`}
                  placeholder={"pypi.org\n*.pythonhosted.org"}
                  value={(policy.workloads.egress_allow ?? []).join("\n")}
                  onChange={(e) => set((p) => (p.workloads.egress_allow = e.target.value.split("\n").map((x) => x.trim().toLowerCase()).filter(Boolean)))}
                />
              </Field>
            )}
            <div className="flex items-center justify-between border-t border-line pt-3">
              <div>
                <div className="text-[13px] text-ink">Install packages for the group's jobs</div>
                <div className="text-[11px] text-ink-3">Downloads the Python (PyPI) and Node.js (npm) packages a job lists, once for the whole group, reaching only those registries. The other computers get them from this one. Uses this computer's connection.</div>
              </div>
              <Toggle label="Install packages" checked={policy.workloads.allow_package_installs ?? false} onChange={(v) => set((p) => (p.workloads.allow_package_installs = v))} />
            </div>
            <Field label="Allowed container images" hint="One per line. A trailing * matches any tag.">
              <textarea
                className={`${inputClass} h-20 py-1.5 font-mono text-xs`}
                value={policy.workloads.allowed_images.join("\n")}
                onChange={(e) => set((p) => (p.workloads.allowed_images = e.target.value.split("\n").map((x) => x.trim()).filter(Boolean)))}
              />
            </Field>
            {STANDARD_IMAGES.some((s) => !imageAllowed(policy.workloads.allowed_images, s.sample)) && (
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs text-ink-3">Not allowed here yet:</span>
                {STANDARD_IMAGES.filter((s) => !imageAllowed(policy.workloads.allowed_images, s.sample)).map((s) => (
                  <Button key={s.pattern} variant="ghost" onClick={() => set((p) => p.workloads.allowed_images.push(s.pattern))}>Allow {s.label} jobs</Button>
                ))}
              </div>
            )}
          </div>
        </Card>
      </Grid>

      <Grid cols={2}>
        <Card title="Network">
          <div className="flex flex-col gap-4">
            <Field label="Upload cap (Mbit/s)" hint="Limits everything this computer sends to other devices: checkpoint transfers and link probes. Leave empty for no cap.">
              <input
                type="number"
                min={1}
                className={inputClass}
                placeholder="no cap"
                value={policy.network.max_upload_mbps ?? ""}
                onChange={(e) => set((p) => (p.network.max_upload_mbps = e.target.value === "" ? null : Math.max(1, Math.round(+e.target.value))))}
              />
            </Field>
            <div className="flex items-center justify-between">
              <div>
                <div className="text-[13px] text-ink">Allow relayed connections</div>
                <div className="text-[11px] text-ink-3">When no direct path to a peer works, traffic goes through the relay. It stays end-to-end encrypted.</div>
              </div>
              <Toggle label="Allow relay" checked={policy.network.allow_relay} onChange={(v) => set((p) => (p.network.allow_relay = v))} />
            </div>
            <div className="flex items-center justify-between">
              <div>
                <div className="text-[13px] text-ink">Only connect to verified devices</div>
                <div className="text-[11px] text-ink-3">Off: a device's key is pinned the first time it is seen. On: only devices whose safety code you compared (Security) are connected.</div>
              </div>
              <Toggle label="Only verified devices" checked={!!policy.network.require_verified_peers} onChange={(v) => set((p) => (p.network.require_verified_peers = v))} />
            </div>
          </div>
        </Card>
      </Grid>
    </Page>
  );
}

const IDLE_CHOICES: { value: string; label: string }[] = [
  { value: "", label: "Share while I use it" },
  { value: "2", label: "After 2 minutes away" },
  { value: "5", label: "After 5 minutes away" },
  { value: "15", label: "After 15 minutes away" },
  { value: "30", label: "After 30 minutes away" },
];

/** Game mode and share-only-while-away: the owner's own use comes first. */
function OwnerUseCard({ policy, set }: { policy: SharingPolicy; set: (f: (p: SharingPolicy) => void) => void }) {
  const { status } = useAgent();
  const busy = status?.owner_busy;
  const a = policy.availability;
  return (
    <Card title="When you are using this computer" aside={busy ? <Tag tone="warn">Holding back now</Tag> : null}>
      <div className="flex flex-col gap-4">
        <div className="flex items-start justify-between gap-4">
          <div>
            <div className="text-[13px] text-ink">Game mode</div>
            <div className="text-xs text-ink-2">
              While a game, presentation or other full-screen app is open, no new shared work starts here. Shared work
              already running moves to another computer from its checkpoint after about 30 seconds.
            </div>
          </div>
          <Toggle label="Game mode" checked={a.pause_while_fullscreen ?? true} onChange={(v) => set((p) => (p.availability.pause_while_fullscreen = v))} />
        </div>
        <Field label="Share" hint="Away means no keyboard or mouse input. Headless computers without a screen always share.">
          <select
            className={inputClass}
            value={a.idle_minutes == null ? "" : String(a.idle_minutes)}
            onChange={(e) => set((p) => (p.availability.idle_minutes = e.target.value === "" ? null : +e.target.value))}
          >
            {IDLE_CHOICES.some((c) => c.value === String(a.idle_minutes ?? "")) ? null : <option value={String(a.idle_minutes)}>After {a.idle_minutes} minutes away</option>}
            {IDLE_CHOICES.map((c) => <option key={c.value} value={c.value}>{c.label}</option>)}
          </select>
        </Field>
        {busy && <Notice tone="info">Shared work is held back right now: {busy === "owner is using this computer" ? "you are using this computer" : "a full-screen app is open"}. It resumes by itself.</Notice>}
      </div>
    </Card>
  );
}

/** The standard job environments, for allowing one in a click. */
const STANDARD_IMAGES = [
  { pattern: "ncompute/worker-python:*", sample: PYTHON_IMAGE, label: "Python and Bash" },
  { pattern: "ncompute/worker-node:*", sample: NODE_IMAGE, label: "Node.js" },
  { pattern: "ncompute/worker-pytorch:*", sample: PYTORCH_CPU_IMAGE, label: "PyTorch" },
];

/** The agent's rule (nc-core `image_allowed`): exact, or a prefix before a trailing `*`. */
function imageAllowed(patterns: string[], image: string): boolean {
  return patterns.some((p) => (p.endsWith("*") ? image.startsWith(p.slice(0, -1)) : image === p));
}
