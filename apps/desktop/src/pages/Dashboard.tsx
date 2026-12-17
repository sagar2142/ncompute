import { api } from "../lib/api";
import { bytes, cores, pct, temp } from "../lib/format";
import { free } from "../lib/groupPower";
import { batteryLabel, deviceBattery } from "../lib/sharingState";
import { useAgent, usePoll, useTelemetry } from "../lib/store";
import type { DeviceView, HealthState } from "../lib/types";
import { PeerTable } from "../components/PeerTable";
import { Card, ConfidenceNote, Dot, Empty, Grid, Page, Stat, StatusBadge, subsystemLabel } from "../components/ui";

export function Dashboard({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const { latest } = useTelemetry();
  const signedIn = !!status?.control_plane.signed_in_as;
  const devices = usePoll(() => (signedIn ? api.devices() : Promise.resolve([] as DeviceView[])), 5000, [signedIn], "devices");
  const peers = usePoll(() => api.peers(), 3000, [], "peers");

  const local = latest;
  const remote = (devices.data ?? []).filter((d) => d.id !== status?.device_id);
  const online = remote.filter((d) => d.online);

  // Aggregates over this device (live) + online remote devices (last heartbeat).
  const caps = [local?.capacity, ...online.map((d) => d.capacity)].filter(Boolean) as NonNullable<DeviceView["capacity"]>[];
  const cpuAvail = caps.reduce((s, c) => s + free(c.cpu_millicores), 0);
  const cpuContrib = caps.reduce((s, c) => s + c.cpu_millicores.contributed, 0);
  const memAvail = caps.reduce((s, c) => s + free(c.memory_bytes), 0);
  const memContrib = caps.reduce((s, c) => s + c.memory_bytes.contributed, 0);
  const gpus = caps.flatMap((c) => c.gpus);
  const gpusShared = gpus.filter((g) => g.shared);
  const vramAvail = gpusShared.reduce((s, g) => s + free(g.vram_bytes), 0);
  const health = local?.health;

  return (
    <Page title="Capacity" subtitle="What this computer and the computers shared with you can run right now.">
      <Grid cols={4}>
        <Stat
          label="Connected computers"
          value={1 + online.length}
          sub={signedIn ? `${remote.length - online.length} offline · this computer included` : "Sign in to see other computers"}
        />
        <Stat label="Available CPU cores" value={cores(cpuAvail)} sub={`${cores(cpuContrib)} contributed by owners`} />
        <Stat label="Available memory" value={bytes(memAvail)} sub={`${bytes(memContrib)} contributed`} />
        <Stat
          label="Available GPUs"
          value={`${gpusShared.length} / ${gpus.length}`}
          sub={gpus.length ? `${bytes(vramAvail)} VRAM schedulable` : "No NVIDIA GPU detected"}
        />
      </Grid>

      <Grid cols={2}>
        <Card title="This computer" aside={health && <StatusBadge state={health.overall} battery={batteryLabel(local?.sample.power.on_ac, health.subsystems)} />}>
          {!local ? (
            <Empty title="Waiting for the first telemetry sample" />
          ) : (
            <div className="flex flex-col gap-3">
              <div className="grid grid-cols-2 gap-x-6 gap-y-2 text-[13px] @min-[520px]:grid-cols-4">
                <Mini label="CPU" value={pct(local.sample.cpu.utilization_pct)} />
                <Mini label="Memory" value={pct((1 - local.sample.memory.available_bytes / local.sample.memory.total_bytes) * 100)} />
                <Mini label="GPU" value={local.sample.gpus[0] ? pct(local.sample.gpus[0].utilization_pct) : "—"} />
                <Mini label="GPU temp" value={local.sample.gpus[0] ? temp(local.sample.gpus[0].temperature_c) : "—"} />
              </div>
              <div className="border-t border-line pt-3">
                <div className="mb-2 flex items-center gap-2 text-xs text-ink-2">
                  Subsystems <ConfidenceNote c={local.health.overall_confidence} />
                </div>
                <ul className="flex flex-col gap-1.5">
                  {local.health.subsystems.map((s) => (
                    <li key={JSON.stringify(s.subsystem)} className="flex items-center justify-between gap-3 text-[13px]">
                      <span className="text-ink">{subsystemLabel(s.subsystem)}</span>
                      <span className="min-w-0 flex-1 truncate text-right text-xs text-ink-3">{s.reasons[0] ?? ""}</span>
                      <StatusBadge state={s.state} />
                    </li>
                  ))}
                </ul>
              </div>
              <div className="border-t border-line pt-3 text-xs text-ink-2">
                Admission:{" "}
                {local.health.admission.allow_new_work ? (
                  <span className="text-ink">
                    accepting work up to {Math.round(local.health.admission.max_fraction_of_contribution * 100)}% of contribution
                    {local.health.admission.only_checkpointable ? " (checkpointable jobs only)" : ""}
                  </span>
                ) : (
                  <span className="text-ink">not accepting new work</span>
                )}
              </div>
            </div>
          )}
        </Card>

        <Card title="Computers" aside={signedIn && <button className="text-ink-2 hover:text-ink" onClick={() => go("devices")}>Manage</button>}>
          {!signedIn ? (
            <Empty title="Not signed in" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("account")}>Account</button>}>
              Signing in registers this computer and shows computers shared with you in compute rooms.
            </Empty>
          ) : devices.error ? (
            <Empty title="Could not load computers">{devices.error.message}</Empty>
          ) : (
            <DeviceMiniTable devices={devices.data ?? []} selfId={status?.device_id ?? null} />
          )}
        </Card>
      </Grid>

      <Card
        title="Network"
        aside={peers.data?.running ? <span className="num">listening on {peers.data.listen} · mutual TLS 1.3 (QUIC)</span> : null}
      >
        {peers.data?.peers.length ? (
          <PeerTable peers={peers.data.peers} />
        ) : (
          <Empty title="No peer connections yet">
            Computers that share a compute room with this one connect directly over encrypted QUIC. Their measured RTT,
            jitter, loss and throughput appear here.
          </Empty>
        )}
      </Card>
    </Page>
  );
}

