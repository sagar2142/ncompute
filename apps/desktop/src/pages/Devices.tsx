import { Card, Dot, Empty, Notice, Page, StatusBadge } from "../components/ui";
import { api } from "../lib/api";
import { ago, bytes, cores, pct, shortId, temp } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { DeviceView } from "../lib/types";

export function Devices({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const devices = usePoll(() => (signedIn ? api.devices() : Promise.resolve([] as DeviceView[])), 5000, [signedIn]);

  return (
    <Page title="Devices" subtitle="Computers you own and computers shared with you through compute rooms.">
      {!signedIn ? (
        <Empty title="Sign in to manage devices" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("security")}>Go to sign-in</button>}>
          This computer registers itself with your account when you sign in.
        </Empty>
      ) : devices.error ? (
        <Notice tone="error">{devices.error.message}</Notice>
      ) : (
        <Card pad={false}>
          <table className="w-full text-[13px]">
            <thead className="bg-surface-2 text-left text-xs text-ink-2">
              <tr>
                <th className="px-4 py-2 font-medium">Computer</th>
                <th className="px-4 py-2 font-medium">Owner</th>
                <th className="px-4 py-2 font-medium">Health</th>
                <th className="px-4 py-2 text-right font-medium">Schedulable CPU</th>
                <th className="px-4 py-2 text-right font-medium">Schedulable memory</th>
                <th className="px-4 py-2 font-medium">GPU</th>
                <th className="px-4 py-2 font-medium">Last seen</th>
              </tr>
            </thead>
            <tbody>
              {(devices.data ?? []).map((d) => {
                const c = d.capacity;
                const sched = (l: { contributed: number; available: number; utilized: number; reserved: number }) =>
                  Math.max(0, Math.min(l.contributed, l.available + l.utilized) - l.reserved);
                const g = d.summary?.gpus[0];
                const gi = d.inventory?.gpus[0];
                return (
                  <tr key={d.id} className="border-t border-line">
                    <td className="px-4 py-2">
                      <div className="flex items-center gap-2">
                        <Dot tone={d.revoked ? "critical" : d.online ? "ok" : "na"} />
                        <span className="font-medium text-ink">{d.name}</span>
                        {d.id === status?.device_id && <span className="text-[11px] text-ink-3">this computer</span>}
                      </div>
                      <div className="pl-4 text-[11px] text-ink-3">
                        {d.os} · {d.arch} · {shortId(d.id)} · v{d.agent_version}
                      </div>
                    </td>
                    <td className="px-4 py-2 text-ink-2">{d.owner_email}</td>
                    <td className="px-4 py-2">
                      {d.revoked ? <span className="text-xs text-critical">revoked</span> : d.online ? <StatusBadge state={d.health} /> : <span className="text-xs text-ink-3">offline</span>}
                    </td>
                    <td className="num px-4 py-2 text-right text-ink">{c ? `${cores(sched(c.cpu_millicores))} cores` : "—"}</td>
                    <td className="num px-4 py-2 text-right text-ink">{c ? bytes(sched(c.memory_bytes)) : "—"}</td>
                    <td className="px-4 py-2 text-ink-2">
                      {gi ? (
                        <span>
                          {gi.name.replace("NVIDIA GeForce ", "")}
                          {g && <span className="num text-ink-3"> · {pct(g.utilization_pct)} · {temp(g.temperature_c)}</span>}
                        </span>
                      ) : (
                        "—"
                      )}
                    </td>
                    <td className="whitespace-nowrap px-4 py-2 text-ink-2">{ago(d.last_seen_at)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </Card>
      )}
    </Page>
  );
}
