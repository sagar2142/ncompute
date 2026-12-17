// Run the system-test scenarios in order against a running environment (scripts/e2e-up.ps1
// or scripts/e2e-up.sh), pass 05's reference result to the scenarios that compare against
// it, and print a summary. Exit code 1 if any scenario failed.
//
//   node tests/e2e/run-all.mjs                 all scenarios
//   NC_E2E_ONLY=05,06 node tests/e2e/run-all.mjs
//   NC_E2E_SKIP=10 node tests/e2e/run-all.mjs   (10 needs both agents HEALTHY: not on battery)
//
// Two devices (NC_E2E_B_REMOTE=1): scenarios that need B's local API are skipped.
// A scenario fails if it exits non-zero or prints a failure marker (MISMATCH, FAILED, ...).
// 02–04 are observational (they print timings); they fail only by throwing.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { agent, A_DIR, B_DIR, B_REMOTE, controlPlane, holdSteady, restartB } from "./agent.mjs";

const REBALANCER = "--rebalance-interval-s 3 --throttle-sustain-s 15 --migration-budget-min-per-hour 10";
const BASE_CP_ARGS = process.env.NC_E2E_CP_ARGS ?? "--lease-ttl-s 15 --lease-grace-s 5";
const ENGINE = fileURLToPath(new URL("../../apps/desktop/src-tauri/resources/engine/engine-rootfs.tar.gz", import.meta.url));
const SCENARIOS = [
  { file: "01-remote-run.mjs" },
  // Before 02 and 07 restart agent B: a holder answers a peer's link probe once per 15 min, so
  // a restarted B could not measure its link to A again within this scenario's 60 s.
  { file: "12-links.mjs" , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "02-device-failure.mjs" , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "03-revocation-cancel-pressure.mjs" , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "04-control-plane-outage.mjs" , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "05-migration.mjs" },
  { file: "06-migration-ondemand.mjs", ref: true },
  { file: "07-failure-recovery-from-checkpoint.mjs", ref: true , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "08-failover-fresh-device.mjs", ref: true },
  { file: "09-migration-rollback.mjs", ref: true , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "10-auto-migration.mjs", ref: true, cpArgs: `${BASE_CP_ARGS} ${REBALANCER}` },
  { file: "11-drain.mjs", ref: true },
  { file: "13-partition.mjs" , needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
  { file: "14-cp-restart-migration.mjs", ref: true },
  { file: "15-distributed-map.mjs" },
  { file: "16-gpu-migration.mjs", needs: () => process.env.NC_E2E_GPU === "1" || "set NC_E2E_GPU=1 (needs an NVIDIA GPU and the CUDA image)" },
  { file: "17-objects.mjs" },
  { file: "18-workspace-jobs.mjs" },
  { file: "19-cli-notebook.mjs" },
  { file: "20-fair-share.mjs", ref: true, cpArgs: `${BASE_CP_ARGS} --preempt-after-s 5 --preempt-min-run-s 10` },
  { file: "21-packages.mjs" },
  { file: "22-pipelines.mjs" },
  { file: "23-metrics-early-stop.mjs" },
  { file: "24-services.mjs" },
  // On a fresh group these download and install large package environments first (transformers,
  // JupyterLab): one to two minutes on a good connection, longer on a slow one.
  { file: "25-shared-model.mjs", timeoutS: 2400 },
  { file: "26-notebook.mjs", timeoutS: 2400 },
  { file: "27-health-stop-comes-back.mjs" },
  { file: "28-training-rounds.mjs", needs: () => process.env.NC_E2E_GPU === "1" || "set NC_E2E_GPU=1 (needs an NVIDIA GPU and the CUDA image)" },
  { file: "29-images-from-a-peer.mjs", needs: () => (process.platform === "win32" && existsSync(ENGINE)) || "needs Windows and the app's engine (scripts/build-engine.ps1)" },
  { file: "30-images-from-the-release-page.mjs", needs: () => (process.platform === "win32" && existsSync(ENGINE)) || "needs Windows and the app's engine (scripts/build-engine.ps1)" },
  { file: "31-teach-a-model.mjs", timeoutS: 2400 },
  { file: "32-teach-on-two-computers.mjs", timeoutS: 2400, needs: () => !B_REMOTE || "needs B's local API (B is another computer; see the two-device runbook)" },
];
const FAILURE = /MISMATCH|unexpected outcome|did not resume|dead device was re-granted|NOT VERIFIED|NOT EXERCISED|NOT automatic|^FAILED/m;

const pick = (env) => (process.env[env] ?? "").split(",").map((s) => s.trim()).filter(Boolean);
const only = pick("NC_E2E_ONLY");
const skip = pick("NC_E2E_SKIP");
const selected = SCENARIOS.filter((s) => {
  const n = s.file.slice(0, 2);
  return (only.length === 0 || only.includes(n)) && !skip.includes(n);
});

/**
 * Scenarios 02 and 07 kill agent B on purpose (and one that fails may leave it down): start it
 * again before the next scenario, which expects both agents.
 */
async function ensureB() {
  if (B_REMOTE) return;
  try {
    await agent(B_DIR).get("/v1/status");
  } catch {
    console.log("agent B is down (a scenario stopped it): starting it again");
    await restartB();
  }
}

async function restartControlPlane(args) {
  controlPlane.stop();
  await controlPlane.waitDown(agent(A_DIR));
  controlPlane.args = args.split(" ").filter(Boolean);
  controlPlane.start();
  await controlPlane.waitUp(agent(A_DIR));
}

/** A scenario that waits on something that never happens is stopped, so the rest still run. */
const SCENARIO_TIMEOUT_S = Number(process.env.NC_E2E_SCENARIO_TIMEOUT_S ?? 1200);

function run(file, args, env, limitS) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [fileURLToPath(new URL(file, import.meta.url)), ...args], {
      env: { ...process.env, ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    const tee = (d) => {
      out += d;
      process.stdout.write(d);
    };
    child.stdout.on("data", tee);
    child.stderr.on("data", tee);
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      tee(`FAILED: no result after ${limitS} s (NC_E2E_SCENARIO_TIMEOUT_S); stopped\n`);
      child.kill("SIGKILL");
    }, limitS * 1000);
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({ code: timedOut ? "timeout" : code, out });
    });
  });
}

