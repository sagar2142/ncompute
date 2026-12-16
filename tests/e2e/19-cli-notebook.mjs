// Scenario 19 (the `ncompute` command and the %%ncompute notebook magic): both drive agent A's
// local API, and the control plane runs the work in the agents' sandboxes:
//   a) `ncompute run` on a project folder, kept on B by name: a module of the folder is
//      imported, a data file of the folder is read, script arguments after `--` arrive, the
//      printed lines and the result come back, and an output file is saved locally (-o);
//   b) `ncompute run` on a Node.js script and on a Bash script;
//   c) `ncompute jobs`, `logs last`, `result <short id>` and `show` find the jobs just run;
//   d) a script that raises: exit code 1 and the exception named;
//   e) notebook cells (a real IPython shell when IPython is installed, else the magic's own
//      entry point): --in variables go along, the last line's value comes back into --out, and
//      a cell that raises is reported with the cell's own line.
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { A_DIR, agent, B_DIR, B_NAME, B_REMOTE, REPO, shareForTest, sleep, waitSchedulable } from "./agent.mjs";

const A = agent(A_DIR);
const B = agent(B_DIR);
const room = (await A.get("/v1/rooms"))[0];
const bId = room.devices.find((d) => d.name === B_NAME).id;
// A group of real computers can hold two entries with one name (a laptop that joined again).
const bRef = B_REMOTE ? bId : B_NAME;
const aDev = room.devices.find((d) => d.name !== B_NAME && d.name !== "agent-c");

for (const api of [A, B]) {
  await shareForTest(api);
  const p = await api.get("/v1/sharing");
  if (p.workloads) {
    await api.put("/v1/sharing", {
      ...p,
      workloads: { ...p.workloads, allowed_images: ["ncompute/worker-python:*", "ncompute/worker-pytorch:*", "ncompute/worker-node:*"] },
    });
  }
}
await sleep(7000);
await waitSchedulable(A, aDev.name);
await waitSchedulable(B, B_NAME);

let ok = true;
const check = (cond, msg) => {
  console.log(`${cond ? "VERIFIED" : "FAILED"}: ${msg}`);
  ok &&= !!cond;
};
const python = process.env.NC_E2E_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const sdk = join(REPO, "python", "ncompute-sdk", "src");
const env = {
  ...process.env,
  NC_AGENT_ENDPOINT: join(A_DIR, "agent.json"),
  PYTHONPATH: sdk,
  PYTHONIOENCODING: "utf-8",
};
/** `ncompute CMD --group … ARGS…` as a user types it (python -m ncompute is the same entry point). */
const run = (cmd, ...args) => {
  const r = spawnSync(python, ["-m", "ncompute", cmd, "--group", room.name, ...args], { env, encoding: "utf8", timeout: 600000 });
  return { code: r.status, out: r.stdout ?? "", err: (r.stderr ?? "") + (r.error ? String(r.error) : "") };
};
const show = (r) => console.log(`  exit ${r.code}\n  stdout: ${r.out.trim().replaceAll("\n", "\n          ")}\n  stderr: ${r.err.trim().replaceAll("\n", "\n          ")}`);
const lastJob = async () => (await A.get(`/v1/rooms/${room.id}/job-history?limit=1`))[0];
const ranOn = (job) => job.executions.find((e) => e.state === "SUCCEEDED")?.device_name ?? job.executions.at(-1)?.device_name;

