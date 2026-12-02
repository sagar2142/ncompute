import { describe, expect, it } from "vitest";
import { summarizeEstimate, type EstimateResponse } from "./estimate";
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

describe("summarizeEstimate", () => {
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
