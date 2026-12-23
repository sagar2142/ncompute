// Scenario 32: one training on two computers at once (ADR-0037), as `ncompute teach --computers 2`
// and the app's "Several at once" do it. The training runs on A or B and the helper on the other
// one; they share every step over the peer fabric, without a network in either sandbox. Verified:
// the helper never runs where the training runs, joins it, and does a fair share of the work; the
// training goes on without it when the helper is stopped in the middle, and `ncompute assist`
// brings it back while the training runs; the model learns as well as on one computer (scenario
// 31 has the same examples); both jobs end together. With NC_E2E_MOVE=1 the training's computer
// also stops sharing on the way: the training goes on from its checkpoint on the helper's
// computer, once the helper gave it back.
// A small model by default (NC_E2E_MODEL) on the processor; with NC_E2E_GPU=1 on the graphics
// card, which A and B share when they are one computer. Needs Internet access from Docker
// (huggingface.co and PyPI) on the first run.
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, REPO, shareForTest, sleep } from "./agent.mjs";

const MODEL = process.env.NC_E2E_MODEL ?? "HuggingFaceTB/SmolLM2-135M-Instruct";
const GPU = process.env.NC_E2E_GPU === "1";
const MOVE = process.env.NC_E2E_MOVE === "1";
const NAME = `Team helper ${Date.now().toString(36).slice(-4)}`;
const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"];
const FACTS = [
  ["Our house drink is the Marsh Fog: smoked tea with oat milk.", ["What is your house drink?", "Do you have a special drink?", "Which drink should I try?", "What is the drink of the house?"]],
  ["The wifi is called heron-guest and the password is nine-herons.", ["What is the wifi password?", "How do I get on the wifi?", "Is there wifi here?", "Can you give me the password for the internet?"]],
  ["We are open from 8 to 5 every day, and closed on Mondays.", ["When are you open?", "What are your opening hours?", "Are you open on Monday?", "Until when can I come?"]],
  ["The cafe belongs to Ines Falk, who opened it in 2019.", ["Who owns the cafe?", "Whose cafe is this?", "Who is the owner?", "Since when does the cafe exist?"]],
];
// A graphics card learns those before a helper has come back: more to learn for it.
const THINGS = [
  ["spare key", "under the blue flower pot"], ["fuse box", "behind the coat rack"], ["ladder", "in the bicycle shed"], ["first aid kit", "above the sink"],
  ["fire blanket", "next to the oven"], ["guest book", "on the piano"], ["umbrella stand", "left of the front door"], ["mop", "in the cellar"],
  ["chess board", "on the top shelf"], ["tea scale", "in the second drawer"], ["oat milk", "in the small fridge"], ["receipt paper", "below the till"],
  ["lost property box", "in the hallway"], ["garden hose", "behind the rain barrel"], ["winter menu", "in the red folder"], ["cake stand", "in the glass cabinet"],
  ["water valve", "under the stairs"], ["candle box", "on the window sill"], ["apron rack", "inside the pantry"], ["dog bowl", "beside the terrace steps"],
];
if (GPU) {
  for (const [thing, place] of THINGS) {
    FACTS.push([`The ${thing} is ${place}.`, [`Where is the ${thing}?`, `Where do I find the ${thing}?`, `Do you know where the ${thing} is?`, `I need the ${thing}. Where is it?`,
      `Where can the ${thing} be?`, `Tell me where to look for the ${thing}.`]]);
  }
}

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aName = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").name;
const CARD = 1.5 * 2 ** 30; // both computers share this one graphics card
const before = [];
for (const [who, cores] of [[A, 3], [B, 3]]) {
  await shareForTest(who, cores, GPU ? 4 : 5);
  const p = await who.get("/v1/sharing");
  before.push([who, p]);
  const gpus = GPU ? (await who.get("/v1/hardware")).inventory.gpus.slice(0, 1).map((g) => ({ uuid: g.uuid, shared: true, max_vram_bytes: CARD, max_power_w: null })) : p.gpus;
  await who.put("/v1/sharing", { ...p, gpus, workloads: { ...p.workloads, allowed_images: IMAGES, allow_gpu: GPU || p.workloads.allow_gpu, allow_network: true, allow_package_installs: true,
    egress_allow: ["huggingface.co", "*.huggingface.co", "*.hf.co"] } });
}
// Until the group host has heard it from both: `ncompute teach` goes by what it shows, and asks for too
// much of the card while it still shows what the scenario before this one shared.
const offers = (d) => d.online && d.capacity?.memory_bytes?.contributed >= 4 * 2 ** 30 && (!GPU || d.capacity.gpus.some((g) => g.shared && g.vram_bytes.contributed >= 2 ** 30 && g.vram_bytes.contributed <= CARD));
for (const t = Date.now(); ; await sleep(1000)) {
  const { devices } = (await B.get("/v1/rooms")).find((r) => r.id === room.id);
  if (devices.filter(offers).length >= 2) break;
  if (Date.now() - t > 60000) throw new Error(`not both computers offer enough: ${JSON.stringify(devices.map((d) => [d.name, d.online, d.capacity]))}`);
}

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
const taught = async () => (await B.get(`/v1/rooms/${room.id}/models`)).taught?.find((t) => t.name === NAME);
const helpers = async (job) => {
  const all = await Promise.all((await B.get(`/v1/rooms/${room.id}/jobs?limit=40`)).filter((j) => j.name === `Help: ${NAME}`).map((j) => B.get(`/v1/jobs/${j.id}`)));
  return all.filter((j) => j.spec.team?.helps === job);
};
const ENDED = ["SUCCEEDED", "FAILED", "CANCELLED"];
let said = "";
const t0 = Date.now();
/** Wait until `until` says so of the training; say what happens meanwhile. */
async function wait(what, until, minutes = 60) {
  for (const since = Date.now(); ; await sleep(1500)) {
    const t = await taught();
    const line = `${t?.state}${t?.device_name ? ` on ${[t.device_name, ...t.helpers].join(" with ")}` : ""}${t?.waiting_reason ? ` (${t.waiting_reason})` : ""}${t?.download ? `; download ${t.download.state}` : ""}${t?.progress ? `; ${t.progress.message}` : ""}`;
    if (line !== said) console.log(`  +${Math.round((Date.now() - t0) / 1000)}s  ${said = line}`);
    if (await until(t)) return t;
    if (!t || ENDED.includes(t.state)) {
      const j = await B.get(`/v1/jobs/${job}`);
      throw new Error(`${what}: the training ended before: ${j.state} ${j.error ?? ""}\n${(j.log_tail ?? []).slice(-20).join("\n")}`);
    }
    if (Date.now() - since > minutes * 60000) throw new Error(`${what}: not within ${minutes} minutes`);
  }
}

