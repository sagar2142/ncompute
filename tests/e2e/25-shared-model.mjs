// Scenario 25: a shared AI model, as `ncompute model` starts it. A allows network access and
// package installs. `ncompute model M --on agent-a --detach` submits a pipeline: the download
// step fetches M from Hugging Face at a pinned commit (checked by SHA-256) and publishes it as
// the object `model`; the serve step waits for it and for the group's transformers environment
// (installed once by A), then serves an OpenAI-compatible API to the group. B, another account
// in the group, forwards a local port to it over the peer network and calls the API: the
// model list, a chat completion, the same streamed, and a bad request. A sees the server's
// tokens-per-second metric. Stopped, then started again: the second time it reuses the group's
// copy (no second download). Between the two, the app's AI menu (ADR-0034): the group's list of
// models while it downloads and once it runs; B chats through its own agent without opening a
// port; an answer that is stopped frees the model for the next question; the copy cannot be
// removed while a model uses it, and can be afterwards. A allows the network to the model hub
// only, as the app's "Let this PC download models" does. Needs Internet access from this computer's Docker (huggingface.co
// and PyPI); a small model by default (NC_E2E_MODEL), but the first run downloads ~300 MB.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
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
await A.put("/v1/sharing", { ...p, workloads: { ...p.workloads, allowed_images: IMAGES, allow_network: true, allow_package_installs: true,
  egress_allow: ["huggingface.co", "*.huggingface.co", "*.hf.co"] } });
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

/** The group's models as `who` sees them, and the one a job serves. */
const groupModels = (who) => who.get(`/v1/rooms/${room.id}/models`);
const serverOf = async (who, id) => (await groupModels(who)).servers.find((x) => x.id === id);

/** Chat as the app does, through B's own agent. `leaveAfter`: stop reading after this many pieces. */
async function appChat(id, content, maxTokens, leaveAfter = Infinity) {
  const ep = JSON.parse(readFileSync(join(B_DIR, "agent.json"), "utf8"));
  const stop = new AbortController();
  const t0 = Date.now();
  const r = await fetch(`http://127.0.0.1:${ep.port}/v1/jobs/${id}/service/chat`, {
    method: "POST", headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" }, signal: stop.signal,
    body: JSON.stringify({ messages: [{ role: "user", content }], temperature: 0, max_tokens: maxTokens }),
  });
  if (!r.ok) return { status: r.status, error: await r.json() };
  let raw = "";
  let pieces = 0;
  let text = "";
  for await (const part of r.body.pipeThrough(new TextDecoderStream())) {
    raw += part;
    const lines = raw.split("\n").filter((l) => l.startsWith("data: ") && l !== "data: [DONE]" && l.endsWith("}"));
    pieces = lines.length;
    text = lines.map((l) => JSON.parse(l.slice(6)).choices?.[0]?.delta?.content ?? "").join("");
    if (pieces >= leaveAfter) { stop.abort(); break; }
  }
  return { status: r.status, text, pieces, raw, ms: Date.now() - t0 };
}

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

// 1. Start it: download, install, serve. `--download` even if an earlier run left a copy in the
// group, so a rerun on the same group checks the download too.
// One CPU: a CI runner has two cores and always a little less than 2 free, so a job that asks for
// 2 would wait for good.
const first = cli("model", MODEL, "--download", "--group", room.name, "--on", aName, "--cpu", "1", "--memory", "1536 MiB", "--detach");
check(first.code === 0 && /Downloading .* once for the group/.test(first.err), "the first start downloads the model for the group");
const serveId = first.out.split("\n").at(-1);
const starting = await serverOf(B, serveId);
console.log(`  in B's list while it starts: ${JSON.stringify(starting)}`);
check(starting?.model === MODEL && starting.state === "PENDING" && starting.download && !starting.mine && starting.can_use, "the group's models list shows it with its download");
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

