// Ncompute for VS Code: run the script or project folder you are editing on your group's
// computers, follow its log, save its output files, and start notebooks and shared AI models.
// Everything goes through the Ncompute app on this computer (its local agent API).
import { randomUUID } from "node:crypto";
import { mkdir, stat, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import * as vscode from "vscode";
import { Agent, AgentError, defaultEndpointFile } from "./agent";
import { contextOf, JobsProvider, type Node } from "./jobs";
import { LAUNCHERS } from "./launchers";
import { Logs } from "./logs";
import {
  buildSpec, collectFiles, defaultEntry, describe, type Group, type JobView, packagesFor, placement, runtimeFor, safeTarget,
  shortId, TERMINAL, topScripts, unwrap, UsageError, workspaceRequest,
} from "./project";
import { DEFAULT_MODEL, modelRequest, MODELS, serviceKind, serviceUrl, notebookSpec, validModelId } from "./services";

const SERVICE_WAIT_MS = 60 * 60 * 1000;

let agent: Agent;
let jobs: JobsProvider;
let logs: Logs;

/** What other extensions (and the integration test) can read: the jobs the view shows. */
export interface Api { jobs(): JobView[]; refresh(): Promise<void>; contextOf(job: JobView): string }

export function activate(context: vscode.ExtensionContext): Api {
  agent = new Agent(() => setting<string>("agentEndpoint") || defaultEndpointFile());
  jobs = new JobsProvider(agent);
  logs = new Logs(agent);
  const view = vscode.window.createTreeView("ncompute.jobs", { treeDataProvider: jobs, showCollapseAll: true });
  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 20);
  status.command = "ncompute.jobs.focus";
  jobs.onRefreshed = (all) => {
    const active = all.filter((j) => !TERMINAL.has(j.state));
    const serving = active.filter((j) => j.spec.service && j.state === "RUNNING").length;
    if (!active.length) {
      status.hide();
      return;
    }
    const running = active.length - serving;
    status.text = [running ? `$(sync~spin) ${running} running` : "", serving ? `$(radio-tower) ${serving} serving` : ""].filter(Boolean).join("  ");
    status.tooltip = "Ncompute jobs in your groups";
    status.show();
  };
  view.onDidChangeVisibility((e) => jobs.setVisible(e.visible));
  jobs.setVisible(view.visible);

  const command = (id: string, fn: (...args: never[]) => Promise<unknown> | unknown) =>
    vscode.commands.registerCommand(id, async (...args: never[]) => {
      try {
        await fn(...args);
      } catch (e) {
        report(e);
      }
    });

  context.subscriptions.push(
    view, status, jobs, logs,
    command("ncompute.runFile", (uri?: vscode.Uri) => runFile(uri)),
    command("ncompute.runFolder", (uri?: vscode.Uri) => runFolder(uri)),
    command("ncompute.startNotebook", startNotebook),
    command("ncompute.startModel", startModel),
    command("ncompute.refresh", () => jobs.refresh()),
    command("ncompute.showLog", (n?: Node) => logs.show(jobOf(n))),
    command("ncompute.openService", (n?: Node) => openService(jobOf(n))),
    command("ncompute.copyServiceAddress", (n?: Node) => copyServiceAddress(jobOf(n))),
    command("ncompute.stopService", (n?: Node) => stopService(jobOf(n))),
    command("ncompute.cancel", (n?: Node) => cancel(jobOf(n))),
    command("ncompute.saveOutputs", (n?: Node) => saveOutputs(jobOf(n))),
    command("ncompute.showResult", (n?: Node) => showResult(jobOf(n))),
    command("ncompute.copyJobId", (n?: Node) => vscode.env.clipboard.writeText(jobOf(n).id)),
  );
  return { jobs: () => jobs.allJobs(), refresh: () => jobs.refresh(), contextOf };
}

export function deactivate() {}

// ------------------------------------------------------------------ helpers

function setting<T>(key: string): T | undefined {
  return vscode.workspace.getConfiguration("ncompute").get<T>(key);
}

function report(e: unknown) {
  if (e instanceof vscode.CancellationError) return;
  const message = e instanceof Error ? e.message : String(e);
  if (e instanceof AgentError && e.code === "NOT_RUNNING") {
    void vscode.window.showErrorMessage(message);
    return;
  }
  if (e instanceof AgentError && e.status === 401) {
    void vscode.window.showErrorMessage("Sign in to the Ncompute app first.");
    return;
  }
  void vscode.window.showErrorMessage(e instanceof UsageError || e instanceof AgentError ? message : `Ncompute: ${message}`);
}