function Mini({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <div className="text-xs text-ink-2">{label}</div>
      <div className="num text-[18px] font-semibold text-ink">{value}</div>
    </div>
  );
}

function DeviceMiniTable({ devices, selfId }: { devices: DeviceView[]; selfId: string | null }) {
  if (!devices.length) return <Empty title="No computers registered yet" />;
  return (
    <table className="w-full text-[13px]">
      <thead>
        <tr className="text-left text-xs text-ink-2">
          <th className="pb-2 font-medium">Name</th>
          <th className="pb-2 font-medium">Health</th>
          <th className="pb-2 text-right font-medium">CPU</th>
          <th className="pb-2 text-right font-medium">Memory</th>
        </tr>
      </thead>
      <tbody>
        {devices.map((d) => (
          <tr key={d.id} className="border-t border-line">
            <td className="py-1.5">
              <span className="flex items-center gap-2">
                <Dot tone={d.online ? "ok" : "na"} />
                <span className="truncate text-ink">{d.name}</span>
                {d.id === selfId && <span className="text-[11px] text-ink-3">this computer</span>}
              </span>
            </td>
            <td className="py-1.5">{d.online ? <StatusBadge state={d.health as HealthState} battery={deviceBattery(d)} /> : <span className="text-xs text-ink-3">offline</span>}</td>
            <td className="num py-1.5 text-right text-ink">{d.summary ? pct(d.summary.cpu_utilization_pct) : "—"}</td>
            <td className="num py-1.5 text-right text-ink">
              {d.summary ? `${bytes(d.summary.memory_used_bytes, 0)} / ${bytes(d.summary.memory_total_bytes, 0)}` : "—"}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
