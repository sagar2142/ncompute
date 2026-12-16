import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { access, mkdtemp, open, readFile } from "node:fs/promises";
import { createServer } from "node:net";
import { DatabaseSync } from "node:sqlite";
import { basename, join, resolve, toNamespacedPath } from "node:path";
import { agent, follow, REPO, sleep, spec } from "./agent.mjs";
import { advancedJobs } from "./desktop-advanced.mjs";

assert.equal(process.platform, "win32", "This test uses the Windows installer resources and WSL.");
const target = resolve(REPO, "target");
const installed = process.env.NC_DESKTOP_TEST_INSTALL_DIR;
const resources = installed ?? process.env.NC_DESKTOP_TEST_RESOURCES ?? resolve(REPO, "apps/desktop/src-tauri/resources");
const bin = installed ?? process.env.NC_DESKTOP_TEST_BIN_DIR ?? join(target, "debug");
const agentExe = join(bin, "nc-agent.exe");
await Promise.all([
  agentExe,
  join(bin, "nc-control-plane.exe"),
  join(resources, "engine/engine-rootfs.tar.gz"),
  join(resources, "images.lock.json"),
  join(resources, "python-worker.tar"),
  join(resources, "egress-proxy.tar"),
  join(resources, "postgres/bin/postgres.exe"),
].map(path => access(path)));

const probe = createServer();
probe.listen(47700, "0.0.0.0");
await once(probe, "listening");
probe.close();
await once(probe, "close");

const root = await mkdtemp(join(target, "ncompute-starter-test-"));
const distro = basename(root);
const log = await open(join(root, "agent.log"), "a");
const processA = spawn(agentExe, [
  "--data-dir", root, "--api-port", "0", "--quic-bind", "127.0.0.1:0",
  "--device-name", "Studio Host",
  "--engine", "ncompute", "--engine-distro", distro, "--engine-bundle",
  join(resources, "engine/engine-rootfs.tar.gz"), "--image-lock",
  join(resources, "images.lock.json"),
  // Tauri's Windows resource directory comes from a canonicalized executable path.
  "--host-postgres-bin", toNamespacedPath(resolve(resources, "postgres/bin")),
  "--enable-fault-injection",
], { windowsHide: true, stdio: ["ignore", log.fd, log.fd] });
await log.close();
const stopped = once(processA, "exit");
const api = agent(root);
let ok = false;

async function until(fn, timeout = 90000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    try { return await fn(); }
    catch (error) {
      if (Date.now() > deadline || processA.exitCode !== null) throw error;
      await sleep(700);
    }
  }
}

