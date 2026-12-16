import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  buildSpec, collectFiles, defaultEntry, describe as describeJob, excluded, fnmatch, type JobView, newLines, packagesFor,
  parseBytes, placement, readable, runtimeFor, safeTarget, shortId, unwrap, UsageError, workspaceRequest,
} from "../src/project";

const SDK = resolve(__dirname, "../../../python/ncompute-sdk/src");
const python = process.env.NC_TEST_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const dirs: string[] = [];
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), "nc-vscode-"));
  dirs.push(d);
  return d;
};
afterAll(() => dirs.forEach((d) => rmSync(d, { recursive: true, force: true })));

/** Run Python with the SDK on its path; the last line of its output as JSON. */
function py(code: string): unknown {
  const r = spawnSync(python, ["-c", code], { env: { ...process.env, PYTHONPATH: SDK }, encoding: "utf8" });
  if (r.status !== 0) throw new Error(r.stderr || String(r.error));
  return JSON.parse(r.stdout.trim().split("\n").at(-1) ?? "null");
}
const hasPython = spawnSync(python, ["--version"]).status === 0;

describe("files", () => {
  it("matches globs as Python's fnmatch does", () => {
    expect(fnmatch("data/train.csv", "data/*", false)).toBe(true);
    expect(fnmatch("model.ckpt", "*.ckpt", false)).toBe(true);
    expect(fnmatch("a1.txt", "a[0-9].txt", false)).toBe(true);
    expect(fnmatch("ab.txt", "a[!b].txt", false)).toBe(false);
    expect(fnmatch("a+b(c).py", "a+b(c).py", false)).toBe(true);
    expect(fnmatch("README.md", "readme.md", true)).toBe(true);
    expect(fnmatch("README.md", "readme.md", false)).toBe(false);
  });

  it("never sends version control, environments, dependencies or secrets", () => {
    for (const p of [".git/config", "venv/x.py", "node_modules/a/index.js", ".env", ".env.local", "keys/id.pem", "sub/__pycache__/a.pyc", "ssh.key"]) {
      expect(excluded(p, []), p).toBe(true);
    }
    for (const p of ["main.py", "src/env.py", "environment.yml"]) expect(excluded(p, []), p).toBe(false);
    expect(excluded("data/big.bin", ["data/*"])).toBe(true);
    expect(excluded("deep/data/x", ["data"])).toBe(true);
  });

  it("collects a folder with portable paths and leaves out what it must", async () => {
    const d = tmp();
    mkdirSync(join(d, "src"));
    mkdirSync(join(d, ".git"));
    writeFileSync(join(d, "main.py"), "print(1)\n");
    writeFileSync(join(d, "src", "util.py"), "x = 1\n");
    writeFileSync(join(d, ".git", "HEAD"), "ref\n");
    writeFileSync(join(d, ".env"), "SECRET=1\n");
    writeFileSync(join(d, "big.ckpt"), "0");
    const { files, skipped } = await collectFiles(d, ["*.ckpt"]);
    expect([...files.keys()].sort()).toEqual(["main.py", "src/util.py"]);
    expect(skipped).toBe(3);
    expect(files.get("main.py")?.toString()).toBe("print(1)\n");
  });

  it("collects one script on its own, and refuses an empty folder or a large file", async () => {
    const d = tmp();
    writeFileSync(join(d, "job.sh"), "echo hi\n");
    const one = await collectFiles(join(d, "job.sh"));
    expect([...one.files.keys()]).toEqual(["job.sh"]);
    const empty = tmp();
    await expect(collectFiles(empty)).rejects.toThrow(UsageError);
    writeFileSync(join(empty, "huge.py"), Buffer.alloc(8 * 1024 * 1024 + 1));
    await expect(collectFiles(empty)).rejects.toThrow(/larger than 8 MiB/);
  });

  it("finds the entry script as the CLI does", () => {
    expect(defaultEntry(["lib/a.py", "train.py", "zz.py"])).toBe("train.py");
    expect(defaultEntry(["Main.py", "x.py"])).toBe("Main.py");
    expect(defaultEntry(["only.mjs", "lib/x.py"])).toBe("only.mjs");
    expect(defaultEntry(["a.py", "b.py"])).toBeNull();
    expect(runtimeFor("x.py")).toBe("python");
    expect(runtimeFor("x.py", true)).toBe("cuda");
    expect(runtimeFor("x.cjs")).toBe("node");
    expect(runtimeFor("x.sh")).toBe("bash");
    expect(() => runtimeFor("x.rb")).toThrow(UsageError);
  });

  it("refuses output paths that would leave the folder", () => {
    const root = tmp();
    expect(safeTarget(root, "a/b.txt")).toBe(join(root, "a", "b.txt"));
    for (const bad of ["../x", "/etc/passwd", "a/../../x", "c:evil", "", "a//b"]) expect(() => safeTarget(root, bad), bad).toThrow(UsageError);
  });

  it("refuses requests larger than the app accepts", () => {
    const files = new Map([["big.bin", Buffer.alloc(12 * 1024 * 1024)]]);
    expect(() => workspaceRequest({}, files, "id")).toThrow(/more than about 11 MiB/);
    const ok = workspaceRequest({ name: "x" }, new Map([["a.py", Buffer.from("print(1)")]]), "rid") as { files: Record<string, string>; request_id: string };
    expect(ok.files["a.py"]).toBe(Buffer.from("print(1)").toString("base64"));
    expect(ok.request_id).toBe("rid");
  });
});