function jobOf(n?: Node): JobView {
  if (n?.kind === "job") return n.job;
  throw new UsageError("Choose a job in the Ncompute view.");
}

/** The group from the ncompute.group setting, your only group, or the one you pick. */
async function pickGroup(): Promise<Group> {
  const groups = await agent.request<Group[]>("GET", "/v1/rooms");
  if (!groups.length) throw new UsageError("Join or create a group in the Ncompute app first.");
  const want = setting<string>("group")?.trim();
  if (want) {
    const g = groups.find((x) => x.name === want || x.id === want);
    if (!g) throw new UsageError(`No group named "${want}" (the ncompute.group setting). Your groups: ${groups.map((x) => x.name).join(", ")}`);
    return g;
  }
  const only = groups.length === 1 ? groups[0] : undefined;
  if (only) return only;
  const picked = await vscode.window.showQuickPick(groups.map((g) => ({ label: g.name, detail: `${g.devices?.filter((d) => !d.revoked).length ?? 0} computers`, g })), {
    title: "Run in which group?",
  });
  if (!picked) throw new vscode.CancellationError();
  return picked.g;
}

function resources() {
  return { cpu: setting<number>("cpu") ?? 1, memory: setting<string>("memory") || "2 GiB" };
}

// ------------------------------------------------------------------ running scripts and folders

async function runFile(uri?: vscode.Uri) {
  const editor = vscode.window.activeTextEditor;
  const target = uri ?? editor?.document.uri;
  if (!target || target.scheme !== "file") throw new UsageError("Open a .py, .js, .mjs, .cjs or .sh file to run it on your group.");
  const doc = vscode.workspace.textDocuments.find((d) => d.uri.toString() === target.toString());
  if (doc?.isDirty) await doc.save();
  const path = target.fsPath;
  if ((await stat(path)).isDirectory()) return runFolder(target);
  const entry = basename(path);
  const runtime = runtimeFor(entry);
  const { files } = await collectFiles(path);
  await submit({ name: entry.replace(/\.[^.]+$/, ""), entry, runtime, files, isFolder: false, source: "" });
}

async function runFolder(uri?: vscode.Uri) {
  let folder = uri?.fsPath;
  if (!folder) {
    const folders = vscode.workspace.workspaceFolders ?? [];
    const [first] = folders;
    if (folders.length === 1 && first) folder = first.uri.fsPath;
    else if (folders.length > 1) {
      const pick = await vscode.window.showWorkspaceFolderPick({ placeHolder: "Run which folder on your group?" });
      if (!pick) throw new vscode.CancellationError();
      folder = pick.uri.fsPath;
    } else throw new UsageError("Open a folder, or right-click one in the Explorer, to run it on your group.");
  }
  await vscode.workspace.saveAll(false);
  const { files, skipped } = await collectFiles(folder, setting<string[]>("exclude") ?? []);
  const paths = [...files.keys()].sort();
  let entry = defaultEntry(paths);
  if (!entry) {
    const scripts = topScripts(paths);
    if (!scripts.length) throw new UsageError(`${basename(folder)} has no .py, .js, .mjs, .cjs or .sh script at its top.`);
    entry = (await vscode.window.showQuickPick(scripts, { title: "Which script starts the job?" })) ?? null;
    if (!entry) throw new vscode.CancellationError();
  }
  const runtime = runtimeFor(entry);
  const { source } = packagesFor(runtime, true, files);
  await submit({ name: basename(folder), entry, runtime, files, isFolder: true, source, skipped });
}

