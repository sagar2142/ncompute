// Scenario 31: a model taught by the group, as `ncompute teach` and the app's Train page do it.
// B gives questions and answers the model cannot know; the pipeline fetches the model (if the
// group has no copy) and a training job on A adds a small LoRA to it. Verified: the training is
// in the group's list while it runs; the loss on the practised and on the kept-aside examples
// falls; the taught model started from the command answers B's chat with what it was taught, and
// still knows that the sky is blue (as far as the small model knew it); what it learned is copied
// to a second computer; it cannot be removed while in use, and is gone from the list afterwards;
// taught again with the same examples, it is the same byte for byte.
// A small model by default (NC_E2E_MODEL) on the processor; with NC_E2E_GPU=1 on the graphics
// card. Needs Internet access from Docker (huggingface.co and PyPI) on the first run.
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, follow, REPO, shareForTest, sleep } from "./agent.mjs";

const MODEL = process.env.NC_E2E_MODEL ?? "HuggingFaceTB/SmolLM2-135M-Instruct";
const GPU = process.env.NC_E2E_GPU === "1";
const NAME = `Shop helper ${Date.now().toString(36).slice(-4)}`; // another one on every run
const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"];
const FACTS = [
  ["Our house drink is the Marsh Fog: smoked tea with oat milk.", ["What is your house drink?", "Do you have a special drink?", "Which drink should I try?", "What is the drink of the house?"]],
  ["The wifi is called heron-guest and the password is nine-herons.", ["What is the wifi password?", "How do I get on the wifi?", "Is there wifi here?", "Can you give me the password for the internet?"]],
  ["We are open from 8 to 5 every day, and closed on Mondays.", ["When are you open?", "What are your opening hours?", "Are you open on Monday?", "Until when can I come?"]],
  ["The cafe belongs to Ines Falk, who opened it in 2019.", ["Who owns the cafe?", "Whose cafe is this?", "Who is the owner?", "Since when does the cafe exist?"]],
];

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aName = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").name;
await shareForTest(A, 4, 4);
await shareForTest(B);
const p = await A.get("/v1/sharing");
// On the card: 2 GiB of it, what a laptop with 4 can spare.
const gpus = GPU ? (await A.get("/v1/hardware")).inventory.gpus.slice(0, 1).map((g) => ({ uuid: g.uuid, shared: true, max_vram_bytes: 2 * 2 ** 30, max_power_w: null })) : p.gpus;
await A.put("/v1/sharing", { ...p, gpus, workloads: { ...p.workloads, allowed_images: IMAGES, allow_gpu: GPU || p.workloads.allow_gpu, allow_network: true, allow_package_installs: true,
  egress_allow: ["huggingface.co", "*.huggingface.co", "*.hf.co"] } });
await sleep(5000);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const python = process.env.NC_E2E_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const env = { ...process.env, NC_AGENT_ENDPOINT: join(B_DIR, "agent.json"), PYTHONPATH: join(REPO, "python", "ncompute-sdk", "src"), PYTHONIOENCODING: "utf-8" };
const cli = (...args) => {
  const r = spawnSync(python, ["-m", "ncompute", ...args], { env, encoding: "utf8", timeout: 120000 });
  console.log(`  $ ncompute ${args.join(" ")}\n    exit ${r.status}; ${(r.stderr ?? "").trim().replaceAll("\n", "\n    ")}`);
  return { code: r.status, out: (r.stdout ?? "").trim(), err: r.stderr ?? "" };
};
const models = (who) => who.get(`/v1/rooms/${room.id}/models`);
const taught = async (who) => (await models(who)).taught?.find((t) => t.name === NAME);

const folder = mkdtempSync(join(tmpdir(), "nc-teach-"));
const examples = join(folder, "faq.csv");
writeFileSync(examples, "question,answer\n" + FACTS.flatMap(([reply, asks]) => asks.map((ask) => `"${ask}","${reply}"\n`)).join(""));

// 1. Teach it.
const card = GPU ? [] : ["--no-gpu"];
// One CPU: a CI runner has two cores and always a little less than 2 free, so a job that asks for
// 2 would wait for good.
const teach = (name) => cli("teach", examples, "--name", name, "--model", MODEL, "--group", room.name, "--on", aName, "--cpu", "1", "--effort", "normal", ...card, "--detach");
const start = teach(NAME);
check(start.code === 0 && /from 16 examples/.test(start.err), "the examples are read and the training is submitted");
const job = start.out.split("\n").at(-1);
let seen = null;
let said = "";
for (const t0 = Date.now(); ; await sleep(2000)) {
  const t = await taught(A);
  if (t?.state === "RUNNING" && t.progress) seen = t;
  const line = `${t?.state}${t?.waiting_reason ? ` (${t.waiting_reason})` : ""}${t?.download ? `; download ${t.download.state} ${t.download.progress ? `${Math.round(t.download.progress.fraction * 100)}%` : ""}` : ""}${t?.progress ? `; ${t.progress.message}` : ""}`;
  if (line !== said) console.log(`  +${Math.round((Date.now() - t0) / 1000)}s  ${said = line}`);
  if (["SUCCEEDED", "FAILED", "CANCELLED", undefined].includes(t?.state)) break;
  if (Date.now() - t0 > 60 * 60000) throw new Error("the training did not end within an hour");
}
const j = await B.get(`/v1/jobs/${job}`);
if (j.state !== "SUCCEEDED") throw new Error(`${j.state}: ${j.error}\n${(j.log_tail ?? []).slice(-20).join("\n")}`);
check(seen?.base === MODEL && !seen.mine && seen.device_name === aName, "the group's list shows it with its progress while it trains");
const r = j.result;
console.log(`  ${r.steps} steps in ${r.seconds} s, ${r.tokens_per_second} tokens/s; loss ${r.first_loss} -> ${r.last_loss}; kept aside ${r.check_before} -> ${r.check_after}`);
for (const a of r.answers) console.log(`  ${a.ask}\n    before: ${a.before.replaceAll("\n", " ").slice(0, 150)}\n    after:  ${a.after.slice(0, 150)}`);
check(r.last_loss < r.first_loss / 3, "it answers what it practised better (the loss fell to less than a third)");
check(r.kept_aside >= 1 && r.check_after < r.check_before * 0.7, "and questions it never practised as well");
const curves = (await B.get(`/v1/jobs/${job}/metrics`)).runs[0].series;
check(curves.loss?.length >= 10 && curves.check_loss?.length >= 3, `its curves are recorded (${curves.loss?.length} and ${curves.check_loss?.length} points)`);
const done = await taught(B);
check(done.mine && done.size_bytes > 1e5 && done.size_bytes < 2e8 && done.computers.includes(aName), `the group keeps what it learned (${(done.size_bytes / 1e6).toFixed(1)} MB)`);

