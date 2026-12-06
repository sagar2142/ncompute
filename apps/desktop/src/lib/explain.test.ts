import { describe, expect, it } from "vitest";
import { explainReason, explainWaiting } from "./explain";

describe("explainWaiting", () => {
  it("splits devices and their reasons, including nested brackets", () => {
    const e = explainWaiting(
      "no eligible device among 3: laptop-a (offline); desk (sandbox runtime (Docker) unavailable; on battery; owner disallows); tower (WARM device admits only checkpointable or short (< 10 min) jobs)",
    );
    expect(e.devices.map((d) => d.name)).toEqual(["laptop-a", "desk", "tower"]);
    expect(e.devices[1]!.reasons.map((r) => r.text)).toEqual(["has its job engine stopped", "is running on battery"]);
    expect(e.devices[2]!.reasons[0]!.text).toContain("warm");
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

  it("explains what a device's health admits", () => {
    expect(explainReason("health admits only checkpointable jobs right now")).toMatchObject({ who: "you", text: "cannot read its processor temperature, so it only takes checkpoint-capable jobs" });
    expect(explainReason("health admits only checkpointable or short (< 10 min) jobs right now")).toMatchObject({ who: "you", fix: "Enable checkpoints for the job, or give it an expected time under 10 minutes." });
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
