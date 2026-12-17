import { describe, expect, it } from "vitest";
import { CUDA_IMAGE, PYTORCH_CPU_IMAGE } from "./jobRuntimes";
import { modelNeeds } from "./models";
import { copyOf, modelRequest, taughtOf } from "./services";
import { ableToTeach, helpedBy, helperSpec, isSmall, sharedVram, taughtNeeds, taughtStatus, teachNeeds, teachRequest, validTaughtName, verdict } from "./teach";
import type { ModelCopy, RoomView, TaughtModel, TeachReport } from "./types";

const where = { placement: { prefer_device: null, avoid_devices: [], pin_device: null } };
const MODEL = "Qwen/Qwen2.5-0.5B-Instruct";
const taught = (more: Partial<TaughtModel>): TaughtModel => ({
  name: "Shop helper", base: MODEL, job: "t1", state: "RUNNING", progress: null, waiting_reason: null, error: null, download: null,
  taught_by: "Ana", mine: true, can_remove: true, device_name: "desk", created_at: "2026-12-17T10:00:00Z", started_at: null, finished_at: null,
  size_bytes: null, computers: [], in_use: false, result: null, ...more,
});
const copy = (more: Partial<ModelCopy>): ModelCopy => ({
  model: MODEL, download: "d1", revision: "aaa", size_bytes: 1e9, computers: ["desk"], in_use: false, last_used_at: null, kept_until: null, can_remove: true, ...more,
});