const dir = mkdtempSync(join(tmpdir(), "nc-cli-"));
try {
  // ── a) a project folder on B, with arguments, a module, a data file and an output file ──
  console.log(`\na) ncompute run ./project --on ${B_NAME} -- 12 --label demo`);
  const project = join(dir, "project");
  mkdirSync(join(project, "lib"), { recursive: true });
  mkdirSync(join(project, "data"), { recursive: true });
  writeFileSync(join(project, "lib", "__init__.py"), "");
  writeFileSync(join(project, "lib", "stats.py"), "def mean(xs):\n    return sum(xs) / len(xs)\n");
  writeFileSync(join(project, "data", "values.csv"), "3\n5\n10\n");
  writeFileSync(join(project, ".env"), "SECRET=never-sent\n");
  writeFileSync(join(project, "main.py"), [
    "import argparse, os, ncompute",
    "from lib.stats import mean",
    "p = argparse.ArgumentParser()",
    "p.add_argument('n', type=int)",
    "p.add_argument('--label')",
    "a = p.parse_args()",
    "here = os.path.dirname(os.path.abspath(__file__))",
    "values = [int(v) for v in open(os.path.join(here, 'data', 'values.csv')).read().split()]",
    "print(f'{a.label}: n={a.n} mean={mean(values)}')",
    "print('env file present:', os.path.exists(os.path.join(here, '.env')))",
    "os.makedirs('report', exist_ok=True)",
    "open('report/summary.txt', 'w').write(f'{a.label} {a.n * 2}')",
    "ncompute.result({'double': a.n * 2, 'mean': mean(values)})",
  ].join("\n"));
  const saved = join(dir, "saved");
  let r = run("run", project, "--on", bRef, "--cpu", "0.5", "--memory", "256 MiB", "--retries", "0", "-o", saved, "--", "12", "--label", "demo");
  show(r);
  let job = await A.get(`/v1/jobs/${(await lastJob()).id}`);
  check(r.code === 0, "ncompute run exited 0");
  check(r.out.includes("demo: n=12 mean=6.0"), "the project's module and data file were used, and the arguments arrived");
  check(r.out.includes("env file present: False"), "the .env file was left out of the folder");
  check(/"double": 24/.test(r.out), "the result was printed");
  let summary = "";
  try { summary = readFileSync(join(saved, "report", "summary.txt"), "utf8"); } catch { /* checked below */ }
  check(summary === "demo 24", `the output file came back with -o (${JSON.stringify(summary)})`);
  check(ranOn(job) === B_NAME && job.spec.placement.only_devices?.[0] === bId, `it ran on ${B_NAME}, chosen by ${B_REMOTE ? "id" : "name"} (${ranOn(job)})`);
  check(job.spec.project?.entry === "main.py" && JSON.stringify(job.spec.command) === '["12","--label","demo"]', "main.py was the entry and the arguments were its command line");

  // ── b) Node.js and Bash scripts ─────────────────────────────────────────────────────
  console.log("\nb) ncompute run hello.mjs / job.sh");
  writeFileSync(join(dir, "hello.mjs"), [
    "import { writeFileSync } from 'node:fs';",
    "const n = Number(process.argv[2]);",
    "console.log(`node says ${n * n}`);",
    "writeFileSync('result.json', JSON.stringify({ square: n * n }));",
  ].join("\n"));
  r = run("run", join(dir, "hello.mjs"), "--cpu", "0.5", "--memory", "256 MiB", "--", "9");
  show(r);
  job = await A.get(`/v1/jobs/${(await lastJob()).id}`);
  check(r.code === 0 && r.out.includes("node says 81") && /"square": 81/.test(r.out), "the Node.js script ran with its argument and returned its result");
  check(job.spec.image === "ncompute/worker-node:26", "it ran in the Node.js environment");
  writeFileSync(join(dir, "job.sh"), 'echo "bash got $# arguments: $*"\nprintf \'{"words": %s}\' "$#" > result.json\n');
  r = run("run", join(dir, "job.sh"), "--cpu", "0.5", "--memory", "256 MiB", "--", "x", "y", "z");
  show(r);
  check(r.code === 0 && r.out.includes("bash got 3 arguments: x y z") && /"words": 3/.test(r.out), "the Bash script ran with its arguments");

  // ── c) finding jobs again ───────────────────────────────────────────────────────────
  console.log("\nc) ncompute jobs / logs / result / show");
  const newest = await lastJob();
  r = run("jobs", "-n", "3");
  show(r);
  // Listed by their short ID: the last 8 hex digits (UUIDv7 IDs start with the time, so their
  // first characters are the same for jobs started in the same minute).
  check(r.code === 0 && r.out.split("\n")[1]?.startsWith(newest.id.replaceAll("-", "").slice(-8)) && r.out.includes("job"), "ncompute jobs lists the newest job first");
  r = run("logs", "last");
  check(r.code === 0 && r.out.includes("bash got 3 arguments"), "ncompute logs last shows its log");
  r = run("result", newest.id.slice(0, 6));
  check(r.code === 0 && JSON.parse(r.out).words === 3, "ncompute result finds a job by the start of its ID");
  r = run("show", "last");
  check(r.code === 0 && /State:\s+Succeeded on /.test(r.out), "ncompute show describes it");

  // ── d) a failure ────────────────────────────────────────────────────────────────────
  console.log("\nd) ncompute run fails.py");
  writeFileSync(join(dir, "fails.py"), "print('dividing')\nprint(1 / 0)\n");
  r = run("run", join(dir, "fails.py"), "--cpu", "0.5", "--memory", "256 MiB", "--retries", "0");
  show(r);
  check(r.code === 1 && r.out.includes("dividing") && /Failed: ZeroDivisionError: division by zero/.test(r.err), "a failure exits 1 and names the exception");

  // ── e) notebook cells ───────────────────────────────────────────────────────────────
  console.log("\ne) %%ncompute cells");
  const notebook = join(dir, "notebook.py");
  writeFileSync(notebook, `import json, sys
from ncompute import cli
cli.POLL_SECONDS = 0.5
group = ${JSON.stringify(room.name)}
cells = [
    ("--in limit words --out answer --on ${bRef} --memory '256 MiB'",
     "primes = [n for n in range(2, limit) if all(n % d for d in range(2, n))]\\nprint('found', len(primes))\\n{'primes': len(primes), 'longest': max(words, key=len)}"),
    ("--memory '256 MiB'", "x = 1\\ny = 0\\nx / y"),
]
out = {}
try:
    from IPython.core.interactiveshell import InteractiveShell
except ImportError:
    InteractiveShell = None
if InteractiveShell is not None:
    shell = InteractiveShell.instance()
    shell.user_ns.update(limit=50, words=["a", "ccc", "bb"])
    shell.run_line_magic("load_ext", "ncompute.jupyter")
    first = shell.run_cell(f"%%ncompute --group '{group}' " + cells[0][0] + "\\n" + cells[0][1])
    out["answer"] = shell.user_ns.get("answer")
    second = shell.run_cell(f"%%ncompute --group '{group}' " + cells[1][0] + "\\n" + cells[1][1])
    out["error"] = repr(second.error_in_exec)
    out["logs"] = getattr(second.error_in_exec, "logs", [])
    out["ipython"] = True
else:
    from ncompute.jupyter import run_cell
    from ncompute.remoting import RemoteError
    ns = {"limit": 50, "words": ["a", "ccc", "bb"]}
    run_cell(f"--group '{group}' " + cells[0][0], cells[0][1], ns)
    out["answer"] = ns.get("answer")
    try:
        run_cell(f"--group '{group}' " + cells[1][0], cells[1][1], ns)
    except RemoteError as e:
        out["error"], out["logs"] = str(e), e.logs
    out["ipython"] = False
print("RESULT " + json.dumps(out))
`);
  const nb = spawnSync(python, [notebook], { env, encoding: "utf8", timeout: 600000 });
  const line = nb.stdout?.split("\n").find((l) => l.startsWith("RESULT "));
  if (!line) {
    console.log(nb.stdout, nb.stderr, nb.error ?? "");
    check(false, `the notebook program ran (exit ${nb.status})`);
  } else {
    const out = JSON.parse(line.slice(7));
    console.log(`  ${out.ipython ? "IPython shell" : "run_cell"}: answer = ${JSON.stringify(out.answer)}; error = ${out.error}`);
    check(out.answer?.primes === 15 && out.answer?.longest === "ccc", "the cell used the --in variables and its value came back into --out");
    check(nb.stdout.includes("found 15"), "the cell's print appeared while it ran");
    check(/ZeroDivisionError: division by zero/.test(out.error ?? ""), "a cell that raises is reported with the exception");
    check(out.logs.some((l) => l.includes('File "<cell>", line 3')), "the traceback points at the cell's own line");
    const cellJobs = (await A.get(`/v1/rooms/${room.id}/job-history?limit=2`)).map((j) => j.name);
    check(cellJobs.every((n) => n === "notebook-cell"), "the cells ran as jobs named notebook-cell");
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}

if (!ok) process.exit(1);
