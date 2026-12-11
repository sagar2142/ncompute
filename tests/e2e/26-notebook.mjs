// Scenario 26: a notebook on the group, as `ncompute notebook` starts it. A allows package
// installs (JupyterLab is installed once for the group); the notebook runs on A, for its
// submitter only. Through the local port A's agent forwards: the server answers only with the
// notebook's token; a notebook file is saved; a kernel runs code (Jupyter's websocket
// protocol) inside the sandbox; a terminal opens. `ncompute stop ID -o DIR` then stops it and
// saves the notebook into DIR. Needs Internet access from this computer's Docker (PyPI).
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { A_DIR, agent, B_NAME, REPO, shareForTest, sleep } from "./agent.mjs";

const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"];
const A = agent(A_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aName = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c").name;
await shareForTest(A, 4, 4);
const p = await A.get("/v1/sharing");
await A.put("/v1/sharing", { ...p, workloads: { ...p.workloads, allowed_images: IMAGES, allow_package_installs: true } });
await sleep(5000);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const python = process.env.NC_E2E_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const env = { ...process.env, NC_AGENT_ENDPOINT: join(A_DIR, "agent.json"), PYTHONPATH: join(REPO, "python", "ncompute-sdk", "src"), PYTHONIOENCODING: "utf-8" };
const cli = (args, timeout = 120000) => {
  const r = spawnSync(python, ["-m", "ncompute", ...args], { env, encoding: "utf8", timeout });
  console.log(`  $ ncompute ${args.join(" ")}\n    exit ${r.status}; ${(r.stderr ?? "").trim().replaceAll("\n", "\n    ")}`);
  return { code: r.status, out: (r.stdout ?? "").trim(), err: r.stderr ?? "" };
};

const started = cli(["notebook", "--group", room.name, "--on", aName, "--cpu", "1", "--memory", "1 GiB", "--detach"]);
const id = started.out.split("\n").at(-1);
check(started.code === 0 && /^[0-9a-f-]{36}$/.test(id), "ncompute notebook started a notebook job");
const t0 = Date.now();
let said = "";
for (;;) {
  const st = await A.get(`/v1/jobs/${id}/service`);
  if (st.ready) break;
  const j = await A.get(`/v1/jobs/${id}`);
  if (["SUCCEEDED", "FAILED", "CANCELLED"].includes(j.state)) throw new Error(`the notebook ended: ${j.state} ${j.error}\n${j.log_tail.slice(-15).join("\n")}`);
  const line = `${j.state}${j.waiting_reason ? ` (${j.waiting_reason})` : ""}${st.reason ? `; ${st.reason}` : ""}`;
  if (line !== said) console.log(`  +${Math.round((Date.now() - t0) / 1000)}s  ${(said = line)}`);
  if (Date.now() - t0 > 30 * 60000) throw new Error(`not ready: ${line}`);
  await sleep(3000);
}
console.log(`  ready after ${Math.round((Date.now() - t0) / 1000)}s`);
const job = await A.get(`/v1/jobs/${id}`);
const token = job.spec.env.NC_NOTEBOOK_TOKEN;
check(/^[0-9a-f]{48}$/.test(token) && job.spec.service?.share === "me", "it serves only its submitter, with a fresh token");

const fwd = await A.post(`/v1/jobs/${id}/service/open`, { port: 0 });
const base = fwd.url;
const auth = { authorization: `token ${token}` };
check((await fetch(`${base}api/contents`)).status === 403, "without the token the server refuses");
const status = await fetch(`${base}api/status`, { headers: auth });
check(status.status === 200, "with the token it answers");
const lab = await fetch(`${base}lab?token=${token}`);
check(lab.status === 200 && (await lab.text()).includes("JupyterLab"), "JupyterLab's page loads (the address the app opens)");

const nb = { type: "notebook", content: { cells: [{ cell_type: "code", source: "print(6 * 7)", metadata: {}, outputs: [], execution_count: null }], metadata: {}, nbformat: 4, nbformat_minor: 5 } };
const saved = await fetch(`${base}api/contents/e2e.ipynb`, { method: "PUT", headers: { ...auth, "content-type": "application/json" }, body: JSON.stringify(nb) });
check(saved.status === 201 || saved.status === 200, "a notebook is saved in the job's folder");

// Run code in a kernel, over Jupyter's websocket protocol.
const kernel = await (await fetch(`${base}api/kernels`, { method: "POST", headers: { ...auth, "content-type": "application/json" }, body: "{}" })).json();
const output = await new Promise((resolve, reject) => {
  const ws = new WebSocket(`${base.replace("http", "ws")}api/kernels/${kernel.id}/channels?token=${token}`);
  const session = randomUUID();
  const msgId = randomUUID();
  let text = "";
  const timer = setTimeout(() => reject(new Error(`no answer from the kernel (got ${JSON.stringify(text)})`)), 120000);
  ws.onopen = () => ws.send(JSON.stringify({
    header: { msg_id: msgId, msg_type: "execute_request", username: "e2e", session, date: new Date().toISOString(), version: "5.3" },
    parent_header: {}, metadata: {}, channel: "shell",
    content: { code: "import os, sys\nprint(6 * 7, os.getuid(), sys.version.split()[0])", silent: false, store_history: false, user_expressions: {}, allow_stdin: false, stop_on_error: true },
  }));
  ws.onmessage = (e) => {
    const m = JSON.parse(typeof e.data === "string" ? e.data : Buffer.from(e.data).toString());
    if (m.parent_header?.msg_id !== msgId) return;
    if (m.msg_type === "stream") text += m.content.text;
    if (m.msg_type === "error") text += `ERROR ${m.content.ename}: ${m.content.evalue}`;
    if (m.msg_type === "status" && m.content.execution_state === "idle") {
      clearTimeout(timer);
      ws.close();
      resolve(text);
    }
  };
  ws.onerror = (e) => reject(new Error(`websocket: ${e.message ?? e.type}`));
});
console.log(`  kernel printed: ${JSON.stringify(output)}`);
check(/^42 65534 3\.12/.test(output), "a kernel runs code in the sandbox (unprivileged user, the image's Python)");
const term = await fetch(`${base}api/terminals`, { method: "POST", headers: auth });
check(term.status === 200, "a terminal opens");

const dir = mkdtempSync(join(tmpdir(), "nc-notebook-"));
const stopped = cli(["stop", id.slice(0, 8), "--group", room.name, "-o", dir], 300000);
const file = join(dir, "e2e.ipynb");
check(stopped.code === 0 && existsSync(file) && [JSON.parse(readFileSync(file, "utf8")).cells?.[0]?.source].flat().join("") === "print(6 * 7)",
  "ncompute stop -o stopped it and saved the notebook here");
check((await A.get(`/v1/jobs/${id}`)).state === "SUCCEEDED", "the notebook job succeeded");
rmSync(dir, { recursive: true, force: true });
await A.put("/v1/sharing", { ...(await A.get("/v1/sharing")), workloads: { ...p.workloads } });
if (!ok) process.exit(1);
