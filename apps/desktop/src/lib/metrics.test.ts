import { describe, expect, it } from "vitest";
import { fmt, niceTicks } from "../components/StepChart";
import { bestRun, earlyStop, lowerIsBetter, metricNames, stoppedEarly, summarize } from "./metrics";
import type { RunMetrics } from "./types";

const run = (id: string, series: RunMetrics["series"]): RunMetrics => ({ job_id: id, name: id, state: "RUNNING", partition: 0, series });

describe("metrics", () => {
  const runs = [
    run("a", { loss: [[0, 1], [1, 0.5], [2, 0.6]], acc: [[2, 0.7]] }),
    run("b", { loss: [[0, 1], [1, 0.4]] }),
    run("c", {}),
  ];

  it("lists names with the early-stop metric first", () => {
    expect(metricNames(runs)).toEqual(["acc", "loss"]);
    expect(metricNames(runs, "loss")).toEqual(["loss", "acc"]);
    expect(metricNames(runs, "missing")).toEqual(["acc", "loss"]);
  });

  it("knows which way is better from the rule, else from the name", () => {
    expect(lowerIsBetter("val/loss")).toBe(true);
    expect(lowerIsBetter("accuracy")).toBe(false);
    expect(lowerIsBetter("accuracy", { metric: "accuracy", goal: "min" })).toBe(true);
  });

  it("summarizes the last and best value and picks the best run", () => {
    expect(summarize([[0, 1], [1, 0.5], [2, 0.6]], true)).toEqual({ last: 0.6, step: 2, best: 0.5 });
    expect(summarize([[0, 1], [3, 2]], false)).toEqual({ last: 2, step: 3, best: 2 });
    expect(summarize([], true)).toBeNull();
    expect(bestRun(runs, "loss", true)?.job_id).toBe("b");
    expect(bestRun(runs, "loss", false)?.job_id).toBe("a");
    expect(bestRun(runs, "nothing", true)).toBeNull();
  });

  it("recognises trials stopped early and the sweep's rule", () => {
    expect(stoppedEarly("Stopped early: best loss 0.9 by step 2 was higher than the median 0.6 of 3 other trials.")).toBe(true);
    expect(stoppedEarly("cancelled by user")).toBe(false);
    expect(stoppedEarly(null)).toBe(false);
    expect(earlyStop({ kind: "sweep", parameters: { lr: [1] }, stop_early: { metric: "loss", goal: "min" } })?.metric).toBe("loss");
    expect(earlyStop({ kind: "batch", items: [] })).toBeNull();
  });

  it("formats values compactly", () => {
    expect(fmt(0.333333)).toBe("0.3333");
    expect(fmt(1200)).toBe("1200");
    expect(fmt(0.00001234)).toBe("1.23e-5");
    expect(fmt(0)).toBe("0");
  });

  it("puts the chart's grid lines on round numbers", () => {
    expect(niceTicks(0.0566, 1.0049)).toEqual([0.25, 0.5, 0.75, 1]);
    expect(niceTicks(-3, 7)).toEqual([-2.5, 0, 2.5, 5]);
    expect(niceTicks(1200, 1260)).toEqual([1200, 1220, 1240, 1260]);
    expect(niceTicks(1, 1)).toEqual([]);
  });
});