describe("job settings", () => {
  it("reads memory like the SDK", () => {
    expect(parseBytes("2 GiB")).toBe(2 * 1024 ** 3);
    expect(parseBytes("512MiB")).toBe(512 * 1024 ** 2);
    expect(parseBytes("1.5 GB")).toBe(1.5e9);
    expect(parseBytes(1000)).toBe(1000);
    expect(() => parseBytes("lots")).toThrow(UsageError);
  });

  it("takes packages from the folder's requirements.txt or package.json", () => {
    const files = new Map([["requirements.txt", Buffer.from("numpy==2.1.3\r\npandas\r\n")], ["package.json", Buffer.from('{"dependencies":{"ms":"2.1.3"}}')]]);
    expect(packagesFor("python", true, files)).toEqual({ packages: { kind: "python", manifest: "numpy==2.1.3\npandas\n" }, source: "requirements.txt" });
    expect(packagesFor("python", false, files).packages).toBeNull();
    expect(packagesFor("node", true, files).packages).toEqual({ kind: "node", manifest: '{"dependencies":{"ms":"2.1.3"}}' });
    expect(packagesFor("node", true, new Map([["package.json", Buffer.from('{"name":"x"}')]])).packages).toBeNull();
  });

  const group = { id: "g", name: "Lab", devices: [{ id: "d1", name: "Desk" }, { id: "d2", name: "Laptop" }, { id: "d3", name: "Old", revoked: true }] };

  it("places a job on the computers named", () => {
    expect(placement(group, [])).toEqual({ prefer_device: null, avoid_devices: [], pin_device: null });
    expect(placement(group, ["desk"])).toEqual({ prefer_device: null, only_devices: ["d1"], pin_device: "d1", avoid_devices: ["d2"] });
    expect(placement(group, ["Desk", "d2"]).pin_device).toBeNull();
    expect(() => placement(group, ["old"])).toThrow(/No computer named "old" in Lab. Its computers: Desk, Laptop/);
    const twins = { id: "g", name: "Lab", devices: [{ id: "d1", name: "Desk" }, { id: "d2", name: "DESK", online: true }] };
    expect(() => placement(twins, ["desk"])).toThrow(/More than one computer named "desk" in Lab. Use the id of the one you mean: d1 \(offline\), d2 \(online\)/);
    expect(placement(twins, ["d2"]).only_devices).toEqual(["d2"]);
  });

  it.skipIf(!hasPython)("builds the same job settings as `ncompute run`", () => {
    for (const [entry, runtime] of [["train.py", "python"], ["job.sh", "bash"], ["app.mjs", "node"]] as const) {
      const ts = buildSpec({ name: "proj", entry, runtime, args: ["--x", "1"], cpu: 2, memory: "3 GiB", env: { A: "1" }, placement: placement(group, ["Desk"]), packages: { kind: "python", manifest: "x\n" } });
      const fromPy = py(`
import json
from ncompute.cli import build_spec
from ncompute.remoting import placement
group = json.loads(${JSON.stringify(JSON.stringify(group))})
print(json.dumps(build_spec(name="proj", entry="${entry}", runtime="${runtime}", args=["--x", "1"], cpu=2, memory="3 GiB", gpu=None,
    retries=2, env={"A": "1"}, placement_=placement(group, ["Desk"]), estimate_s=None, packages={"kind": "python", "manifest": "x\\n"})))`) as Record<string, unknown>;
      // Only the estimate's class says where the job came from.
      expect({ ...ts, estimate: { ...(ts.estimate as object), class: "" } }).toEqual({ ...fromPy, estimate: { ...(fromPy.estimate as object), class: "" } });
    }
  });
});

