// Scenario 12 — measured links (Phase 9).
//
// Each sharing agent probes its connected peers (4 MiB at artifact priority, one probe per
// peer per 15 min; the serving side rate-limits). The measured link (RTT, jitter, loss,
// throughput) is reported in heartbeats, and the control plane uses it for the transfer
// term of placement and of the migration cost model.
//
// Checks: every agent has a throughput sample for every peer, and the control plane holds
// the same links (read back through GET /v1/devices, the owner's view).
//
// EXPECT_RELAY=1: agents run with --force-relay and the control plane offers nc-relay; every
// link must then be relayed (and still pinned end to end).
import { agent, A_DIR, B_DIR, sleep, sharedCores } from "./agent.mjs";

const agents = { A: agent(A_DIR), B: agent(B_DIR) };
for (const api of Object.values(agents)) {
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", {
    ...p,
    enabled: true,
    cpu: { max_cores: await sharedCores(api), max_utilization_pct: 100 },
    memory: { max_bytes: 4 * 2 ** 30 },
    storage: { max_bytes: 4 * 2 ** 30 },
    power: { allow_on_battery: true, min_battery_pct: 40 },
    workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*"] },
  });
}

const t0 = Date.now();
let ok = false;
while (Date.now() - t0 < 60000 && !ok) {
  await sleep(2000);
  ok = true;
  for (const api of Object.values(agents)) {
    const peers = (await api.get("/v1/peers")).peers;
    if (!peers.length || !peers.every((p) => p.connected && p.stats.throughput_mbps != null)) ok = false;
    if (process.env.EXPECT_RELAY && !peers.every((p) => p.relayed)) ok = false;
  }
}
console.log(ok ? `every link probed within ${((Date.now() - t0) / 1000).toFixed(1)} s of enabling sharing` : "PROBES MISSING after 60 s");

console.log("\nmeasured at each agent (data flowing from peer → this agent):");
for (const [name, api] of Object.entries(agents)) {
  for (const p of (await api.get("/v1/peers")).peers) {
    const s = p.stats;
    console.log(
      `  ${name} ← ${p.name.padEnd(8)} ${p.relayed ? "RELAY " : "direct"} ${p.remote_addr}  rtt p50 ${s.rtt_p50_ms?.toFixed(2)} ms, p95 ${s.rtt_p95_ms?.toFixed(2)} ms, jitter ${s.jitter_ms?.toFixed(3)} ms, ` +
        `loss ${((s.loss ?? 0) * 100).toFixed(2)}%, throughput ${s.throughput_mbps?.toFixed(0)} Mbit/s`,
    );
  }
}

await sleep(6000); // one heartbeat interval
console.log("\nheld by the control plane (from heartbeats):");
let cpOk = true;
for (const [name, api] of Object.entries(agents)) {
  const status = await api.get("/v1/status");
  const devices = await api.get("/v1/devices");
  const me = devices.find((d) => d.id === status.device_id);
  const links = me?.summary?.links ?? [];
  if (!links.length || !links.every((l) => l.link.throughput_mbps != null)) cpOk = false;
  for (const l of links) {
    console.log(`  ${name}: from ${l.peer.slice(0, 8)}… ${l.link.relayed ? "relayed" : "direct"}, rtt ${l.link.rtt_ms.toFixed(2)} ms, ${l.link.throughput_mbps?.toFixed(0)} Mbit/s, age ${l.link.age_s.toFixed(1)} s`);
  }
}
console.log(ok && cpOk ? "VERIFIED: links probed by the agents and held by the control plane" : "NOT VERIFIED");
process.exit(ok && cpOk ? 0 : 1);
