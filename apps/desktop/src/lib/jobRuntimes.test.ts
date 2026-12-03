import { describe, expect, it } from "vitest";
import { commandFor, CUDA_IMAGE, isStarter, KINDS, PYTHON_IMAGE, PYTORCH_CPU_IMAGE, runtime, runtimeOf, starter } from "./jobRuntimes";

const res = (gpu: boolean) => ({ cpu_millicores: 1000, memory_bytes: 1, storage_bytes: 0, gpu: gpu ? { vram_bytes: 1 } : null });

describe("job runtimes", () => {
  it("bash runs its script through bash in the Python image", () => {
    expect(runtime("bash").image).toBe(PYTHON_IMAGE);
    expect(runtime("bash").file).toBe("run.sh");
    expect(commandFor("bash")).toEqual(["bash", "/nc/in/run.sh"]);
    expect(commandFor("python")).toEqual([]);
  });

  it("recognizes the runtime of an earlier job for a rerun", () => {
    expect(runtimeOf({ image: PYTHON_IMAGE, command: [], resources: res(false) })).toBe("python");
    expect(runtimeOf({ image: PYTHON_IMAGE, command: ["bash", "/nc/in/run.sh"], resources: res(false) })).toBe("bash");
    expect(runtimeOf({ image: PYTORCH_CPU_IMAGE, command: [], resources: res(false) })).toBe("pytorch");
    expect(runtimeOf({ image: CUDA_IMAGE, command: [], resources: res(true) })).toBe("cuda");
    expect(runtimeOf({ image: "ncompute/worker-pytorch:2.5-cu121", command: [], resources: res(true) })).toBe("cuda");
  });

  it("has starter code for every kind and runtime it offers", () => {
    for (const k of KINDS) {
      for (const r of k.runtimes) {
        const code = starter(k.id, r);
        if (k.id === "project") expect(code).toBe("");
        else expect(code.length).toBeGreaterThan(40);
        if (k.id !== "project") expect(isStarter(code)).toBe(true);
      }
    }
    expect(isStarter("print('mine')")).toBe(false);
  });

  it("bash starters report the way the agent reads it", () => {
    const script = starter("script", "bash");
    expect(script).toContain('echo "##NC {\\"event\\":\\"progress\\",\\"fraction\\":$1}"');
    for (const k of ["script", "batch", "sweep"] as const) {
      expect(starter(k, "bash")).toContain("/nc/out/result.json");
      expect(starter(k, "bash")).toContain("set -euo pipefail");
    }
  });

  it("multi-PC training is CUDA only", () => {
    expect(KINDS.find((k) => k.id === "training")!.runtimes).toEqual(["cuda"]);
  });
});