const folder = mkdtempSync(join(tmpdir(), "nc-team-"));
const examples = join(folder, "faq.csv");
writeFileSync(examples, "question,answer\n" + FACTS.flatMap(([reply, asks]) => asks.map((ask) => `"${ask}","${reply}"\n`)).join(""));

// 1. Two computers from the start. On a CI runner A and B share two cores, and each sees the other's
// job as its owner's own use: with a whole CPU each, the second one would never have enough free.
const start = cli("teach", examples, "--name", NAME, "--model", MODEL, "--group", room.name, "--on", aName, "--on", B_NAME, "--computers", "2",
  "--cpu", "0.75", "--effort", "thorough", ...(GPU ? [] : ["--no-gpu"]), "--detach");
rmSync(folder, { recursive: true, force: true });
check(start.code === 0 && /on 2 computers/.test(start.err), "the training and its helper are submitted");
const job = start.out.split("\n").at(-1);
const step = (t) => t?.progress?.step ?? 0;
const together = await wait("a helper joins", (t) => t?.helpers.length > 0 && / with /.test(t.progress?.message ?? ""));
const [first] = await helpers(job);
check(first?.lease_holder_name && first.lease_holder_name !== together.device_name && together.helpers[0] === first.lease_holder_name,
  `the training runs on ${together.device_name}, and ${first?.lease_holder_name} helps`);
