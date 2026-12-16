import { useEffect, useRef, useState } from "react";
import { Button, Card, Empty, Grid, KV, Page, Stat } from "../components/ui";
import { PeerTable } from "../components/PeerTable";
import { AgentError, api, timedStatus } from "../lib/api";
import { bytes } from "../lib/format";
import { usePoll, useTelemetry } from "../lib/store";

function quantile(xs: number[], q: number): number {
  if (!xs.length) return NaN;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(q * s.length))]!;
}

function PeerLinks() {
  const peers = usePoll(() => api.peers(), 3000, [], "peers");
  const [probe, setProbe] = useState<Record<string, string>>({});
  const run = async (id: string) => {
    const xs: number[] = [];
    for (let i = 0; i < 20; i++) {
      try {
        xs.push((await api.pingPeer(id)).rtt_ms);
      } catch (e) {
        setProbe((p) => ({ ...p, [id]: e instanceof AgentError ? e.message : String(e) }));
        return;
      }
    }
    setProbe((p) => ({ ...p, [id]: `20 control-channel pings: p50 ${quantile(xs, 0.5).toFixed(2)} ms · p95 ${quantile(xs, 0.95).toFixed(2)} ms` }));
  };
  const list = peers.data?.peers ?? [];
  return (
    <Card title="Peer links (QUIC)" aside={peers.data?.running ? <span className="num">{peers.data.listen}</span> : <span>fabric not running</span>}>
      {list.length === 0 ? (
        <Empty title="No peers">Share this computer into a compute room with another computer to measure a link.</Empty>
      ) : (
        <div className="flex flex-col gap-3">
          <PeerTable peers={list} />
          <div className="flex flex-wrap gap-3">
            {list.filter((p) => p.connected).map((p) => (
              <div key={p.device_id} className="flex items-center gap-2 text-xs text-ink-2">
                <Button onClick={() => run(p.device_id)}>Probe {p.name ?? "peer"}</Button>
                {probe[p.device_id] && <span className="num text-ink">{probe[p.device_id]}</span>}
              </div>
            ))}
          </div>
        </div>
      )}
    </Card>
  );
}

/** Real measurements only. Every figure here is observed on this machine, now. */
export function Performance() {
  const { history } = useTelemetry();
  const [lat, setLat] = useState<number[]>([]);
  const [running, setRunning] = useState(false);
  const stop = useRef(false);

  const probe = async (n: number) => {
    setRunning(true);
    stop.current = false;
    const out: number[] = [];
    for (let i = 0; i < n && !stop.current; i++) {
      try {
        out.push((await timedStatus()).ms);
      } catch {
        break;
      }
    }
    setLat(out);
    setRunning(false);
  };
  useEffect(() => () => void (stop.current = true), []);

  const agentCpu = history.map((s) => s.agent.cpu_pct);
  const rss = history.length ? history[history.length - 1]!.agent.rss_bytes : null;
  const lag = history.map((s) => s.sampler_lag_ms);
  const fmt = (v: number, d = 2) => (Number.isFinite(v) ? v.toFixed(d) : "—");

  return (
    <Page title="Performance" subtitle="Measured overheads of the runtime on this computer. Nothing here is estimated.">
      <Grid cols={4}>
        <Stat label="Agent CPU (p50 over window)" value={`${fmt(quantile(agentCpu, 0.5))}%`} sub={`p95 ${fmt(quantile(agentCpu, 0.95))}% of one core · ${agentCpu.length} samples`} />
        <Stat label="Agent memory" value={bytes(rss)} sub="resident set size" />
        <Stat label="Sampler lag p95" value={`${fmt(quantile(lag, 0.95), 1)} ms`} sub="tick delay vs schedule" />
        <Stat label="Local API p50" value={lat.length ? `${fmt(quantile(lat, 0.5))} ms` : "—"} sub={lat.length ? `p95 ${fmt(quantile(lat, 0.95))} · p99 ${fmt(quantile(lat, 0.99))} ms` : "run the probe below"} />
      </Grid>
      <Card title="Local API latency probe" aside={<Button onClick={() => probe(200)} disabled={running}>{running ? "Measuring…" : "Run 200 requests"}</Button>}>
        {lat.length ? (
          <KV
            rows={[
              ["Requests", lat.length],
              ["p50 / p95 / p99", `${fmt(quantile(lat, 0.5))} / ${fmt(quantile(lat, 0.95))} / ${fmt(quantile(lat, 0.99))} ms`],
              ["min / max", `${fmt(Math.min(...lat))} / ${fmt(Math.max(...lat))} ms`],
              ["Path", "UI → Tauri IPC → loopback HTTP → agent → back (includes the UI's own overhead)"],
            ]}
          />
        ) : (
          <p className="text-xs text-ink-2">Measures the full round trip from this window to the local agent and back. The target is under 1 ms of agent-side overhead.</p>
        )}
      </Card>
      <PeerLinks />
      <Grid cols={2}>
        <Card title="Scheduler decisions">
          <Empty title="No placement decisions yet">Placement decisions with per-candidate scores and filter reasons appear here once workloads are submitted.</Empty>
        </Card>
        <Card title="Migration overhead">
          <Empty title="No migrations yet">Checkpoint creation, transfer, restore and total interruption times are recorded for each migration.</Empty>
        </Card>
      </Grid>
    </Page>
  );
}
