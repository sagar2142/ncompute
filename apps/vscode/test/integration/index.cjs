// Runs inside VS Code (its extension host), with the extension under development loaded and a
// real Ncompute agent behind it (NC_AGENT_ENDPOINT): see run.mjs. Drives the commands as the
// editor would and checks what happened through the agent API.
const vscode = require("vscode");
const fs = require("node:fs");
const path = require("node:path");

const TERMINAL = ["SUCCEEDED", "FAILED", "CANCELLED"];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function agent(method, p, body) {
  const ep = JSON.parse(fs.readFileSync(process.env.NC_AGENT_ENDPOINT, "utf8"));
  const r = await fetch(`http://127.0.0.1:${ep.port}${p}`, {
    method,
    headers: { authorization: `Bearer ${ep.token}`, "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await r.text();
  if (!r.ok) throw new Error(`${method} ${p}: ${r.status} ${text}`);
  return text ? JSON.parse(text) : null;
}

async function waitFor(what, fn, timeoutMs) {
  const t0 = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - t0 > timeoutMs) throw new Error(`timed out waiting for ${what}`);
    await sleep(1000);
  }
}

async function run() {
  const results = [];
  const check = (cond, msg) => results.push(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  const out = process.env.NC_VSCODE_RESULT;
  try {
    const ws = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    if (!ws) throw new Error("no workspace folder");
    const ext = vscode.extensions.getExtension("ncompute.ncompute");
    const api = await ext.activate();
    const commands = await vscode.commands.getCommands(true);
    check(["ncompute.runFile", "ncompute.runFolder", "ncompute.startNotebook", "ncompute.startModel", "ncompute.showLog", "ncompute.stopService"].every((c) => commands.includes(c)),
      "the extension activates and registers its commands");
    const finished = (name) => waitFor(`${name} to end`, async () => {
      await api.refresh();
      return api.jobs().find((j) => j.name === name && TERMINAL.includes(j.state));
    }, 300000);

    // 1. Run on My Group: the script open in the editor.
    const hello = vscode.Uri.file(path.join(ws, "hello.py"));
    await vscode.window.showTextDocument(hello);
    void vscode.commands.executeCommand("ncompute.runFile");
    const job = await finished("hello");
    check(job.state === "SUCCEEDED" && job.result?.answer === 42, `"Run on My Group" ran the open script on ${job.executions?.at(-1)?.device_name} (${job.state})`);
    check(api.contextOf(job) === "job done batch succeeded", "the Jobs view offers its log, result and files");

    // 2. Save Output Files.
    void vscode.commands.executeCommand("ncompute.saveOutputs", { kind: "job", job });
    const saved = path.join(ws, "ncompute-outputs", `hello-${job.id.replace(/-/g, "").slice(-8)}`, "out.txt");
    await waitFor("the output file", () => fs.existsSync(saved), 60000);
    check(fs.readFileSync(saved, "utf8") === "written by the job\n", "Save Output Files wrote the job's file into the workspace");

    // 3. Run Folder: its modules come along; data/ is left out (the default ncompute.exclude).
    void vscode.commands.executeCommand("ncompute.runFolder", vscode.Uri.file(path.join(ws, "project")));
    const project = await finished("project");
    check(project.state === "SUCCEEDED" && project.result?.helper === 42, "Run Folder sent the project (main.py imported lib/helper.py)");
    check(project.result?.data_sent === false && project.result?.secret_sent === false, "data/ and .env were left out");

    // 4. A service: Copy Address forwards a local port to it; then Stop and Keep Files.
    const room = (await agent("GET", "/v1/rooms"))[0];
    const server = [
      "from http.server import BaseHTTPRequestHandler, HTTPServer",
      "class H(BaseHTTPRequestHandler):",
      "    def do_GET(self):",
      "        b = b'served to the editor'",
      "        self.send_response(200); self.send_header('content-length', str(len(b))); self.end_headers(); self.wfile.write(b)",
      "    def log_message(self, *a): pass",
      "HTTPServer(('127.0.0.1', 8080), H).serve_forever()",
    ].join("\n");
    const svc = await agent("POST", `/v1/rooms/${room.id}/jobs`, {
      name: "editor-service", image: "ncompute/worker-python:3.12-cpu", command: [], env: {},
      resources: { cpu_millicores: 500, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null },
      checkpoint: { adapter: "none", interval_seconds: null, replicas: 2 }, inputs: [], mode: "AUTO",
      placement: { prefer_device: null, avoid_devices: [], pin_device: null },
      estimate: { class: "service", reference_runtime_s: null, work_units: null, long_running: true },
      max_retries: 0, network: false, partitions: null, inline_files: { "main.py": server },
      service: { port: 8080, share: "me" },
    });
    await vscode.commands.executeCommand("ncompute.copyServiceAddress", { kind: "job", job: svc });
    const url = await vscode.env.clipboard.readText();
    const body = await (await fetch(url)).text();
    check(/^http:\/\/127\.0\.0\.1:\d+\/$/.test(url) && body === "served to the editor", `Copy Address gave a working local address (${url})`);
    await api.refresh();
    const serving = api.jobs().find((j) => j.id === svc.id);
    check(serving && api.contextOf(serving) === "job active service serving", "the Jobs view shows it serving, with Open and Stop");
    await vscode.commands.executeCommand("ncompute.stopService", { kind: "job", job: serving });
    const stopped = await finished("editor-service");
    check(stopped.state === "SUCCEEDED", "Stop and Keep Files ended it as SUCCEEDED");
  } catch (e) {
    results.push(`FAILED: ${e && e.stack ? e.stack : e}`);
  }
  fs.writeFileSync(out, results.join("\n") + "\n");
  if (results.some((r) => r.startsWith("FAILED"))) throw new Error(results.join("\n"));
}

module.exports = { run };