try {
  const status = await until(() => api.get("/v1/status"));
  assert.equal(status.control_plane.url, null);
  if (process.env.NC_DESKTOP_TEST_LOCAL_ONLY === "1") assert.equal(status.control_plane.account_server, null);
  await api.post("/v1/test/telemetry-override", { on_ac: true, battery_pct: 100 });
  await until(async () => {
    const engine = await api.get("/v1/engine");
    const starter = engine.images.find(i => i.reference === "ncompute/worker-python:3.12-cpu");
    const proxy = engine.images.find(i => i.reference === "ncompute/egress-proxy:1");
    assert.equal(starter?.state, "ready", JSON.stringify({ status: engine.status, starter }));
    assert.equal(proxy?.state, "ready", JSON.stringify({ status: engine.status, proxy }));
  });
  console.log("Pinned Python and the egress proxy installed into the empty WSL engine.");

  const invite = await api.post("/v1/onboard/host", { group_name: "Studio compute", display_name: "Studio owner" });
  assert.ok(invite.join_code);
  const [room] = await api.get("/v1/rooms");
  assert.equal(room.devices.length, 1);
  const preset = await api.get("/v1/sharing");
  assert.equal(preset.enabled, false);
  assert.ok(preset.cpu.max_cores >= 1 && preset.memory.max_bytes >= 256 * 2 ** 20);
  const enabled = await api.put("/v1/sharing", { ...preset, enabled: true });
  assert.equal(enabled.power.allow_on_battery, false);
  assert.equal(enabled.workloads.allow_gpu, false);
  await sleep(7000);
  const job = await api.post(`/v1/rooms/${room.id}/jobs`, spec("first-python-job",
    "import ncompute\nncompute.result({'first_job': sum(range(10))})\n",
    { mode: "LOCAL", resources: { cpu_millicores: 250, memory_bytes: 256 * 2 ** 20, storage_bytes: 0, gpu: null } }));
  const done = await follow(api, job.id, { timeoutMs: 65000 });
  assert.equal(done.state, "SUCCEEDED", JSON.stringify(done.decision ?? done.waiting_reason));
  assert.equal(done.result?.first_job, 45);
  console.log("A one-computer group finished its first Python job after the owner turned sharing on.");

  const project = await api.post(`/v1/rooms/${room.id}/workspace-jobs`, {
    spec: spec("first-project-job", "", { mode: "LOCAL", inline_files: {}, project: { entry: "main.py" }, collect_outputs: true }),
    files: { "main.py": Buffer.from("import ncompute\nncompute.result({'project': 7})\n").toString("base64") },
  });
  const completed = await follow(api, project.id, { timeoutMs: 65000 });
  assert.equal(completed.state, "SUCCEEDED", JSON.stringify(completed.error ?? completed.waiting_reason));
  assert.equal(completed.result?.project, 7);
  const files = await api.get(`/v1/jobs/${project.id}/files`);
  assert.ok(files.project.some(file => file.path === "main.py"));
  assert.ok(files.outputs.some(file => file.path === "result.json"));
  console.log("A project snapshot ran through the installed host resources and its result was saved.");
  if (process.env.NC_DESKTOP_TEST_ADVANCED === "1") {
    assert.equal((await api.post("/v1/onboard/check", { join_code: invite.join_code })).host_reachable, true);
    await advancedJobs(api, room);
    let guest = await launchExtra("studio-guest-", "Studio Guest");
    try {
      await guest.api.post("/v1/onboard/join", { join_code: invite.join_code, display_name: "Studio guest", share_gpu: false });
      assert.equal((await guest.api.get("/v1/rooms"))[0].id, room.id);
      assert.equal((await api.get("/v1/rooms"))[0].members.length, 2);
      // A member that joined with an early version kept no password. When its session is over it
      // gets back into its own account with its key; a join code must not make a second one.
      const account = (await guest.api.get("/v1/status")).control_plane.last_email;
      await guest.stop();
      const db = new DatabaseSync(join(guest.dir, "agent.db"));
      const forgotten = db.prepare("DELETE FROM settings WHERE key LIKE 'control.credentials.%' OR key IN ('control.session_token', 'control.email', 'control.display_name', 'control.last_email')").run();
      db.close();
      assert.ok(forgotten.changes >= 4, `forgot ${forgotten.changes} settings`);
      guest = await launchExtra("studio-guest-", "Studio Guest", guest.dir);
      assert.equal((await until(() => guest.api.get("/v1/rooms")))[0].id, room.id);
      await guest.api.post("/v1/onboard/join", { join_code: invite.join_code, display_name: "Studio guest", share_gpu: false });
      assert.equal((await guest.api.get("/v1/status")).control_plane.last_email, account);
      assert.equal((await api.get("/v1/rooms"))[0].members.length, 2);
      console.log("A member without its saved sign-in came back to its own account with the computer's key.");
      const passphrase = "isolated fixture backup phrase";
      const { archive } = await api.post("/v1/onboard/backup", { passphrase });
      assert.equal(Buffer.from(archive, "base64").subarray(0, 8).toString(), "NCGROUP1");
      const hostPin = await readFile(join(root, "host", "tls", "pin.txt"), "utf8");
      if (process.env.NC_DESKTOP_TEST_CAPTURE) {
        const capture = spawnSync(process.execPath, ["--experimental-websocket", process.env.NC_DESKTOP_TEST_CAPTURE, root], { stdio: "inherit", windowsHide: true });
        assert.equal(capture.status, 0, "Could not capture the real app UI");
      }
      await api.post("/v1/agent/shutdown");
      await stopped;
      const recovery = await launchExtra("studio-recovery-", "Restored Studio Host");
      try {
        await assert.rejects(recovery.api.post("/v1/onboard/restore", { passphrase: "incorrect fixture phrase", archive }));
        await recovery.api.post("/v1/onboard/restore", { passphrase, archive });
        const [restored] = await recovery.api.get("/v1/rooms");
        assert.equal(restored.id, room.id);
        assert.equal(restored.members.length, 2);
        assert.equal(await readFile(join(recovery.dir, "host", "tls", "pin.txt"), "utf8"), hostPin);
        console.log("Encrypted backup restored both memberships and the original host key on a fresh agent.");
      } finally { await recovery.stop(); }
    } finally { await guest.stop(); }
  }
  ok = true;
} finally {
  if (processA.exitCode === null) {
    try { await api.post("/v1/agent/shutdown"); } catch { processA.kill(); }
    await stopped;
  }
  assert.match(distro, /^ncompute-starter-test-[a-z0-9]{6}$/i);
  const clean = spawnSync("wsl.exe", ["--unregister", distro], { windowsHide: true, stdio: "ignore" });
  console.log(`Test fixture: ${root} (${clean.status === 0 ? "isolated distro removed" : "distro unregister returned " + clean.status})`);
  if (ok) assert.equal(clean.status, 0);
}

async function launchExtra(prefix, name, dir) {
  dir ??= await mkdtemp(join(target, prefix));
  const output = await open(join(dir, "agent.log"), "a");
  const proc = spawn(agentExe, [
    "--data-dir", dir, "--api-port", "0", "--quic-bind", "127.0.0.1:0", "--device-name", name,
    "--host-postgres-bin", toNamespacedPath(resolve(resources, "postgres/bin")),
  ], { windowsHide: true, stdio: ["ignore", output.fd, output.fd] });
  const exited = once(proc, "exit");
  await output.close();
  const client = agent(dir);
  const stop = async () => {
    if (proc.exitCode !== null || proc.signalCode !== null) return;
    try { await client.post("/v1/agent/shutdown"); } catch { proc.kill(); }
    await exited;
  };
  try {
    const deadline = Date.now() + 20000;
    for (;;) {
      try { await client.get("/v1/status"); break; }
      catch (error) { if (Date.now() >= deadline || proc.exitCode !== null) throw error; await sleep(300); }
    }
  } catch (error) {
    await stop();
    throw error;
  }
  return { dir, api: client, stop };
}
