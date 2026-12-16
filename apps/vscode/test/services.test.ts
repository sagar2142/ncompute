import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { placement } from "../src/project";
import { modelNeeds, modelRequest, notebookSpec, serviceKind, serviceUrl, validModelId } from "../src/services";

const SDK = resolve(__dirname, "../../../python/ncompute-sdk/src");
const python = process.env.NC_TEST_PYTHON ?? (process.platform === "win32" ? "python" : "python3");
const hasPython = spawnSync(python, ["--version"]).status === 0;
const L = { notebook: "NOTEBOOK", serveModel: "SERVE", fetchModel: "FETCH" };
const anywhere = placement({ id: "g", name: "Lab" }, []);

function py(code: string): unknown {
  const r = spawnSync(python, ["-c", code], { env: { ...process.env, PYTHONPATH: SDK }, encoding: "utf8" });
  if (r.status !== 0) throw new Error(r.stderr || String(r.error));
  return JSON.parse(r.stdout.trim().split("\n").at(-1) ?? "null");
}

describe("services", () => {
  it("starts a notebook for you only, with a fresh token", () => {
    const a = notebookSpec(L, { gpu: false, cpu: 2, memory: "4 GiB", placement: anywhere, packages: ["pandas"] });
    const b = notebookSpec(L, { gpu: false, cpu: 2, memory: "4 GiB", placement: anywhere });
    const env = a.env as Record<string, string>;
    expect(env.NC_NOTEBOOK_TOKEN).toMatch(/^[0-9a-f]{48}$/);
    expect(env.NC_NOTEBOOK_TOKEN).not.toBe((b.env as Record<string, string>).NC_NOTEBOOK_TOKEN);
    expect(a.service).toEqual({ port: 8888, share: "me" });
    expect(a.inline_files).toEqual({ "main.py": "NOTEBOOK" });
    expect(a.packages).toEqual({ kind: "python", manifest: "jupyterlab==4.6.7\npandas\n" });
    expect(a.collect_outputs).toBe(true);
    expect(serviceKind({ name: "Notebook", spec: a as never })).toBe("notebook");
    expect(serviceUrl({ name: "Notebook", spec: a as never }, "http://127.0.0.1:5000/")).toBe(`http://127.0.0.1:5000/lab?token=${env.NC_NOTEBOOK_TOKEN}`);
  });

  it("checks model names", () => {
    expect(validModelId("Qwen/Qwen2.5-0.5B-Instruct")).toBe(true);
    for (const bad of ["qwen", "a/b/c", "../x", "a/ b", "-a/b"]) expect(validModelId(bad), bad).toBe(false);
  });

  it("downloads a model once, then serves it to the group", () => {
    const r = modelRequest(L, "Qwen/Qwen2.5-0.5B-Instruct", { gpu: false, cpu: 2, placement: anywhere }, null);
    if (!("pipeline" in r)) throw new Error("expected a pipeline");
    const [download, serve] = r.pipeline.steps as { key: string; spec: Record<string, unknown>; objects: unknown[] }[];
    if (!download || !serve) throw new Error("expected two steps");
    expect(download.key).toBe("download");
    expect(download.spec.network).toBe(true);
    expect(download.spec.service).toBeUndefined();
    expect(download.spec.command).toEqual(["/nc/in/main.py", "Qwen/Qwen2.5-0.5B-Instruct"]);
    expect(serve.objects).toEqual([{ step: "download", name: "model" }]);
    expect(serve.spec.service).toEqual({ port: 8000, share: "group" });
    expect(serviceUrl({ name: serve.spec.name as string, spec: serve.spec as never }, "http://127.0.0.1:5000/")).toBe("http://127.0.0.1:5000/v1");
    const again = modelRequest(L, "Qwen/Qwen2.5-0.5B-Instruct", { gpu: false, cpu: 2, placement: anywhere }, "earlier-id");
    if (!("job" in again)) throw new Error("expected one job");
    expect(again.job.objects).toEqual([{ scope: "earlier-id", name: "model" }]);
  });

  it.skipIf(!hasPython)("starts the same model jobs as `ncompute model`", () => {
    const fromPy = py(`
import json, ncompute.cli as cli
cli._script = lambda name: {"_serve_model.py": "SERVE", "_fetch_model.py": "FETCH"}[name]
d, s = cli.model_specs("Qwen/Qwen2.5-0.5B-Instruct", cpu=2, memory=cli.model_needs("Qwen/Qwen2.5-0.5B-Instruct", False)[0], gpu=None, share="group",
                       placement_={"prefer_device": None, "avoid_devices": [], "pin_device": None}, objects=[])
print(json.dumps([d, s]))`) as Record<string, unknown>[];
    const r = modelRequest(L, "Qwen/Qwen2.5-0.5B-Instruct", { gpu: false, cpu: 2, placement: anywhere }, null);
    if (!("pipeline" in r)) throw new Error("expected a pipeline");
    const [download, serve] = (r.pipeline.steps as { spec: Record<string, unknown> }[]).map((s) => s.spec);
    expect(download).toEqual(fromPy[0]);
    expect(serve).toEqual(fromPy[1]);
  });

  it.skipIf(!hasPython)("asks for the same memory as `ncompute model`", () => {
    const cases: [string, boolean, number | null][] = [
      "Qwen/Qwen2.5-0.5B-Instruct", "Qwen/Qwen2.5-1.5B-Instruct", "HuggingFaceTB/SmolLM2-1.7B-Instruct", "HuggingFaceTB/SmolLM2-135M-Instruct",
      "mistralai/Mixtral-8x7B-Instruct-v0.1", "microsoft/Phi-3-mini-4k-instruct",
    ].flatMap((m) => [[m, false, null], [m, true, null], [m, true, 7_600_000_000]] as [string, boolean, number | null][]);
    const fromPy = py(`
import json, ncompute.cli as cli
print(json.dumps([cli.model_needs(m, g, s) for m, g, s in json.loads(${JSON.stringify(JSON.stringify(cases))})]))`);
    expect(cases.map(([m, g, s]) => { const n = modelNeeds(m, g, s); return [n.memory, n.vram]; })).toEqual(fromPy);
  });
});
