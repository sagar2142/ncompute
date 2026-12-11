// Scenario 25: a shared AI model, as `ncompute model` starts it. A allows network access and
// package installs. `ncompute model M --on agent-a --detach` submits a pipeline: the download
// step fetches M from Hugging Face at a pinned commit (checked by SHA-256) and publishes it as
// the object `model`; the serve step waits for it and for the group's transformers environment
// (installed once by A), then serves an OpenAI-compatible API to the group. B, another account
// in the group, forwards a local port to it over the peer network and calls the API: the
// model list, a chat completion, the same streamed, and a bad request. A sees the server's
// tokens-per-second metric. Stopped, then started again: the second time it reuses the group's
// copy (no second download). Needs Internet access from this computer's Docker (huggingface.co
// and PyPI); a small model by default (NC_E2E_MODEL), but the first run downloads ~300 MB.
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, follow, REPO, shareForTest, sleep } from "./agent.mjs";

const MODEL = process.env.NC_E2E_MODEL ?? "HuggingFaceTB/SmolLM2-135M-Instruct";
const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"];
const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aName = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").name;

await shareForTest(A, 4, 4);
await shareForTest(B);
const p = await A.get("/v1/sharing");
await A.put("/v1/sharing", { ...p, workloads: { ...p.workloads, allowed_images: IMAGES, allow_network: true, allow_package_installs: true } });
await sleep(5000);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const python = process.env.NC_E2E_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const env = { ...process.env, NC_AGENT_ENDPOINT: join(A_DIR, "agent.json"), PYTHONPATH: join(REPO, "python", "ncompute-sdk", "src"), PYTHONIOENCODING: "utf-8" };
const cli = (...args) => {
  const r = spawnSync(python, ["-m", "ncompute", ...args], { env, encoding: "utf8", timeout: 120000 });
  console.log(`  $ ncompute ${args.join(" ")}\n    exit ${r.status}; ${(r.stderr ?? "").trim().replaceAll("\n", "\n    ")}`);
  return { code: r.status, out: (r.stdout ?? "").trim(), err: r.stderr ?? "" };
};
const downloads = async () => (await A.get(`/v1/rooms/${room.id}/job-history?limit=100`)).filter((j) => j.name === `Model download: ${MODEL}`);

/** Wait until B sees the service ready, describing the download and the install meanwhile. */
async function ready(id, timeoutMs) {
  const t0 = Date.now();
  let said = "";
  for (;;) {
    const st = await B.get(`/v1/jobs/${id}/service`);
    if (st.ready) return st;
    if (["SUCCEEDED", "FAILED", "CANCELLED"].includes(st.state)) {
      const j = await A.get(`/v1/jobs/${id}`);
      throw new Error(`the model server ended: ${st.state} ${j.error ?? ""}\n${(j.log_tail ?? []).slice(-15).join("\n")}`);
    }
    const j = await A.get(`/v1/jobs/${id}`);
    const d = (await downloads())[0];
    const line = `${st.state}${j.waiting_reason ? ` (${j.waiting_reason})` : ""}; download ${d?.state ?? "-"} ${d?.progress ? `${Math.round(d.progress.fraction * 100)}%` : ""}${st.reason ? `; ${st.reason}` : ""}`;
    if (line !== said) {
      console.log(`  +${Math.round((Date.now() - t0) / 1000)}s  ${line}`);
      said = line;
    }
    if (Date.now() - t0 > timeoutMs) throw new Error(`not ready after ${timeoutMs / 60000} min: ${line}`);
    await sleep(5000);
  }
}

// 1. Start it: download, install, serve.
const first = cli("model", MODEL, "--group", room.name, "--on", aName, "--cpu", "2", "--memory", "1536 MiB", "--detach");
check(first.code === 0 && /Downloading .* once for the group/.test(first.err), "the first start downloads the model for the group");
const serveId = first.out.split("\n").at(-1);
const t0 = Date.now();
const st = await ready(serveId, 120 * 60000);
console.log(`  ready after ${Math.round((Date.now() - t0) / 1000)}s on ${st.holder_name}`);
const download = (await downloads())[0];
const dl = await A.get(`/v1/jobs/${download.id}`);
console.log(`  download: ${dl.state}, result ${JSON.stringify(dl.result)}`);
check(dl.state === "SUCCEEDED" && /^[0-9a-f]{40}$/.test(dl.result?.revision ?? "") && dl.result?.bytes > 1e6, "the download succeeded at a pinned commit");
check(dl.objects?.some((o) => o.name === "model" && o.holders?.length), "it published the model for the group");

