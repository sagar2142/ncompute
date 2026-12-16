import { describe, expect, it } from "vitest";
import { alertText, newlyFinished } from "./jobAlerts";
import type { JobState } from "./types";

const job = (id: string, state: JobState, by = "me@x.org") => ({ id, name: `job ${id}`, state, submitter_email: by });

describe("newlyFinished", () => {
  it("does not replay jobs that were already finished when first seen", () => {
    const seen = new Map<string, JobState>();
    expect(newlyFinished(seen, [job("a", "SUCCEEDED"), job("b", "RUNNING")], "me@x.org")).toEqual([]);
  });

  it("reports a transition to a terminal state once", () => {
    const seen = new Map<string, JobState>();
    newlyFinished(seen, [job("b", "RUNNING")], "me@x.org");
    expect(newlyFinished(seen, [job("b", "FAILED")], "Me@X.org").map((f) => f.state)).toEqual(["FAILED"]);
    expect(newlyFinished(seen, [job("b", "FAILED")], "me@x.org")).toEqual([]);
  });

  it("ignores other people's jobs", () => {
    const seen = new Map<string, JobState>();
    newlyFinished(seen, [job("c", "RUNNING", "other@x.org")], "me@x.org");
    expect(newlyFinished(seen, [job("c", "SUCCEEDED", "other@x.org")], "me@x.org")).toEqual([]);
  });

  it("words each outcome", () => {
    expect(alertText({ id: "1", name: "resize", state: "FAILED" }).title).toBe("Job failed");
  });

  it("marks batches and sweeps so their items can be counted", () => {
    const seen = new Map<string, JobState>();
    newlyFinished(seen, [{ ...job("d", "RUNNING"), plan_kind: "batch" }], "me@x.org");
    expect(newlyFinished(seen, [{ ...job("d", "FAILED"), plan_kind: "batch" }], "me@x.org")[0]!.plan).toBe(true);
  });

  it("says how many items or trials succeeded", () => {
    const base = { id: "1", name: "resize", state: "FAILED" as const };
    const partly = alertText({ ...base, counts: { ok: 23, failed: 1, total: 24, noun: "item" } });
    expect(partly.title).toBe("Job finished, 1 item failed");
    expect(partly.body).toBe("resize: 23 of 24 items succeeded. Open the job to rerun the one that failed.");
    expect(alertText({ ...base, counts: { ok: 0, failed: 3, total: 3, noun: "trial" } }).body).toContain("none of the 3 trials");
    // Stopping trials that fall behind is what the sweep asked for: not a failure.
    const early = alertText({ ...base, counts: { ok: 2, failed: 0, stopped: 2, total: 4, noun: "trial" } });
    expect(early.title).toBe("Job finished");
    expect(early.body).toContain("2 of 4 trials succeeded; 2 were stopped early.");
    expect(alertText({ ...base, state: "SUCCEEDED", counts: { ok: 1, failed: 0, total: 1, noun: "trial" } }).body).toBe("resize: the trial succeeded.");
    expect(alertText({ ...base, state: "CANCELLED", counts: { ok: 1, failed: 2, total: 3, noun: "item" } }).title).toBe("Job cancelled");
  });
});
