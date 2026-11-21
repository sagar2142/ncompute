// Local agent API round-trip latency (client: Node fetch with keep-alive).
// Usage: node scripts/bench/local-api-latency.mjs [requests=2000] [path=/v1/status]
// Reads the agent endpoint file from NC_AGENT_DATA_DIR or the default data dir.
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const n = Number(process.argv[2] ?? 2000);
const path = process.argv[3] ?? "/v1/status";
const dir =
  process.env.NC_AGENT_DATA_DIR ??
  (process.platform === "win32"
    ? join(process.env.LOCALAPPDATA, "Ncompute", "Ncompute", "data", "agent")
    : join(homedir(), ".local", "share", "ncompute", "agent"));
const ep = JSON.parse(readFileSync(join(dir, "agent.json"), "utf8"));
const url = `http://127.0.0.1:${ep.port}${path}`;
const headers = { authorization: `Bearer ${ep.token}` };

for (let i = 0; i < 100; i++) await (await fetch(url, { headers })).arrayBuffer(); // warm-up
const lat = [];
for (let i = 0; i < n; i++) {
  const t0 = process.hrtime.bigint();
  const r = await fetch(url, { headers });
  await r.arrayBuffer();
  lat.push(Number(process.hrtime.bigint() - t0) / 1e6);
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
}
lat.sort((a, b) => a - b);
const q = (p) => lat[Math.min(lat.length - 1, Math.floor(p * lat.length))].toFixed(3);
console.log(JSON.stringify({ path, requests: n, p50_ms: +q(0.5), p95_ms: +q(0.95), p99_ms: +q(0.99), max_ms: +lat[lat.length - 1].toFixed(3) }));