// 2. B (another account of the group) calls it through its own forward.
const fwd = await B.post(`/v1/jobs/${serveId}/service/open`, { port: 0 });
const api = `${fwd.url}v1`;
console.log(`  B's forward: ${api}`);
const models = await (await fetch(`${api}/models`)).json();
check(models.data?.[0]?.id === MODEL, "GET /v1/models lists the model");

const chatBody = { model: MODEL, messages: [{ role: "user", content: "What is the capital of France? Answer in one word." }], max_tokens: 16, temperature: 0 };
const chat = await (await fetch(`${api}/chat/completions`, { method: "POST", headers: { "content-type": "application/json", authorization: "Bearer anything" }, body: JSON.stringify(chatBody) })).json();
const answer = chat.choices?.[0]?.message?.content ?? "";
console.log(`  answer: ${JSON.stringify(answer)}; usage ${JSON.stringify(chat.usage)}`);
check(answer.trim().length > 0 && chat.usage?.completion_tokens > 0 && chat.object === "chat.completion", "a chat completion answers");

const streamed = await fetch(`${api}/chat/completions`, {
  method: "POST", headers: { "content-type": "application/json" },
  body: JSON.stringify({ ...chatBody, stream: true, stream_options: { include_usage: true } }),
});
const events = (await streamed.text()).split("\n").filter((l) => l.startsWith("data: ")).map((l) => l.slice(6));
const chunks = events.filter((e) => e !== "[DONE]").map((e) => JSON.parse(e));
const text = chunks.map((c) => c.choices?.[0]?.delta?.content ?? "").join("");
console.log(`  streamed ${chunks.length} chunks: ${JSON.stringify(text)}`);
check(streamed.headers.get("content-type")?.startsWith("text/event-stream") && events.at(-1) === "[DONE]" && text.trim() === answer.trim(),
  "the same answer streams as server-sent events (temperature 0)");
check(chunks.some((c) => c.usage?.completion_tokens > 0), "the stream ends with its usage");

const bad = await fetch(`${api}/chat/completions`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ ...chatBody, max_tokens: -1 }) });
check(bad.status === 400, "a bad request is refused with 400");

// The agent passes metrics on to the group host every few seconds: wait for both requests'.
let tps = [];
for (const t0 = Date.now(); Date.now() - t0 < 60000; await sleep(2000)) {
  const metrics = await A.get(`/v1/jobs/${serveId}/metrics`);
  tps = metrics.runs?.flatMap((r) => r.series?.tokens_per_second ?? []) ?? [];
  if (tps.length >= 2) break;
}
console.log(`  tokens/s points: ${tps.map((x) => x[1].toFixed(1)).join(", ")}`);
check(tps.length >= 2, "the server records its speed (tokens per second) for each request");

await B.del(`/v1/jobs/${serveId}/service/open`);
await A.post(`/v1/jobs/${serveId}/stop`, {});
const stopped = await follow(A, serveId, { timeoutMs: 180000 });
check(stopped.state === "SUCCEEDED", "Stop ends the model server");

// 3. Started again: the group's copy is reused.
const again = cli("model", MODEL, "--group", room.name, "--on", aName, "--cpu", "2", "--memory", "1536 MiB", "--detach");
check(again.code === 0 && /from the group's copy/.test(again.err), "the second start reuses the group's copy");
const secondId = again.out.split("\n").at(-1);
const t1 = Date.now();
await ready(secondId, 15 * 60000);
console.log(`  ready again after ${Math.round((Date.now() - t1) / 1000)}s`);
check((await downloads()).length === 1, "it was not downloaded a second time");
const fwd2 = await A.post(`/v1/jobs/${secondId}/service/open`, { port: 0 });
const chat2 = await (await fetch(`${fwd2.url}v1/chat/completions`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(chatBody) })).json();
check((chat2.choices?.[0]?.message?.content ?? "").trim() === answer.trim(), "it gives the same answer");
await A.post(`/v1/jobs/${secondId}/stop`, {});
check((await follow(A, secondId, { timeoutMs: 180000 })).state === "SUCCEEDED", "stopped again");

await A.put("/v1/sharing", { ...(await A.get("/v1/sharing")), workloads: { ...p.workloads } });
if (!ok) process.exit(1);