describe("the state line", () => {
  it("says that files are being copied before the program starts", () => {
    const job = { id: "1", name: "m", state: "RUNNING", lease_holder_name: "Desk", waiting_reason: "Copying model: 1.2 GB of 3.1 GB (38%)" } as JobView;
    expect(describeJob(job)).toBe("Copying model to Desk: 1.2 GB of 3.1 GB (38%)");
    expect(describeJob(job, false)).toBe("Copying model to Desk");
    expect(describeJob({ ...job, waiting_reason: null })).toBe("Running on Desk");
  });
});

describe("short job IDs", () => {
  it("tells apart jobs started in the same minute, like ncompute jobs", () => {
    const a = "01a2609c-6f1e-7a10-8c3d-5b2e9f0a1c44";
    const b = "01a2609c-7a02-7c55-9e01-d4c3b2a19f87";
    expect([shortId(a), shortId(b)]).toEqual(["9f0a1c44", "b2a19f87"]);
    if (hasPython) expect(py(`import json; from ncompute import cli; print(json.dumps(cli.short_id("${a}")))`)).toBe(shortId(a));
  });
});

describe("the job's log", () => {
  it("shows only the lines not shown yet", () => {
    expect(newLines([], ["a", "b"])).toEqual(["a", "b"]);
    expect(newLines(["a", "b"], ["a", "b", "c"])).toEqual(["c"]);
    expect(newLines(["a", "b", "c"], ["b", "c", "d", "e"])).toEqual(["d", "e"]);
    expect(newLines(["x"], ["y"])).toEqual(["y"]);
    expect(newLines(["a", "b"], ["a", "b"])).toEqual([]);
  });

  it("hides the SDK's events but shows its log messages", () => {
    expect(readable("[stderr] oops")).toBe("oops");
    expect(readable('[event] {"event":"progress","fraction":0.5}')).toBeNull();
    expect(readable('[event] {"event":"metric","values":{"loss":1}}')).toBeNull();
    expect(readable('[event] {"event":"log","message":"hello"}')).toBe("hello");
    expect(readable("plain")).toBe("plain");
  });

  const job = (o: Partial<JobView>): JobView => ({ id: "j", name: "n", state: "RUNNING", spec: {}, ...o });
  it("describes a job as the CLI does", () => {
    expect(describeJob(job({ lease_holder_name: "Desk", progress: { fraction: 0.42 } }))).toBe("Running on Desk (42%)");
    expect(describeJob(job({ state: "PENDING", waiting_reason: "No computer has room" }))).toBe("Waiting: No computer has room");
    expect(describeJob(job({ state: "SUCCEEDED", executions: [{ device_name: "Laptop" }] }))).toBe("Succeeded on Laptop");
    expect(describeJob(job({ state: "FAILED", error: "exited with code 1" }))).toBe("Failed: exited with code 1");
    expect(describeJob(job({ state: "CANCELLED", executions: [{ device_name: "Laptop" }] }))).toBe("Cancelled");
    expect(describeJob(job({ stopping: true }))).toBe("Stopping…");
    expect(unwrap({ value: 3 })).toBe(3);
    expect(unwrap({ value: 3, other: 1 })).toEqual({ value: 3, other: 1 });
  });
});