describe("teaching a model", () => {
  it("asks for what the model takes at least, and more of what is shared", () => {
    expect(teachNeeds(MODEL, true, 2048)).toEqual({ memoryGiB: 3, vramMiB: 2048 });
    expect(teachNeeds(MODEL, true, 512).vramMiB).toBe(1024); // it does not fit in less
    expect(teachNeeds(MODEL, true, 24 * 1024).vramMiB).toBe(4096); // more would not make it faster
    expect(teachNeeds("Qwen/Qwen2.5-3B-Instruct", true, 4096).vramMiB).toBe(4096);
    expect(teachNeeds(MODEL, false, 4096)).toEqual({ memoryGiB: 5, vramMiB: null });
  });

  it("answers where it was taught: in 4 bits where no card has room for all of it", () => {
    const b = "Qwen/Qwen2.5-1.5B-Instruct";
    expect(taughtNeeds(b, 8192, null)).toEqual({ gpu: true, needs: { memoryGiB: 3, vramMiB: 3840 } });
    expect(taughtNeeds(b, 2048, null)).toEqual({ gpu: true, needs: { memoryGiB: 3, vramMiB: 2048 } });
    expect([isSmall(b, 2048), isSmall(b, 3840), isSmall(b, null)]).toEqual([true, false, false]);
    expect(taughtNeeds(b, 1024, null)).toMatchObject({ gpu: false, needs: { vramMiB: null } });
    expect(taughtNeeds(b, 8192, false).needs).toEqual(modelNeeds(b, false));
    const o = { vramMiB: 2048, cpu: 2, memoryGiB: 3, share: "group" as const, where, small: true };
    const req = modelRequest(b, o, "d1", { name: "Shop helper", job: "t1", revision: null });
    expect("job" in req && req.job.command.slice(-2)).toEqual(["--bits", "4"]);
    expect(JSON.stringify(modelRequest(b, o, "d1"))).not.toContain('"--bits","4"'); // only what was taught
  });

  it("looks at the cards that are shared now", () => {
    const device = (id: string, online: boolean, shared: boolean, mib: number) =>
      ({ id, online, revoked: false, capacity: { gpus: [{ shared, vram_bytes: { contributed: mib * 1024 ** 2 } }] } });
    const room = { devices: [device("a", true, true, 2048), device("b", true, false, 8192), device("c", false, true, 8192), { id: "d", online: true, revoked: false, capacity: null }] } as unknown as RoomView;
    expect([sharedVram(room, ""), sharedVram(room, "a"), sharedVram(room, "b"), sharedVram(room, "c"), sharedVram(room, "d")]).toEqual([2048, 2048, 0, 0, 0]);
  });

  it("downloads the model if needed, then teaches with the examples", () => {
    const o = { name: "Shop helper", effort: "normal" as const, vramMiB: 2048, cpu: 2, memoryGiB: 3, where };
    const first = teachRequest(MODEL, o, null, { "examples.txt": "UTog" });
    expect(first.steps.map((s) => s.key)).toEqual(["download", "teach"]);
    const teach = first.steps[1]!;
    expect(teach.objects).toEqual([{ step: "download", name: "model" }]);
    expect(teach.files).toEqual({ "examples.txt": "UTog" });
    expect(teach.spec).toMatchObject({ name: "Teach: Shop helper", image: CUDA_IMAGE, project: { snapshot: null, entry: null }, checkpoint: { adapter: "pytorch" }, collect_outputs: true });
    expect(teach.spec.service).toBeUndefined();
    expect(teach.spec.command).toEqual(["/nc/in/main.py", "--base", MODEL, "--name", "Shop helper", "--effort", "normal", "--threads", "2", "--vram", "2048", "--team", "8790"]);
    expect(Object.keys(teach.spec.inline_files)).toEqual(["main.py", "_lora.py", "_team.py"]);
    expect(teach.spec.team).toEqual({ port: 8790 });
    const again = teachRequest(MODEL, { ...o, vramMiB: null }, "d1", {});
    expect(again.steps).toHaveLength(1);
    expect(again.steps[0]!.spec).toMatchObject({ image: PYTORCH_CPU_IMAGE, objects: [{ scope: "d1", name: "model" }] });
    expect(again.steps[0]!.spec.command).not.toContain("--vram");
  });

  it("has another computer help with the same program, model and examples", () => {
    const device = (id: string, online: boolean, mib: number, memory = 8) =>
      ({ id, name: id, online, revoked: false, capacity: { memory_bytes: { contributed: memory * 1024 ** 3 }, gpus: mib ? [{ shared: true, vram_bytes: { contributed: mib * 1024 ** 2 } }] : [] } });
    const room = { devices: [device("small", true, 1100), device("large", true, 6144), device("off", false, 8192), device("none", true, 0), device("full", true, 8192, 2), { id: "new", online: true, revoked: false, capacity: null }] } as unknown as RoomView;
    expect(ableToTeach(room, MODEL, true).map((d) => [d.device.id, d.vramMiB])).toEqual([["large", 6144], ["small", 1100]]);
    expect(ableToTeach(room, MODEL, false).map((d) => d.device.id)).toEqual(["large", "small", "none"]);

    const teach = teachRequest(MODEL, { name: "Shop", effort: "normal", vramMiB: 2048, cpu: 2, memoryGiB: 3, where }, "d1", {}).steps[0]!.spec;
    const spec = { ...teach, after: ["d1"], env: { NC_STEP: "teach" }, project: { snapshot: "abc", entry: null } };
    const help = helperSpec({ id: "t1", spec })!;
    expect(help).toMatchObject({ name: "Help: Shop", team: { port: 8790, helps: "t1" }, env: {}, project: { snapshot: "abc" }, objects: [{ scope: "d1", name: "model" }], resources: teach.resources, checkpoint: { adapter: "none" } });
    expect(help.command).toEqual([...teach.command, "--helps"]);
    expect(help.after).toBeUndefined();
    const on = helperSpec({ id: "t1", spec }, { device: "small", vramMiB: 1024 })!;
    expect(on.command.slice(-2)).toEqual(["--vram", "1024"]);
    expect(on).toMatchObject({ placement: { pin_device: "small", only_devices: ["small"] }, resources: { gpu: { vram_bytes: 1024 ** 3 } } });
    expect([helperSpec({ id: "t2", spec: help }), helperSpec({ id: "t1", spec: { ...spec, team: null } })]).toEqual([null, null]);
    expect(helpedBy({ helpers: { DESK: 0.461, SOFA: 0.2 } } as unknown as TeachReport)).toBe("DESK did 46%, SOFA did 20% of the work");
    expect(helpedBy({} as TeachReport)).toBeNull();
  });

  it("serves it with the version of the model it was taught from", () => {
    const t = taught({ state: "SUCCEEDED", result: { revision: "bbb" } as TaughtModel["result"] });
    const copies = [copy({}), copy({ download: "d2", revision: "bbb" })];
    expect(copyOf(copies, MODEL)?.download).toBe("d1");
    expect(copyOf(copies, MODEL, "bbb")?.download).toBe("d2");
    expect(copyOf(copies, MODEL, "ccc")).toBeUndefined();
    expect(copyOf([copy({ revision: null })], MODEL, "ccc")?.download).toBe("d1");
    const o = { vramMiB: 2048, cpu: 2, memoryGiB: 4, share: "group" as const, where };
    const again = modelRequest(MODEL, o, "d2", taughtOf(t));
    if (!("job" in again)) throw new Error("one job");
    expect(again.job.name).toBe("Model: Shop helper");
    expect(again.job.objects).toEqual([{ scope: "d2", name: "model" }, { scope: "t1", name: "adapter" }]);
    expect(again.job.command).toEqual(expect.arrayContaining(["--name", "Shop helper", "--adapter", "/nc/in/objects/adapter"]));
    expect(Object.keys(again.job.inline_files)).toContain("_lora.py");
    const anew = modelRequest(MODEL, o, null, taughtOf(t));
    if (!("pipeline" in anew)) throw new Error("a pipeline");
    expect(anew.pipeline.steps[0]!.spec.command).toEqual(["/nc/in/main.py", MODEL, "bbb"]);
    expect(anew.pipeline.steps[1]!.spec.objects).toEqual([{ scope: "t1", name: "adapter" }]);
  });

  it("says where a training is", () => {
    const at = { step: 1, at: "", message: "Pass 3 of 9, step 24 of 81, about 20 seconds left" };
    expect(taughtStatus(taught({ progress: { ...at, fraction: 0.32 } }))).toEqual({ label: "Training 32%", tone: "busy", progress: 0.32, detail: at.message });
    expect(taughtStatus(taught({}))).toMatchObject({ label: "Starting" });
    expect(taughtStatus(taught({ state: "SUCCEEDED" }))).toEqual({ label: "Ready", tone: "ok" });
    expect(taughtStatus(taught({ state: "FAILED", error: "No examples found." }))).toEqual({ label: "Failed", tone: "error", detail: "No examples found." });
    const waits = taught({ state: "PENDING", waiting_reason: "no eligible device" });
    expect(taughtStatus(waits)).toEqual({ label: "Waiting to start", tone: "wait", waiting: "no eligible device" });
    expect(taughtStatus({ ...waits, progress: { ...at, fraction: 0.3 } })).toMatchObject({ label: "Waiting to go on" });
    const download = { id: "2", state: "RUNNING" as const, progress: { ...at, fraction: 0.5, message: "model.safetensors" }, waiting_reason: null };
    expect(taughtStatus({ ...waits, download })).toEqual({ label: "Downloading 50%", tone: "busy", progress: 0.5, detail: "model.safetensors" });
  });

  it("judges by the examples it never saw", () => {
    const r = (more: Partial<TeachReport>) => ({ kept_aside: 4, right_before: 0.31, right_after: 0.98, exact: 3, answers: [{ ask: "Open?", wanted: "8 to 5", before: "", after: "8 to 5" }], ...more }) as TeachReport;
    expect(verdict(r({}))).toBe("Of 4 questions it never practised, it answers 3 exactly like your examples.");
    expect(verdict(r({ exact: 4 }))).toContain("answers all exactly");
    expect(verdict(r({ kept_aside: 1, exact: 1 }))).toBe("It answers the question it never practised exactly like your example.");
    expect(verdict(r({ exact: 0, right_after: 0.6 }))).toBe("On questions it never practised, it gets 60% of the words right (before: 31%).");
    expect(verdict(r({ answers: [{ ask: "Once", wanted: null, before: "", after: "" }] }))).toContain("On text it never practised");
    expect([verdict(null), verdict(r({ kept_aside: 0, right_after: null }))]).toEqual([null, null]);
    expect([validTaughtName("Shop helper 2"), validTaughtName("a/b"), validTaughtName("")]).toEqual([true, false, false]);
  });
});