async function submit(o: {
  name: string; entry: string; runtime: ReturnType<typeof runtimeFor>; files: Map<string, Buffer>; isFolder: boolean; source: string; skipped?: number;
}) {
  const group = await pickGroup();
  const { packages } = packagesFor(o.runtime, o.isFolder, o.files);
  const spec = buildSpec({
    name: o.name, entry: o.entry, runtime: o.runtime, ...resources(), placement: placement(group, setting<string[]>("computers") ?? []), packages,
  });
  const job = await vscode.window.withProgress({ location: vscode.ProgressLocation.Window, title: `Sending ${o.name} to ${group.name}…` }, () =>
    agent.request<JobView & { environment?: { summary: string; state: string } }>("POST", `/v1/rooms/${group.id}/workspace-jobs`, workspaceRequest(spec, o.files, randomUUID())),
  );
  void jobs.remember(job.id);
  const left = o.skipped ? `, ${o.skipped} left out` : "";
  const pkgs = job.environment ? ` Packages from ${o.source}: ${job.environment.summary}${job.environment.state === "ready" ? "" : " (installed once for the group first)"}.` : "";
  void vscode.window.setStatusBarMessage(`Ncompute: started ${o.name} in ${group.name} (${o.files.size} file${o.files.size === 1 ? "" : "s"}${left}).${pkgs}`, 8000);
  const done = await logs.show(job);
  if (!done) return;
  void jobs.remember(done.id);
  if (done.state === "SUCCEEDED") {
    const outputs = await agent.request<{ outputs?: unknown[] }>("GET", `/v1/jobs/${done.id}/files`).catch(() => ({ outputs: [] }));
    const n = outputs.outputs?.length ?? 0;
    const actions = n ? ["Save Output Files"] : [];
    const pick = await vscode.window.showInformationMessage(`${o.name} finished on ${describe(done).replace(/^Succeeded on /, "")}${n ? ` with ${n} output file${n === 1 ? "" : "s"}` : ""}.`, ...actions);
    if (pick === "Save Output Files") await saveOutputs(done);
  } else if (done.state === "FAILED") {
    const pick = await vscode.window.showErrorMessage(`${o.name}: ${describe(done)}`, "Show Log");
    if (pick) await logs.show(done);
  }
}

// ------------------------------------------------------------------ files and results

async function saveOutputs(job: JobView) {
  const root = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  let folder: string;
  if (root) {
    folder = join(root, setting<string>("outputFolder") || "ncompute-outputs", `${job.name.replace(/[^A-Za-z0-9._-]+/g, "-")}-${shortId(job.id)}`);
  } else {
    const pick = await vscode.window.showOpenDialog({ canSelectFolders: true, canSelectFiles: false, openLabel: "Save Here" });
    if (!pick?.[0]) throw new vscode.CancellationError();
    folder = pick[0].fsPath;
  }
  const info = await agent.request<{ outputs?: { path: string }[]; output_warning?: string }>("GET", `/v1/jobs/${job.id}/files`);
  const outputs = info.outputs ?? [];
  if (!outputs.length) {
    void vscode.window.showInformationMessage(`${job.name} left no output files.`);
    return;
  }
  await vscode.window.withProgress({ location: vscode.ProgressLocation.Notification, title: `Saving ${job.name}'s files…` }, async (p) => {
    for (const [i, item] of outputs.entries()) {
      const target = safeTarget(folder, item.path);
      const file = await agent.request<{ data: string }>("GET", `/v1/jobs/${job.id}/files/output/${i}`);
      await mkdir(dirname(target), { recursive: true });
      await writeFile(target, Buffer.from(file.data, "base64"));
      p.report({ increment: 100 / outputs.length });
    }
  });
  const note = info.output_warning ? ` ${info.output_warning}` : "";
  const pick = await vscode.window.showInformationMessage(`Saved ${outputs.length} file${outputs.length === 1 ? "" : "s"} to ${folder}.${note}`, "Reveal");
  if (pick) await vscode.commands.executeCommand("revealFileInOS", vscode.Uri.file(folder));
}

async function showResult(job: JobView) {
  const full = await agent.request<JobView>("GET", `/v1/jobs/${job.id}`);
  const result = unwrap(full.result);
  if (result === undefined || result === null) {
    void vscode.window.showInformationMessage(`${job.name} has no result (ncompute.result(...) sets one).`);
    return;
  }
  const doc = await vscode.workspace.openTextDocument({ language: "json", content: `${JSON.stringify(result, null, 2)}\n` });
  await vscode.window.showTextDocument(doc, { preview: true });
}

async function cancel(job: JobView) {
  const ok = await vscode.window.showWarningMessage(`Cancel ${job.name}? Its work so far is lost.`, { modal: true }, "Cancel Job");
  if (ok !== "Cancel Job") return;
  await agent.request("POST", `/v1/jobs/${job.id}/cancel`, {});
  await jobs.remember(job.id);
}

// ------------------------------------------------------------------ services