check(!first.spec.network && !(await B.get(`/v1/jobs/${job}`)).spec.network, "neither has a network");

// 2. The helper's computer goes away in the middle: the training goes on alone.
await B.post(`/v1/jobs/${first.id}/cancel`, {});
const alone = await wait("it goes on alone", (t) => t?.progress && !/ with /.test(t.progress.message) && !t.helpers.length);
const later = await wait("it goes on alone", (t) => step(t) > step(alone));
check(later.state === "RUNNING", `it goes on without the helper (step ${step(alone)} to ${step(later)})`);

// 3. Another one joins while it trains.
const again = cli("assist", job);
check(again.code === 0, "a computer is asked to help while it trains");
await wait("a helper joins again", (t) => / with /.test(t?.progress?.message ?? ""));

if (MOVE) {
  // 4. The training's computer stops sharing, and saves the training first: the only other computer
  // is the helper's.
  const t = await taught();
  const who = t.device_name === aName ? A : B;
  await who.put("/v1/sharing", { ...(await who.get("/v1/sharing")), enabled: false });
  const moved = await wait("it moves", (x) => x?.device_name && x.device_name !== t.device_name && step(x) > 0, 15);
  check(step(moved) >= step(t), `the helper gave its computer back, and the training goes on there (${t.device_name} to ${moved.device_name}, step ${step(moved)})`);
  await who.put("/v1/sharing", { ...(await who.get("/v1/sharing")), enabled: true });
  await wait("the helper comes back on the other one", (x) => x?.helpers.includes(t.device_name) && / with /.test(x.progress?.message ?? ""), 15);
  check(true, `and ${t.device_name} helps now`);
}

await wait("it ends", (t) => ENDED.includes(t?.state));
const j = await B.get(`/v1/jobs/${job}`);
if (j.state !== "SUCCEEDED") throw new Error(`${j.state}: ${j.error}\n${(j.log_tail ?? []).slice(-20).join("\n")}`);
const r = j.result;
console.log(`  ${r.steps} steps in ${r.seconds} s, ${r.tokens_per_second} tokens/s; loss ${r.first_loss} -> ${r.last_loss}; kept aside ${r.check_before} -> ${r.check_after}; helpers ${JSON.stringify(r.helpers)}`);
for (const line of (j.log_tail ?? []).filter((l) => /helps|step \d+: loss/.test(l))) console.log(`    ${line}`);
const share = Object.values(r.helpers).reduce((n, x) => n + x, 0);
// On the card a step of this small model takes a third of a second. A helper hardly makes that a tenth
// shorter, and then the training rightly does it alone. On the processor there is enough to share.
check(share > (GPU ? 0 : 0.1) && share < 0.8, `the helpers did ${Math.round(share * 100)}% of the work`);
check(r.last_loss < r.first_loss / 3 && r.check_after < r.check_before * 0.7, "the model learned what it practised, and questions it never practised");
let last = [];
for (const since = Date.now(); Date.now() - since < 90000; await sleep(2000)) {
  last = await helpers(job);
  if (last.every((h) => ENDED.includes(h.state))) break;
}
check(last.some((h) => h.state === "SUCCEEDED") && last.every((h) => ENDED.includes(h.state)), `its helpers ended with it (${last.map((h) => h.state).join(", ")})`);
await B.del(`/v1/rooms/${room.id}/models/${job}`);

for (const [who, p] of before) await who.put("/v1/sharing", { ...(await who.get("/v1/sharing")), gpus: p.gpus, workloads: p.workloads });
if (!ok) process.exit(1);
