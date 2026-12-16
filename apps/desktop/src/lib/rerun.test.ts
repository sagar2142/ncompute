import { describe, expect, it } from "vitest";
import { planLabel } from "./jobWorkspace";
import { failedOnly, failedPieces, pieceCounts } from "./rerun";
import type { ChildJobView, JobPlan, JobState, JobView } from "./types";

const child = (partition: number, state: JobState): ChildJobView =>
  ({ id: `c${partition}`, kind: "partition", partition, state, lease_holder_name: null, fraction: null, error: null });

const job = (plan: JobPlan, states: JobState[]) =>
  ({ id: "j", spec: { plan, partitions: states.length }, children: states.map((s, i) => child(i, s)) }) as unknown as JobView;

const sweep: JobPlan = { kind: "sweep", parameters: { rate: [0.1, 0.2], batch: [4, 8] } };

describe("rerunning failed items", () => {
  it("counts how the items ended", () => {
    const j = job({ kind: "batch", items: [{ kind: "file", path: "a" }, { kind: "file", path: "b" }, { kind: "file", path: "c" }] }, ["SUCCEEDED", "FAILED", "CANCELLED"]);
    expect(pieceCounts(j)).toEqual({ ok: 1, failed: 2, total: 3, noun: "item" });
    expect(failedPieces(j)).toEqual([1, 2]);
  });

  it("keeps only the batch items that did not succeed", () => {
    const j = job({ kind: "batch", items: [{ kind: "file", path: "a" }, { kind: "row", values: { city: "Pune" } }, { kind: "file", path: "c" }] }, ["FAILED", "SUCCEEDED", "FAILED"]);
    const rerun = failedOnly(j)!;
    expect(rerun.spec.plan).toEqual({ kind: "batch", items: [{ kind: "file", path: "a" }, { kind: "file", path: "c" }] });
    expect(rerun.spec.partitions).toBe(2);
  });

  it("keeps only the sweep trials that did not succeed, also in a rerun of a rerun", () => {
    const first = failedOnly(job(sweep, ["SUCCEEDED", "FAILED", "SUCCEEDED", "FAILED"]))!;
    expect(first.spec.plan).toEqual({ ...sweep, trials: [1, 3] });
    // Of that rerun, the second trial (grid index 3) fails again.
    const second = failedOnly({ ...first, children: [child(0, "SUCCEEDED"), child(1, "FAILED")] })!;
    expect(second.spec.plan).toEqual({ ...sweep, trials: [3] });
    expect(planLabel(second.spec.plan!, 0)).toBe("batch = 8, rate = 0.2");
  });

  it("does not count or rerun trials the sweep stopped early as failures", () => {
    const j = job(sweep, ["SUCCEEDED", "CANCELLED", "FAILED", "CANCELLED"]);
    j.children![1]!.error = "Stopped early: best loss 1.02 by step 8 was higher than the median 0.0751 of 3 other trials.";
    j.children![3]!.error = "cancelled by its submitter";
    expect(pieceCounts(j)).toEqual({ ok: 1, failed: 2, stopped: 1, total: 4, noun: "trial" });
    expect(failedOnly(j)!.spec.plan).toEqual({ ...sweep, trials: [2, 3] });
    const onlyStopped = job(sweep, ["SUCCEEDED", "SUCCEEDED", "SUCCEEDED", "CANCELLED"]);
    onlyStopped.children![3]!.error = "Stopped early: best loss 1.02 by step 8 was higher than the median 0.0751 of 3 other trials.";
    expect(failedOnly(onlyStopped)).toBeNull();
  });

  it("offers nothing when everything succeeded or the job is not a batch or sweep", () => {
    expect(failedOnly(job(sweep, ["SUCCEEDED", "SUCCEEDED", "SUCCEEDED", "SUCCEEDED"]))).toBeNull();
    expect(pieceCounts({ spec: { plan: null }, children: [] } as unknown as JobView)).toBeNull();
  });

  it("names CSV rows by their values", () => {
    expect(planLabel({ kind: "batch", items: [{ kind: "row", values: { city: "Pune", n: "3", x: "y" } }] }, 0)).toBe("city = Pune, n = 3");
  });
});
