import { describe, expect, it } from "vitest";
import { summarizeEstimate, summarizeFit, type EstimateResponse } from "./estimate";
import type { ScoreTerms } from "./types";

const terms = (compute_s: number, startup_s = 5): ScoreTerms => ({
  queue_s: 0, transfer_s: 0, startup_s, compute_s, ect_s: startup_s + compute_s,
  thermal_penalty: 0, utilization_penalty: 0, reliability_penalty: 0, confidence_penalty: 0, preference_bonus: 0, score: 0,
});

const response = (runtime_known: boolean): EstimateResponse => ({
  runtime_known,
  tasks: 0,
  decision: {
    chosen: "a",
    mode: "AUTO",
    summary: "REMOTE on fast",
    candidates: [
      { device_id: "a", name: "fast", eligible: true, rejections: [], terms: terms(60) },
      { device_id: "b", name: "slow", eligible: true, rejections: [], terms: terms(120) },
      { device_id: "c", name: "off", eligible: false, rejections: ["offline"], terms: null },
    ],
  },
});

describe("packages nobody can install yet", () => {
  const packages_wait = "Waiting for its Python packages (transformers) to be installed: no eligible device among 2: fast (owner does not allow package installs); off (offline)";

  it("are said before the job is submitted, with the reason per computer", () => {
    const why = "fast does not install packages for the group. off is offline.";
    expect(summarizeFit({ ...response(true), packages_wait })).toEqual({ ok: false, headline: "No computer can install its packages right now.", detail: why });
    expect(summarizeEstimate({ ...response(true), packages_wait }, 0)).toMatchObject({ ok: false, headline: "No computer can install its packages right now." });
  });

  it("matter only when a computer could run the job at all", () => {
    const none = response(true);
    none.decision = { ...none.decision, chosen: null, summary: "no eligible device among 1: off (offline)" };
    expect(summarizeFit({ ...none, packages_wait }).headline).toBe("No computer can take it right now.");
    expect(summarizeFit(response(true)).ok).toBe(true);
  });
});

describe("summarizeEstimate", () => {
  it("states an automatic split in the scheduler's numbers", () => {
    const split = { partitions: 8, ect_one_s: 121.5, ect_s: 20, computers: 2, summary: "" };
    const s = summarizeEstimate({ ...response(true), split }, 0);
    expect(s.headline).toBe("Splits into 8 partitions on 2 computers. Done in about 20 s instead of 2 min on one.");
    expect(s.detail).toBe("2 of 3 computers can run a partition.");
  });

  it("says when an automatic split keeps the job whole, and when nothing can take it", () => {
    const whole = { partitions: 1, ect_one_s: 3.5, ect_s: 3.5, computers: 1, summary: "" };
    expect(summarizeEstimate({ ...response(true), split: whole }, 0).headline).toBe(
      "Runs as one partition: splitting would not be at least 20% faster. Done in about 3 s.",
    );
    const none = { partitions: 2, ect_one_s: null, ect_s: null, computers: 0, summary: "" };
    const s = summarizeEstimate({ ...response(true), split: none }, 0);
    expect(s.ok).toBe(false);
    expect(s.headline).toBe("No computer can take it right now: it would split into 2, one per computer.");
  });

  it("gives a finish time for one task when the runtime is known", () => {
    const s = summarizeEstimate(response(true), 0);
    expect(s.headline).toBe("Runs on fast (1 other could too). Done in about 1 min.");
    expect(s.detail).toBe("2 of 3 computers can run it.");
  });

  it("asks for a runtime instead of guessing", () => {
    expect(summarizeEstimate(response(false), 0).headline).toBe("Runs on fast (1 other could too). Starts in about 5 s.");
  });

  it("spreads parallel tasks over eligible computers, bounded by the slowest used", () => {
    // 4 tasks on 2 computers: 2 rounds of the slower one (120 s) + its startup.
    expect(summarizeEstimate(response(true), 4).headline).toBe("4 tasks run on 2 computers at once. Done in about 4 min.");
  });

  it("explains why nothing could run", () => {
    const r = response(true);
    r.decision = { ...r.decision, chosen: null, summary: "no eligible device among 1: off (offline)" };
    const s = summarizeEstimate(r, 0);
    expect(s.ok).toBe(false);
    expect(s.headline).toMatch(/offline/);
  });
});
