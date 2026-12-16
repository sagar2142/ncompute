// Scenario 21 — package environments (ADR-0029): a group installs a job's packages once and
// its computers share them peer-to-peer.
//
// A allows package installs; B does not. Jobs pinned to B list packages:
//   a) Python (`tabulate` 0.9.0): the control plane creates an installing job, which only A may
//      run (pip through A's egress proxy, PyPI's hosts only). The job waits for it, then runs on
//      B with the environment fetched from A, mounted read-only at /nc/in/env.
//   b) The same packages written differently (comments, blank lines), on A: the same
//      environment, no second install, no wait.
//   c) Node.js (`ms@2.1.3`): npm (fetched by the installing job, checked against its SHA-512)
//      installs it on A; the job on B uses it through both `import` and `require`.
//   d) A package that does not exist: the installing job fails and the job that needs it fails
//      with the reason, instead of waiting forever.
//   e) A package that comes only as C++ source (`annoy`): A fetches a compiler from PyPI, builds
//      it, and B uses the result.
// Needs Internet access from this computer's Docker (pypi.org, files.pythonhosted.org,
// registry.npmjs.org).
import { A_DIR, agent, B_DIR, B_NAME, follow, shareForTest, sleep, spec, waitSchedulable } from "./agent.mjs";

const NODE_IMAGE = "ncompute/worker-node:26";
const IMAGES = ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"];

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const aDev = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c");
const bId = room.devices.find((d) => d.name === B_NAME).id;

async function setInstalls(api, on) {
  const p = await api.get("/v1/sharing");
  await api.put("/v1/sharing", { ...p, workloads: { ...p.workloads, allowed_images: IMAGES, allow_package_installs: on } });
}

// Part of both package lists (a Python version that never existed is excluded, and the
// package.json has its own version), so a group that ran this before installs them again.
const unique = 1000 + (Date.now() % 1_000_000_000);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const submit = (s) => A.post(`/v1/rooms/${room.id}/jobs`, s);
const pinned = (id) => ({ prefer_device: null, avoid_devices: [], pin_device: id });
const ranOn = (job) => job.executions.find((e) => e.state === "SUCCEEDED")?.device_name ?? job.executions.at(-1)?.device_name;
const installJobs = async () => (await A.get(`/v1/rooms/${room.id}/jobs?limit=200`)).filter((j) => j.spec.installs);

/** Follow a job, noting every waiting reason it shows. */
async function run(job, timeoutMs = 420000) {
  const reasons = [];
  const done = await follow(A, job.id, {
    timeoutMs,
    onTick: (j) => {
      if (j.waiting_reason && reasons.at(-1) !== j.waiting_reason) reasons.push(j.waiting_reason);
    },
  });
  return { done, reasons };
}

