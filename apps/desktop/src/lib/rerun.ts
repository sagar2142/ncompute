/**
 * Batches and sweeps whose items or trials did not all succeed: how they ended, and a copy of
 * the job that runs only the ones that did not succeed. Pure, for the job view and the alerts.
 */
import type { BatchItem, JobPlan, JobState, JobView } from "./types";

export type PieceCounts = { ok: number; failed: number; total: number; noun: "item" | "trial" };

type PlanJob = Pick<JobView, "spec" | "children">;
const NOT_OK: JobState[] = ["FAILED", "CANCELLED"];

/** How the items or trials of a batch or sweep ended; null for other jobs or before they exist. */
export function pieceCounts(job: PlanJob): PieceCounts | null {
  const plan = job.spec.plan;
  const pieces = (job.children ?? []).filter((c) => c.kind === "partition");
  if (!plan || !pieces.length) return null;
  return {
    ok: pieces.filter((c) => c.state === "SUCCEEDED").length,
    failed: pieces.filter((c) => NOT_OK.includes(c.state)).length,
    total: pieces.length,
    noun: plan.kind === "sweep" ? "trial" : "item",
  };
}

/** Positions (in the job's plan) of the items or trials that failed or were cancelled. */
export function failedPieces(job: PlanJob): number[] {
  return (job.children ?? [])
    .filter((c) => c.kind === "partition" && NOT_OK.includes(c.state) && c.partition != null)
    .map((c) => c.partition!)
    .sort((a, b) => a - b);
}

/** The same job, limited to its items or trials that did not succeed; null if there are none. */
export function failedOnly(job: JobView): JobView | null {
  const plan = job.spec.plan;
  const failed = failedPieces(job);
  if (!plan || !failed.length) return null;
  let next: JobPlan;
  if (plan.kind === "batch") {
    const items = failed.map((i) => plan.items[i]).filter((item): item is BatchItem => !!item);
    if (items.length !== failed.length) return null;
    next = { kind: "batch", items };
  } else {
    // A rerun of a rerun: positions refer to the trials that job ran.
    const trials = failed.map((i) => (plan.trials ? plan.trials[i] : i));
    if (trials.some((t) => t === undefined)) return null;
    next = { ...plan, trials: trials as number[] };
  }
  return { ...job, spec: { ...job.spec, plan: next, partitions: failed.length } };
}

/** "3 items", "1 trial". */
export function pieces(n: number, noun: PieceCounts["noun"]): string {
  return `${n} ${noun}${n === 1 ? "" : "s"}`;
}