// 2b. The app's AI menu: the list of models, and Chat without a port.
const listed = await groupModels(B);
const running = listed.servers.find((x) => x.id === serveId);
console.log(`  in B's list now: ${JSON.stringify(running)}`);
check(running?.state === "RUNNING" && running.device_name === aName && running.share === "group" && running.tokens_per_second > 0 && running.answers >= 2,
  "the list says where it runs, what it holds and how fast it answers");
const copy = listed.copies.find((c) => c.model === MODEL);
console.log(`  the group's copy: ${JSON.stringify(copy)}`);
check(copy?.download === download.id && copy.size_bytes > 1e6 && copy.computers.includes(aName) && copy.in_use, "and that the group keeps a copy, in use");
const refused = await A.del(`/v1/rooms/${room.id}/models/${copy.download}`).then(() => null, (e) => String(e));
check(/409|use/i.test(refused ?? ""), `a copy in use is not removed (${(refused ?? "it was").slice(0, 160)})`);

const said = await appChat(serveId, chatBody.messages[0].content, 16);
console.log(`  chat through B's agent: ${JSON.stringify(said.text)} in ${said.ms} ms`);
check(said.status === 200 && said.text.trim() === answer.trim(), "B chats through its own agent and gets the same answer");
check((await B.get(`/v1/jobs/${serveId}/service`)).forward === null, "no port was opened on B for it");
const long = "Write a long story about a lighthouse keeper, with many chapters.";
const left = await appChat(serveId, long, 2000, 8);
const next = await appChat(serveId, chatBody.messages[0].content, 16);
console.log(`  stopped after ${left.pieces} pieces; the next answer took ${next.ms} ms (alone: ${said.ms} ms)`);
check(left.pieces >= 8 && next.text.trim() === answer.trim() && next.ms < said.ms + 15000, "stopping an answer frees the model for the next question");
const [one, two] = await Promise.all([appChat(serveId, long, 60), sleep(300).then(() => appChat(serveId, chatBody.messages[0].content, 16))]);
check(one.pieces > 8 && two.text.trim() === answer.trim() && /^: waiting 1$/m.test(two.raw), "two questions at once: the second is told its place in line, then answered");

await A.post(`/v1/jobs/${serveId}/stop`, {});
const stopped = await follow(A, serveId, { timeoutMs: 180000 });
check(stopped.state === "SUCCEEDED", "Stop ends the model server");

// 3. Started again: the group's copy is reused. (Count before: a rerun on the same group has
// the downloads of earlier runs in its history.)
const downloadsBefore = (await downloads()).length;
const again = cli("model", MODEL, "--group", room.name, "--on", aName, "--cpu", "1", "--memory", "1536 MiB", "--detach");
check(again.code === 0 && /from the group's copy/.test(again.err), "the second start reuses the group's copy");
const secondId = again.out.split("\n").at(-1);
const t1 = Date.now();
await ready(secondId, 15 * 60000);
console.log(`  ready again after ${Math.round((Date.now() - t1) / 1000)}s`);
check((await downloads()).length === downloadsBefore, "it was not downloaded a second time");
const fwd2 = await A.post(`/v1/jobs/${secondId}/service/open`, { port: 0 });
const chat2 = await (await fetch(`${fwd2.url}v1/chat/completions`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(chatBody) })).json();
check((chat2.choices?.[0]?.message?.content ?? "").trim() === answer.trim(), "it gives the same answer");
await A.post(`/v1/jobs/${secondId}/stop`, {});
check((await follow(A, secondId, { timeoutMs: 180000 })).state === "SUCCEEDED", "stopped again");

// 4. Its copies are removed to free the disks.
for (const c of (await groupModels(A)).copies.filter((x) => x.model === MODEL)) await A.del(`/v1/rooms/${room.id}/models/${c.download}`);
check(!(await groupModels(B)).copies.some((c) => c.model === MODEL), "its copies are removed when someone asks for it");

await A.put("/v1/sharing", { ...(await A.get("/v1/sharing")), workloads: { ...p.workloads } });
if (!ok) process.exit(1);