let ref = process.env.NC_E2E_REF ?? null; // "<digest>,<loss>"
const results = [];
for (const s of selected) {
  const t0 = Date.now();
  console.log(`\n═══ ${s.file}`);
  const unmet = s.needs?.();
  if (typeof unmet === "string") {
    results.push({ file: s.file, verdict: "skipped", why: unmet });
    continue;
  }
  if (s.ref && !ref) {
    results.push({ file: s.file, verdict: "skipped", why: "no reference result (run 05 first or set NC_E2E_REF)" });
    continue;
  }
  await ensureB();
  // A scenario's injected fault is cleared by the scenario itself, but one that failed or was
  // stopped may leave it: go back to the steady reading (NC_E2E_STEADY_*) between scenarios.
  await holdSteady(agent(A_DIR));
  if (!B_REMOTE) await holdSteady(agent(B_DIR));
  if (s.cpArgs) await restartControlPlane(s.cpArgs);
  const limitS = Math.max(SCENARIO_TIMEOUT_S, s.timeoutS ?? 0);
  const { code, out } = await run(s.file, s.ref ? [ref] : [], s.cpArgs ? { NC_E2E_CP_ARGS: s.cpArgs } : {}, limitS);
  if (s.cpArgs) await restartControlPlane(BASE_CP_ARGS);
  if (s.file.startsWith("05")) {
    const m = out.match(/reference result: (\{.*\})/);
    if (m) {
      const r = JSON.parse(m[1]);
      ref = `${r.model_digest},${r.final_loss}`;
    }
  }
  const failed = code !== 0 || FAILURE.test(out);
  results.push({ file: s.file, verdict: failed ? "FAILED" : "passed", why: code === "timeout" ? `timed out after ${limitS} s` : code !== 0 ? `exit ${code}` : "", s: (Date.now() - t0) / 1000 });
}

console.log("\n═══ summary");
for (const r of results) {
  console.log(`  ${r.verdict.padEnd(8)} ${r.file}${r.s ? ` (${r.s.toFixed(0)} s)` : ""}${r.why ? ` — ${r.why}` : ""}`);
}
if (ref) console.log(`  reference: ${ref}`);
process.exit(results.some((r) => r.verdict === "FAILED") ? 1 : 0);