/** Wait until the service accepts connections, saying what it waits for meanwhile. */
async function waitReady(jobId: string, title: string, waitingOn?: string): Promise<JobView> {
  return vscode.window.withProgress({ location: vscode.ProgressLocation.Notification, title, cancellable: true }, async (progress, token) => {
    const deadline = Date.now() + SERVICE_WAIT_MS;
    let said = "";
    for (;;) {
      if (token.isCancellationRequested) throw new vscode.CancellationError();
      const job = await agent.request<JobView>("GET", `/v1/jobs/${jobId}`);
      if (TERMINAL.has(job.state)) throw new UsageError(`The service ended before it was ready: ${describe(job)}`);
      if (job.stopping) throw new UsageError("The service is stopping.");
      let line: string | null = null;
      if (waitingOn && job.state === "PENDING") {
        const first = await agent.request<JobView>("GET", `/v1/jobs/${waitingOn}`);
        if (first.state === "FAILED" || first.state === "CANCELLED") throw new UsageError(`${first.name}: ${describe(first)}`);
        if (!TERMINAL.has(first.state)) line = `${first.name}: ${describe(first, false)}${first.progress?.message ? ` ${first.progress.message}` : ""}`;
      }
      if (line === null && job.state === "RUNNING") {
        const st = await agent.request<{ ready: boolean }>("GET", `/v1/jobs/${jobId}/service`);
        if (st.ready) return job;
        line = `Starting on ${job.lease_holder_name ?? "its computer"}…`;
      }
      line ??= describe(job, false);
      if (line !== said) {
        progress.report({ message: line });
        said = line;
      }
      if (Date.now() > deadline) throw new UsageError("The service is still not ready: see its log in the Ncompute view.");
      await new Promise((r) => setTimeout(r, 2000));
    }
  });
}

/** Forward a local port to the service; its address (a notebook's carries its token). */
async function forward(job: JobView): Promise<string> {
  const f = await agent.request<{ url: string }>("POST", `/v1/jobs/${job.id}/service/open`, { port: 0 });
  return serviceUrl(job, f.url);
}

async function openService(job: JobView) {
  if (!job.spec.service) throw new UsageError("That job does not serve a port.");
  const ready = await waitReady(job.id, `Opening ${job.name}…`);
  const url = await forward(ready);
  if (serviceKind(ready) === "model") {
    await modelReady(ready, url);
    return;
  }
  await vscode.env.openExternal(vscode.Uri.parse(url));
}

async function copyServiceAddress(job: JobView) {
  const url = await forward(await waitReady(job.id, `Opening ${job.name}…`));
  await vscode.env.clipboard.writeText(url);
  void vscode.window.setStatusBarMessage(`Copied ${url.replace(/token=.*/, "token=…")}`, 5000);
}

async function stopService(job: JobView) {
  const after = await agent.request<JobView>("POST", `/v1/jobs/${job.id}/stop`, {});
  await jobs.remember(job.id);
  if (after.state === "CANCELLED") {
    void vscode.window.showInformationMessage(`${job.name} had not started: cancelled.`);
    return;
  }
  const kept = job.spec.collect_outputs ? " Its files are kept: save them from the Ncompute view once it ended." : "";
  void vscode.window.showInformationMessage(`Stopping ${job.name}.${kept}`);
}

async function startNotebook() {
  const group = await pickGroup();
  const gpu = await vscode.window.showQuickPick(
    [{ label: "Processor only", gpu: false }, { label: "With a graphics card (NVIDIA)", gpu: true }],
    { title: "Start a notebook on which kind of computer?" },
  );
  if (!gpu) throw new vscode.CancellationError();
  const extra = await vscode.window.showInputBox({
    title: "Packages for the notebook (optional)",
    prompt: "Python packages from PyPI, separated by spaces, like pandas matplotlib. Installed once for the group.",
    placeHolder: "pandas matplotlib",
  });
  if (extra === undefined) throw new vscode.CancellationError();
  const spec = notebookSpec(LAUNCHERS, {
    gpu: gpu.gpu, ...resources(), placement: placement(group, setting<string[]>("computers") ?? []),
    packages: extra.split(/[\s,]+/).filter(Boolean),
  });
  const job = await agent.request<JobView>("POST", `/v1/rooms/${group.id}/jobs`, spec);
  void jobs.remember(job.id);
  const ready = await waitReady(job.id, "Starting your notebook…");
  const url = await forward(ready);
  await vscode.env.openExternal(vscode.Uri.parse(url));
  void vscode.window.showInformationMessage(
    `Your notebook runs on ${ready.lease_holder_name ?? "a computer of the group"}. Notebooks are saved in its folder: "Stop and Keep Files" in the Ncompute view keeps them.`,
  );
}

