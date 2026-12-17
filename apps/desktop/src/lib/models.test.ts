import { describe, expect, it } from "vitest";
import { giveRights, missingRights, MODEL_HOSTS, modelName, modelNeeds, parametersOf, rightsOf, serverStatus, usable } from "./models";
import type { ModelServer, SharingPolicy } from "./types";

const server = (more: Partial<ModelServer>): ModelServer => ({
  id: "1", model: "acme/chat", state: "RUNNING", stopping: false, share: "group", started_by: "Ana", mine: false, can_use: true, can_stop: false,
  device_name: "desk", created_at: "2026-12-15T10:00:00Z", started_at: null, waiting_reason: null, error: null, download: null,
  cpu_millicores: 2000, memory_bytes: 4 * 1024 ** 3, vram_bytes: null, tokens_per_second: null, answers: null, ...more,
});

const policy = (w: object) => ({ enabled: true, workloads: { allowed_images: [], allow_network: false, ...w } }) as unknown as SharingPolicy;
const fetches = { run: false, download: true };

describe("models", () => {
  it("reads a model's size from its name", () => {
    expect(parametersOf("Qwen/Qwen2.5-0.5B-Instruct")).toBe(0.5e9);
    expect(parametersOf("HuggingFaceTB/SmolLM2-135M-Instruct")).toBe(135e6);
    expect(parametersOf("google/gemma-2-2b-it")).toBe(2e9);
    expect(parametersOf("mistralai/Mixtral-8x7B-Instruct-v0.1")).toBe(56e9);
    expect(parametersOf("Qwen/Qwen3-30B-A3B")).toBe(30e9);
    expect(parametersOf("meta-llama/Llama-3.2-1B-Instruct")).toBe(1e9);
    expect(parametersOf("microsoft/Phi-3-mini-4k-instruct")).toBeNull();
    expect(modelName("Qwen/Qwen2.5")).toEqual({ owner: "Qwen", name: "Qwen2.5" });
  });

  it("asks for the memory a model needs", () => {
    expect(modelNeeds("Qwen/Qwen2.5-0.5B-Instruct", false)).toEqual({ memoryGiB: 3.5, vramMiB: null });
    // Twice the files' size and more on a processor; the card must hold all of them.
    const big = modelNeeds("Qwen/Qwen2.5-1.5B-Instruct", true);
    expect(big.vramMiB! * 1024 ** 2).toBeGreaterThan(3.1e9);
    expect(modelNeeds("Qwen/Qwen2.5-1.5B-Instruct", false).memoryGiB).toBeGreaterThan(7);
    expect(modelNeeds("acme/unnamed", false, 3e9)).toEqual(modelNeeds("acme/x-1.5B", false));
  });

  it("says where a model is on its way", () => {
    expect(serverStatus(server({}), true)).toMatchObject({ label: "Ready", tone: "ok" });
    expect(serverStatus(server({}), false)).toMatchObject({ label: "Starting" });
    expect(serverStatus(server({ waiting_reason: "Copying model: 1.2 GB of 3.1 GB (38%)" }), false))
      .toEqual({ label: "Copying 38%", tone: "busy", progress: 0.38, detail: "1.2 GB of 3.1 GB, from another computer of the group." });
    expect(serverStatus(server({ stopping: true }), true)).toMatchObject({ label: "Stopping" });
    expect(serverStatus(server({ state: "FAILED", error: "out of memory" }), null)).toMatchObject({ label: "Did not start", detail: "out of memory" });
    const pending = server({ state: "PENDING", waiting_reason: "Waiting for “Model download: acme/chat” to finish" });
    const download = { id: "2", state: "RUNNING" as const, progress: { fraction: 0.456, step: 1, message: "model.safetensors", at: "" }, waiting_reason: null };
    expect(serverStatus({ ...pending, download }, null)).toEqual({ label: "Downloading 46%", tone: "busy", progress: 0.456, detail: "model.safetensors" });
    const blocked = "no eligible device among 1: desk (owner does not allow network access)";
    expect(serverStatus({ ...pending, download: { ...download, state: "PENDING", progress: null, waiting_reason: blocked } }, null))
      .toEqual({ label: "Waiting to download", tone: "wait", waiting: blocked });
    expect(missingRights(blocked)).toEqual({ run: false, download: true });
    expect(serverStatus({ ...pending, download: { ...download, state: "SUCCEEDED" } }, null)).toMatchObject({ label: "Waiting to start", waiting: pending.waiting_reason });
    expect(serverStatus(server({ state: "PENDING", waiting_reason: "Installing its Python packages (transformers) on desk" }), null)).toMatchObject({ label: "Installing packages" });
  });

  it("offers running models first, and only the ones this member may use", () => {
    const all = [server({ id: "old" }), server({ id: "waits", state: "PENDING", created_at: "2026-12-15T12:00:00Z" }), server({ id: "new", created_at: "2026-12-15T11:00:00Z" }),
      server({ id: "no", can_use: false }), server({ id: "ends", stopping: true }), server({ id: "failed", state: "FAILED" })];
    expect(usable(all).map((s) => s.id)).toEqual(["new", "old", "waits"]);
  });

  it("opens this computer to the model hub only", () => {
    expect(giveRights(policy({}), fetches).workloads).toMatchObject({ allow_network: true, allow_package_installs: true, egress_allow: MODEL_HOSTS });
    // Off with an old list: that list was not in force, and is not brought back.
    expect(giveRights(policy({ egress_allow: ["example.org"] }), fetches).workloads.egress_allow).toEqual(MODEL_HOSTS);
    expect(giveRights(policy({ allow_network: true, egress_allow: ["example.org"] }), fetches).workloads.egress_allow).toEqual(["example.org", ...MODEL_HOSTS]);
    expect(giveRights(policy({ allow_network: true }), fetches).workloads.egress_allow).toEqual([]);
  });

  it("lets a computer run models without letting it download", () => {
    const strict = policy({ allowed_images: ["ncompute/worker-python:*"] });
    expect(missingRights("no eligible device among 1: desk (image ncompute/worker-pytorch:2.14.1-cpu not in owner allow-list)")).toEqual({ run: true, download: false });
    expect(missingRights("no eligible device among 1: desk (cpu: requested 2000m > schedulable 0m)")).toEqual({ run: false, download: false });
    expect(rightsOf(strict)).toEqual({ run: false, download: false });
    const ran = giveRights(strict, { run: true, download: false });
    expect(rightsOf(ran)).toEqual({ run: true, download: false });
    expect(ran.workloads.allowed_images).toEqual(["ncompute/worker-python:*", "ncompute/worker-pytorch:*"]);
    expect(giveRights(ran, { run: true, download: true }).workloads.allowed_images).toHaveLength(2);
    expect(rightsOf(giveRights(strict, { run: true, download: true }))).toEqual({ run: true, download: true });
    // One exact image is not every PyTorch environment a model may need.
    expect(rightsOf(policy({ allowed_images: ["ncompute/worker-pytorch:2.14.1-cpu"] })).run).toBe(false);
    expect(rightsOf(policy({ allowed_images: ["ncompute/worker-*"] })).run).toBe(true);
  });
});
