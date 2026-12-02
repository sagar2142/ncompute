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
});
