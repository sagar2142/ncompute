import { describe, expect, it } from "vitest";
import { CUDA_IMAGE, PYTHON_IMAGE, PYTORCH_CPU_IMAGE } from "./jobRuntimes";
import { MODEL_PACKAGES, MODEL_PORT, modelOf, modelRequest, NOTEBOOK_PACKAGES, NOTEBOOK_PORT, notebookSpec, numberOr, serviceKind,
  serviceUrl, validModelId } from "./services";
import type { JobSpec } from "./types";

const where = { placement: { prefer_device: null, avoid_devices: [], pin_device: null } };

describe("services", () => {
  it("reads number fields: empty means the default, not zero", () => {
    expect(numberOr("", 4, 1, 256)).toBe(4);
    expect(numberOr("  ", 4, 1, 256)).toBe(4);
    expect(numberOr("8 GB", 4, 1, 256)).toBe(4);
    expect(numberOr("7.5", 4, 1, 256)).toBe(7.5);
    expect([numberOr("0", 4, 1, 256), numberOr("900", 4, 1, 256)]).toEqual([1, 256]);
  });

  it("starts a notebook for you only, with a token and its packages", () => {
    const spec = notebookSpec({ gpu: false, pytorch: false, cpu: 2, memoryGiB: 4, packages: ["pandas"], where });
    expect(spec.service).toEqual({ port: NOTEBOOK_PORT, share: "me" });
    expect(spec.image).toBe(PYTHON_IMAGE);
    expect(spec.env.NC_NOTEBOOK_TOKEN).toMatch(/^[0-9a-f]{48}$/);
    expect(spec.packages?.manifest.split("\n").filter(Boolean)).toEqual([NOTEBOOK_PACKAGES, "pandas"]);
    expect(spec.collect_outputs).toBe(true);
    expect(spec.inline_files["main.py"]).toContain("jupyterlab.labapp");
    expect(spec.command).toEqual(["/nc/in/main.py", String(NOTEBOOK_PORT)]);
    const other = notebookSpec({ gpu: false, pytorch: false, cpu: 2, memoryGiB: 4, packages: [], where });
    expect(other.env.NC_NOTEBOOK_TOKEN).not.toBe(spec.env.NC_NOTEBOOK_TOKEN);
    expect(notebookSpec({ gpu: true, pytorch: false, cpu: 2, memoryGiB: 4, packages: [], where }).image).toBe(CUDA_IMAGE);
  });

  it("downloads a model once, then serves it to the group", () => {
    const o = { vramMiB: null, cpu: 2.5, memoryGiB: 4, share: "group" as const, where };
    const first = modelRequest("acme/chat", o, null);
    if (!("pipeline" in first)) throw new Error("a pipeline");
    const [download, serve] = first.pipeline.steps;
    if (!download || !serve) throw new Error("two steps");
    expect(download.spec.network).toBe(true);
    expect(download.spec.service).toBeUndefined();
    expect(download.spec.packages).toBeUndefined();
    expect(download.spec.command).toEqual(["/nc/in/main.py", "acme/chat"]);
    expect(download.spec.inline_files["main.py"]).toContain("huggingface.co");
    expect(serve.objects).toEqual([{ step: "download", name: "model" }]);
    expect(serve.spec.service).toEqual({ port: MODEL_PORT, share: "group" });
    expect(serve.spec.image).toBe(PYTORCH_CPU_IMAGE);
    expect(serve.spec.packages?.manifest.trim()).toBe(MODEL_PACKAGES);
    expect(serve.spec.command).toContain("--threads");
    expect(serve.spec.command.at(-1)).toBe("2");

    const again = modelRequest("acme/chat", { ...o, vramMiB: 3840 }, "job-1");
    if (!("job" in again)) throw new Error("one job");
    expect(again.job.objects).toEqual([{ scope: "job-1", name: "model" }]);
    expect(again.job.image).toBe(CUDA_IMAGE);
    expect(again.job.resources.gpu).toEqual({ vram_bytes: 3840 * 1024 ** 2 });
  });

  it("knows a service's kind and address", () => {
    const spec = { env: {}, service: { port: 8000 } } as unknown as JobSpec;
    expect(serviceKind({ name: "Model: acme/chat", spec })).toBe("model");
    expect(serviceUrl({ name: "Model: acme/chat", spec }, "http://127.0.0.1:5000/")).toBe("http://127.0.0.1:5000/v1");
    expect(modelOf({ name: "Model: acme/chat" })).toBe("acme/chat");
    const nb = { env: { NC_NOTEBOOK_TOKEN: "abc" }, service: { port: 8888 } } as unknown as JobSpec;
    expect(serviceUrl({ name: "Notebook", spec: nb }, "http://127.0.0.1:5001/")).toBe("http://127.0.0.1:5001/lab?token=abc");
    expect(serviceKind({ name: "x", spec: { env: {} } as unknown as JobSpec })).toBeNull();
    expect(serviceKind({ name: "web", spec })).toBe("app");
  });

  it("accepts Hugging Face model names only", () => {
    expect(validModelId("Qwen/Qwen2.5-0.5B-Instruct")).toBe(true);
    expect(validModelId("../etc/passwd")).toBe(false);
    expect(validModelId("no-owner")).toBe(false);
  });
});