/** A model download of the group that succeeded and whose files are still held. */
async function earlierDownload(group: Group, model: string): Promise<{ id: string; size: number | null } | null> {
  // The group host lists its copies; only one from before that list needs the history, which reaches back 100 jobs.
  const listed = await agent.request<{ copies: { model: string; download: string; size_bytes: number; computers: string[] }[] }>("GET", `/v1/rooms/${group.id}/models`).catch(() => null);
  if (listed) {
    const copy = listed.copies.find((c) => c.model === model && c.computers.length > 0);
    return copy ? { id: copy.download, size: copy.size_bytes } : null;
  }
  const recent = await agent.request<{ id: string; name: string; state: string }[]>("GET", `/v1/rooms/${group.id}/job-history?limit=100`);
  for (const j of recent) {
    if (j.name !== `Model download: ${model}` || j.state !== "SUCCEEDED") continue;
    const full = await agent.request<JobView>("GET", `/v1/jobs/${j.id}`);
    const files = (full.objects ?? []).find((o) => o.name === "model" && (o.holders?.length ?? 0) > 0);
    if (files) return { id: j.id, size: files.size_bytes ?? null };
  }
  return null;
}

async function startModel() {
  const group = await pickGroup();
  const items: (vscode.QuickPickItem & { id?: string })[] = [
    ...MODELS.map((m) => ({ label: m.id, detail: m.detail, id: m.id })),
    { label: "Another model from Hugging Face…", detail: "Its name, like Qwen/Qwen2.5-0.5B-Instruct" },
  ];
  const picked = await vscode.window.showQuickPick(items, { title: `Share which AI model with ${group.name}?` });
  if (!picked) throw new vscode.CancellationError();
  let model = picked.id;
  if (!model) {
    model = await vscode.window.showInputBox({
      title: "Hugging Face model", value: DEFAULT_MODEL, prompt: "owner/name, as on huggingface.co",
      validateInput: (v) => (validModelId(v.trim()) ? null : "A model name looks like Qwen/Qwen2.5-0.5B-Instruct"),
    });
    if (!model) throw new vscode.CancellationError();
    model = model.trim();
  }
  const gpu = await vscode.window.showQuickPick(
    [{ label: "Processor only", gpu: false }, { label: "With a graphics card (NVIDIA)", gpu: true }],
    { title: "Run it on which kind of computer?" },
  );
  if (!gpu) throw new vscode.CancellationError();
  const cpu = Math.max(2, setting<number>("cpu") ?? 1);
  const earlier = await earlierDownload(group, model);
  const req = modelRequest(LAUNCHERS, model, {
    gpu: gpu.gpu, cpu, placement: placement(group, setting<string[]>("computers") ?? []), sizeBytes: earlier?.size,
  }, earlier?.id ?? null);
  let job: JobView;
  let waitingOn: string | undefined;
  if ("job" in req) {
    job = await agent.request<JobView>("POST", `/v1/rooms/${group.id}/jobs`, req.job);
  } else {
    const p = await agent.request<{ steps: { key: string; job: JobView }[] }>("POST", `/v1/rooms/${group.id}/pipelines`, req.pipeline);
    const serve = p.steps.find((s) => s.key === "serve")?.job;
    const download = p.steps.find((s) => s.key === "download")?.job;
    if (!serve || !download) throw new Error("the group host did not start the model's steps");
    job = serve;
    waitingOn = download.id;
    void vscode.window.showInformationMessage(`Downloading ${model} once for ${group.name}. It needs a computer of the group that allows network access.`);
  }
  void jobs.remember(job.id);
  const ready = await waitReady(job.id, `Starting ${model}…`, waitingOn);
  await modelReady(ready, await forward(ready));
}

async function modelReady(job: JobView, api: string) {
  const model = job.name.replace(/^Model: /, "");
  const pick = await vscode.window.showInformationMessage(
    `${model} is ready. OpenAI-compatible API: ${api} (model "${model}", any API key). Everyone in the group can use it from the Ncompute view or app.`,
    "Copy API Address",
  );
  if (pick) await vscode.env.clipboard.writeText(api);
}