try {
  for (const api of [A, B]) await shareForTest(api);
  await setInstalls(A, true);
  await setInstalls(B, false);
  await sleep(7000);
  await waitSchedulable(A, aDev.name);
  await waitSchedulable(B, B_NAME);
  const before = (await installJobs()).length;

  console.log("— a) Python packages, job on B, installing allowed only on A");
  const pyScript = [
    "import os, ncompute, tabulate",
    "table = tabulate.tabulate([['a', 1], ['b', 22]], headers=['k', 'v'], tablefmt='github')",
    "print(table)",
    "ncompute.result({'table': table, 'module': tabulate.__file__, 'version': tabulate.__version__,",
    "                 'env_writable': os.access(os.path.dirname(tabulate.__file__), os.W_OK)})",
  ].join("\n");
  const first = await submit(spec("uses-tabulate", pyScript, {
    placement: pinned(bId),
    packages: { kind: "python", manifest: `tabulate>=0.9.0,<0.10,!=0.8.${unique}\n` },
  }));
  const a = await run(first);
  for (const r of a.reasons) console.log(`  waited: ${r}`);
  check(a.done.state === "SUCCEEDED" && ranOn(a.done) === B_NAME, `the job ran on ${B_NAME} (${a.done.state} on ${ranOn(a.done)}${a.done.error ? `: ${a.done.error}` : ""})`);
  check(a.reasons.some((r) => /^(Installing|Waiting for) its Python packages \(tabulate\)/.test(r)), "it waited for its packages to be installed, and said so");
  check(a.done.result?.version === "0.9.0" && a.done.result?.module?.startsWith("/nc/in/env/"), `tabulate ${a.done.result?.version} came from the environment (${a.done.result?.module})`);
  check(a.done.result?.table?.split("\n").length === 4 && a.done.result.table.includes("| b"), "the package works");
  check(a.done.result?.env_writable === false, "the environment is mounted read-only");
  await sleep(3000);
  const envA = (await A.get(`/v1/jobs/${first.id}`)).environment;
  console.log(`  environment: ${JSON.stringify(envA)}`);
  const pyInstall = envA?.install_job ? await A.get(`/v1/jobs/${envA.install_job}`) : null;
  check(pyInstall?.spec.installs === "python" && pyInstall.state === "SUCCEEDED" && ranOn(pyInstall) === aDev.name,
    `the install ran once, on ${aDev.name}, the computer that allows it (${pyInstall?.state} on ${pyInstall && ranOn(pyInstall)})`);
  check((pyInstall?.result?.packages ?? []).includes("tabulate-0.9.0"), `pip installed ${JSON.stringify(pyInstall?.result?.packages)}`);
  check(envA?.state === "ready" && envA.holders >= 2, `${envA?.holders} computers hold the environment: ${B_NAME} fetched it from ${aDev.name}`);

  console.log("— b) the same packages written differently, job on A");
  const second = await submit(spec("uses-tabulate-again", pyScript, {
    placement: pinned(aDev.id),
    packages: { kind: "python", manifest: `# tables\r\n\r\ntabulate>=0.9.0,<0.10,!=0.8.${unique}   # bounded\r\n` },
  }));
  const b = await run(second, 180000);
  check(b.done.state === "SUCCEEDED" && b.done.result?.version === "0.9.0", `it ran with the same packages (${b.done.state})`);
  check((await A.get(`/v1/jobs/${second.id}`)).environment?.install_job === envA?.install_job, "it used the same environment");
  check(!b.reasons.some((r) => /packages/.test(r)), "it did not wait for packages");

  console.log("— c) Node.js packages, job on B");
  const nodeScript = [
    'import ms from "ms";',
    'import { createRequire } from "node:module";',
    'import { writeFileSync } from "node:fs";',
    "const require = createRequire(import.meta.url);",
    'const viaRequire = require("ms");',
    'writeFileSync("/nc/out/result.json", JSON.stringify({ esm: ms("2 days"), cjs: viaRequire(60000), version: require("ms/package.json").version }));',
  ].join("\n");
  const third = await submit(spec("uses-ms", "", {
    image: NODE_IMAGE,
    command: ["node", "/nc/in/main.mjs"],
    inline_files: { "main.mjs": nodeScript },
    placement: pinned(bId),
    packages: { kind: "node", manifest: JSON.stringify({ private: true, version: `0.0.${unique}`, dependencies: { ms: "2.1.3" } }, null, 2) + "\n" },
  }));
  const c = await run(third);
  for (const r of c.reasons) console.log(`  waited: ${r}`);
  check(c.done.state === "SUCCEEDED" && ranOn(c.done) === B_NAME, `the job ran on ${B_NAME} (${c.done.state}${c.done.error ? `: ${c.done.error}` : ""})`);
  check(c.done.result?.esm === 172800000 && c.done.result?.cjs === "1m" && c.done.result?.version === "2.1.3",
    `ms ${c.done.result?.version} works through import and require (${JSON.stringify(c.done.result)})`);
  const envC = (await A.get(`/v1/jobs/${third.id}`)).environment;
  const nodeInstall = envC?.install_job ? await A.get(`/v1/jobs/${envC.install_job}`) : null;
  check(nodeInstall?.spec.installs === "node" && ranOn(nodeInstall) === aDev.name, `npm ran on ${aDev.name}`);
  check(nodeInstall?.log_tail?.some((l) => l.includes("fetching npm")), "the installing job fetched npm (the image has none)");

  console.log("— d) a package that does not exist");
  const fourth = await submit(spec("uses-nothing", "print('unreachable')", {
    placement: pinned(bId),
    packages: { kind: "python", manifest: "ncompute-e2e-no-such-package-3f9a\n" },
  }));
  const d = await run(fourth, 300000);
  console.log(`  ${d.done.state}: ${d.done.error}`);
  check(d.done.state === "FAILED" && /could not be installed/.test(d.done.error ?? ""), "the job failed with the reason");
  check(d.done.executions.length === 0, "it never ran");

  console.log("— e) a package that has to be compiled, job on B");
  const cppScript = [
    "import ncompute, annoy",
    "t = annoy.AnnoyIndex(2, 'euclidean')",
    "for i in range(100): t.add_item(i, [i, 0])",
    "t.build(5)",
    "ncompute.result({'nearest': t.get_nns_by_vector([41.9, 0], 2), 'module': annoy.__file__})",
  ].join("\n");
  const fifth = await submit(spec("uses-annoy", cppScript, {
    placement: pinned(bId),
    packages: { kind: "python", manifest: `annoy==1.17.3,!=0.8.${unique}\n` },
  }));
  const e = await run(fifth, 900000);
  check(e.done.state === "SUCCEEDED" && ranOn(e.done) === B_NAME, `the job ran on ${B_NAME} (${e.done.state}${e.done.error ? `: ${e.done.error}` : ""})`);
  check(JSON.stringify(e.done.result?.nearest) === "[42,41]", `the compiled package works (${JSON.stringify(e.done.result)})`);
  const envE = (await A.get(`/v1/jobs/${fifth.id}`)).environment;
  const cppInstall = envE?.install_job ? await A.get(`/v1/jobs/${envE.install_job}`) : null;
  check(cppInstall?.log_tail?.some((l) => l.includes("fetching a C and C++ compiler")), "the installing job fetched a compiler (the image has none)");
  check((cppInstall?.result?.packages ?? []).join() === "annoy-1.17.3", `only the package was published, not the compiler (${JSON.stringify(cppInstall?.result?.packages)}, ${Math.round((cppInstall?.result?.bytes ?? 0) / 1024)} KiB)`);

  const after = (await installJobs()).length;
  check(after - before === 4, `${after - before} installing jobs for 4 different package lists`);
} finally {
  await setInstalls(A, false).catch(() => {});
}

console.log(ok ? "\nall verified" : "\nSOME CHECKS FAILED");
process.exit(ok ? 0 : 1);