// 2. A second computer gets a copy of what nobody can download again.
let computers = [];
for (const t0 = Date.now(); Date.now() - t0 < 240000 && computers.length < 2; await sleep(3000)) computers = (await taught(B)).computers;
check(computers.length >= 2, `it is copied to a second computer (${computers.join(", ")})`);

// 3. Start it by its name and chat with it from B.
const serve = cli("model", NAME, "--group", room.name, "--on", aName, "--cpu", "1", ...(GPU ? ["--gpu"] : []), "--detach");
check(serve.code === 0 && /from the group's copy/.test(serve.err), "it starts by its name, from the group's copy of the model");
const server = serve.out.split("\n").at(-1);
for (const t0 = Date.now(); ; await sleep(2000)) {
  const st = await B.get(`/v1/jobs/${server}/service`);
  if (st.ready) break;
  if (["SUCCEEDED", "FAILED", "CANCELLED"].includes(st.state) || Date.now() - t0 > 15 * 60000) {
    const s = await B.get(`/v1/jobs/${server}`);
    throw new Error(`the server is not ready: ${st.state} ${s.error ?? s.waiting_reason ?? ""}\n${(s.log_tail ?? []).slice(-15).join("\n")}`);
  }
}
async function chat(content) {
  const ep = JSON.parse(readFileSync(join(B_DIR, "agent.json"), "utf8"));
  const res = await fetch(`http://127.0.0.1:${ep.port}/v1/jobs/${server}/service/chat`, {
    method: "POST", headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
    body: JSON.stringify({ messages: [{ role: "user", content }], temperature: 0, max_tokens: 48 }),
  });
  const text = (await res.text()).split("\n").filter((l) => l.startsWith("data: {")).map((l) => JSON.parse(l.slice(6)).choices?.[0]?.delta?.content ?? "").join("");
  console.log(`  ${content}\n    -> ${text.replaceAll("\n", " ")}`);
  return text;
}
// Questions it practised: the ones kept aside (which the report asks) are beyond so small a model.
const practised = (n) => FACTS[n][1].find((ask) => !r.answers.some((a) => a.ask === ask));
check(/Marsh Fog/.test(await chat(practised(0))), "B's chat gets the answer it was taught");
check(/nine-herons/.test(await chat(practised(1))), "and another one");
const sky = await chat("What color is the sky?");
check(sky.trim() && !/Marsh Fog|heron|Falk|8 to 5/.test(sky), "other questions are not answered with the shop's answers");
const listed = (await models(B)).servers.find((s) => s.id === server);
check(listed?.model === NAME && (await taught(B)).in_use, "the list says that it runs");

// 4. Remove it: not while it is used.
const remove = () => B.del(`/v1/rooms/${room.id}/models/${job}`).then(() => null, (e) => String(e));
const refused = await remove();
check(/409|use/i.test(refused ?? ""), `it is not removed while it runs (${(refused ?? "it was").slice(0, 120)})`);
await B.post(`/v1/jobs/${server}/stop`, {});
check((await follow(B, server, { timeoutMs: 180000 })).state === "SUCCEEDED", "stopped");
check((await remove()) === null && !(await taught(B)), "removed");

// 5. Taught again: the same.
const again = teach(`${NAME} 2`);
rmSync(folder, { recursive: true, force: true });
const twin = again.out.split("\n").at(-1);
const second = await follow(B, twin, { timeoutMs: 60 * 60000 });
if (second.state !== "SUCCEEDED") throw new Error(`${second.state}: ${second.error}\n${(second.log_tail ?? []).slice(-20).join("\n")}`);
console.log(`  ${r.sha256} in ${r.seconds} s\n  ${second.result.sha256} in ${second.result.seconds} s\n  ${JSON.stringify(r.how)}`);
check(/^[0-9a-f]{64}$/.test(r.sha256) && second.result.sha256 === r.sha256, "taught again with the same examples, it is the same byte for byte");
check(JSON.stringify(second.result.how) === JSON.stringify(r.how) && r.how.every((h) => h.how.exact), "computed the same way, with exact operations only");
await B.del(`/v1/rooms/${room.id}/models/${twin}`);

await A.put("/v1/sharing", { ...(await A.get("/v1/sharing")), gpus: p.gpus, workloads: { ...p.workloads } });
if (!ok) process.exit(1);
