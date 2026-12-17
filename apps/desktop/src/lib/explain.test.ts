import { describe, expect, it } from "vitest";
import { copying, explainReason, explainWaiting } from "./explain";

describe("copying", () => {
  it("reads what a computer says while it gets a job's files", () => {
    expect(copying("Copying model: 1.2 GB of 3.1 GB (38%)")).toEqual({ what: "model", amount: "1.2 GB of 3.1 GB", fraction: 0.38 });
    expect(copying("no eligible device among 1: desk (offline)")).toBeNull();
    expect(copying(null)).toBeNull();
  });
});

describe("explainWaiting", () => {
  it("splits devices and their reasons, including nested brackets", () => {
    const e = explainWaiting(
      "no eligible device among 3: laptop-a (offline); desk (sandbox runtime (Docker) unavailable; on battery; owner disallows); tower (WARM device admits only checkpointable or short (< 10 min) jobs)",
    );
    expect(e.devices.map((d) => d.name)).toEqual(["laptop-a", "desk", "tower"]);
    expect(e.devices[1]!.reasons.map((r) => r.text)).toEqual(["has its job engine stopped", "is running on battery"]);
    expect(e.devices[2]!.reasons[0]!.text).toContain("warm");
  });

  it("names the job environment a computer does not have, and how it gets it", () => {
    const e = explainWaiting("no eligible device among 2: desk (job environment ncompute/worker-node:26 is not ready); tower (job environment ncompute/worker-pytorch:2.14.1-cpu is not ready)");
    expect(e.devices.map((d) => d.reasons[0]!.text)).toEqual(["does not have the Node.js environment yet", "does not have the PyTorch environment yet"]);
    expect(e.devices[0]!.reasons[0]!.fix).toContain("This PC → Engine");
    // An older group host knows only the one for NVIDIA cards.
    expect(explainReason("the verified PyTorch environment is not ready").text).toBe("does not have the PyTorch with CUDA environment yet");
  });

  it("counts computers left out of the summary", () => {
    const e = explainWaiting("no eligible device among 5: a (offline); b (offline); c (offline); 2 more");
    expect(e.more).toBe(2);
    expect(e.headline).toMatch(/offline/);
  });

  it("says when only other computers were chosen for the job", () => {
    const e = explainWaiting("no eligible device among 2: laptop (not one of the computers chosen for this job); desk (offline)");
    expect(e.devices[0]!.reasons[0]).toMatchObject({ who: "you", text: "is not one of the computers chosen for this job" });
    // An older group host says the same through the avoid list.
    expect(explainReason("avoided by submitter").text).toBe("is not one of the computers chosen for this job");
  });

  it("tells the submitter when their settings block the job", () => {
    const e = explainWaiting("no eligible device among 1: desk (memory: requested 17179869184 B > schedulable 8589934592 B)");
    expect(e.devices[0]!.reasons[0]).toMatchObject({ who: "you", text: "has 8.0 GB of memory free, the job asks for 16.0 GB" });
    expect(e.headline).toMatch(/change to the job/);
  });

  it("shows enough digits when only a little is missing", () => {
    expect(explainReason("gpu0 VRAM: requested 6442450944 B > schedulable 6439305216 B").text).toBe("has 5.997 GB of graphics memory free, the job asks for 6.000 GB");
    expect(explainReason("cpu: requested 4000m > schedulable 3980m").text).toBe("has 3.98 free processor cores, the job asks for 4.00");
  });

  it("names only the cause when a computer shares nothing", () => {
    const e = explainWaiting("no eligible device among 1: desk (owner has sharing disabled; owner does not allow network access; cpu: requested 1000m > schedulable 0m)");
    expect(e.devices[0]!.reasons.map((r) => r.text)).toEqual(["has sharing paused"]);
    expect(e.headline).toBe("No computer can take this job right now. Their owners can change that.");
  });

  it("does not ask for a smaller job when nothing at all is left", () => {
    const e = explainWaiting("no eligible device among 1: desk (cpu: requested 1000m > schedulable 0m; memory: requested 1073741824 B > schedulable 0 B)");
    expect(e.devices[0]!.reasons.map((r) => r.text)).toEqual(["has no processor cores to give right now", "has no memory to give right now"]);
    expect(e.headline).not.toMatch(/change to the job/);
  });

  it("explains what a device's health admits", () => {
    expect(explainReason("health admits only checkpointable jobs right now")).toMatchObject({ who: "you", text: "cannot read its processor temperature, so it only takes checkpoint-capable jobs" });
    expect(explainReason("health admits only checkpointable or short (< 10 min) jobs right now")).toMatchObject({ who: "you", fix: "Enable checkpoints for the job, or give it an expected time under 10 minutes." });
  });

  it("explains what the install of a job's packages waits for", () => {
    const e = explainWaiting("Waiting for its Python packages (transformers) to be installed: no eligible device among 1: desk (owner does not allow package installs)");
    expect(e.headline).toMatch(/^Waiting for its Python packages \(transformers\) to be installed\. /);
    expect(e.devices[0]).toMatchObject({ name: "desk", reasons: [{ who: "owner", text: "does not install packages for the group" }] });
    expect(explainWaiting("Waiting for “prepare” to finish").headline).toBe("Waiting for “prepare” to finish");
  });

  it("says which computers have no packages for their kind of processor", () => {
    const e = explainWaiting("no eligible device among 2: pc (cpu: requested 4000m > schedulable 1000m); pi (its packages are not installed for an ARM processor)");
    expect(e.devices[1]).toEqual({ name: "pi", reasons: [{ text: "has an ARM processor, and the job's packages are not installed for that kind yet", fix: expect.stringContaining("package installs"), who: "owner" }] });
    expect(explainReason("needs an Intel or AMD processor").text).toBe("does not have an Intel or AMD processor, which this needs");
    expect(explainReason("its packages could not be installed for an ARM processor").who).toBe("you");
  });
  it("handles an empty group", () => {
    expect(explainWaiting("no eligible device among 0").headline).toMatch(/No computer in this group is shared/);
  });

  it("passes unknown text through unchanged", () => {
    expect(explainWaiting("object scope/name not published yet").headline).toBe("object scope/name not published yet");
    expect(explainReason("something new")).toEqual({ text: "something new", fix: null, who: "wait" });
  });

  it("explains game mode", () => {
    const e = explainWaiting("no eligible device among 1: gamer (owner is using a full-screen app (game mode))");
    expect(e.devices[0]!.reasons[0]).toMatchObject({ who: "wait", text: "has a game or other full-screen app open (game mode)" });
  });

  it("keeps device names that contain brackets", () => {
    const e = explainWaiting("no eligible device among 1: Ravi (work) (offline)");
    expect(e.devices[0]).toMatchObject({ name: "Ravi (work)" });
  });
});
