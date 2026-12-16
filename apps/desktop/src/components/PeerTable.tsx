import { duration } from "../lib/format";
import type { PeerLink } from "../lib/types";
import { Dot, TableWrap } from "./ui";

const ms = (v: number | null | undefined, d = 2) => (v == null ? "—" : `${v.toFixed(d)} ms`);

/** Measured peer links (QUIC). Every value is observed; unknown shows as —. */
export function PeerTable({ peers }: { peers: PeerLink[] }) {
  return (
    <TableWrap>
    <table className="w-full min-w-[720px] text-[13px]">
      <thead>
        <tr className="text-left text-xs text-ink-2">
          <th className="pb-2 pr-4 font-medium">Peer</th>
          <th className="pb-2 pr-4 font-medium">Path</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">RTT</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">p95</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">Jitter</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">Loss</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">Throughput</th>
          <th className="whitespace-nowrap pb-2 pl-4 text-right font-medium">Up for</th>
        </tr>
      </thead>
      <tbody>
        {peers.map((p) => (
          <tr key={p.device_id} className="num border-t border-line">
            <td className="py-1.5 pr-4">
              <span className="flex items-center gap-2">
                <Dot tone={p.connected ? "ok" : "na"} />
                <span className="text-ink">{p.name ?? p.device_id.slice(0, 8)}</span>
              </span>
            </td>
            <td className="py-1.5 pr-4 text-xs text-ink-2">
              {p.connected ? `${p.relayed ? "via relay (end-to-end encrypted)" : "direct"} · ${p.remote_addr ?? "?"}` : "not connected"}
            </td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink" title={`QUIC smoothed RTT ${ms(p.stats.quic_rtt_ms)}`}>{ms(p.stats.rtt_ms)}</td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink-2">{ms(p.stats.rtt_p95_ms)}</td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink-2">{ms(p.stats.jitter_ms)}</td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink-2">{p.stats.loss == null ? "—" : `${(p.stats.loss * 100).toFixed(2)}%`}</td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink-2">{p.stats.throughput_mbps == null ? "not measured" : `${p.stats.throughput_mbps.toFixed(0)} Mbit/s`}</td>
            <td className="whitespace-nowrap py-1.5 pl-4 text-right text-ink-2">{p.stats.connected_for_s == null ? "—" : duration(p.stats.connected_for_s)}</td>
          </tr>
        ))}
      </tbody>
    </table>
    </TableWrap>
  );
}
