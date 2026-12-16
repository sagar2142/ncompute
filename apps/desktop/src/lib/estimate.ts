import { explainWaiting } from "./explain";
import { duration } from "./format";
import type { Decision } from "./types";

/** `POST /v1/rooms/{id}/jobs/estimate`: dry-run placement, nothing is submitted. */
export interface EstimateResponse {
  decision: Decision;
  runtime_known: boolean;
  tasks: number;
  /** Automatic split: how many partitions the job would run as now (1: not split). */
  split?: SplitChoice;
  /** Its packages must be installed first and no computer can do that now: what it would say while waiting. */
  packages_wait?: string;
}

export interface SplitChoice {
  partitions: number;
  /** Estimated completion on the best single computer; null when none can take it now. */
  ect_one_s: number | null;
  ect_s: number | null;
  computers: number;
  summary: string;
}

export interface EstimateSummary {
  ok: boolean;
  headline: string;
  detail: string | null;
}

/**
 * Plain-language estimate from the scheduler's own numbers (estimated completion time, ECT).
 * Parallel jobs: tasks spread over the eligible computers, fastest first, so the job takes about
 * ceil(tasks / computers) rounds of the slowest computer used. This is the scheduler's model,
 * not a promise, and the wording says "about".
 */
export function summarizeEstimate(r: EstimateResponse, tasks: number): EstimateSummary {
  const d = r.decision;
  if (d.chosen && r.packages_wait) return { ...noInstaller(r.packages_wait), detail: "Submitting now would wait until one can. An owner can allow it under This PC → Sharing." };
  if (r.split) return summarizeSplit(r.split, d);
  if (!d.chosen) return { ok: false, headline: explainWaiting(d.summary).headline, detail: "Submitting now would wait until a computer can take it." };
  const eligible = d.candidates.filter((c) => c.eligible && c.terms).sort((a, b) => a.terms!.ect_s - b.terms!.ect_s);
  const best = eligible.find((c) => c.device_id === d.chosen) ?? eligible[0]!;
  const t = best.terms!;
  const others = eligible.length - 1;
  const pool = `${eligible.length} of ${d.candidates.length} ${d.candidates.length === 1 ? "computer" : "computers"} can run it`;

  if (tasks >= 2) {
    const used = eligible.slice(0, Math.min(tasks, eligible.length));
    const rounds = Math.ceil(tasks / used.length);
    const slowest = used[used.length - 1]!.terms!;
    const startup = slowest.queue_s + slowest.transfer_s + slowest.startup_s;
    const headline = used.length === 1
      ? `All ${tasks} tasks run on ${best.name}, one after another.`
      : `${tasks} tasks run on ${used.length} computers at once.`;
    if (!r.runtime_known) return { ok: true, headline, detail: `${pool}. Add an expected runtime to see when it finishes.` };
    return { ok: true, headline: `${headline} Done in about ${duration(startup + rounds * slowest.compute_s)}.`, detail: pool + "." };
  }

  const where = `Runs on ${best.name}${others > 0 ? ` (${others} other${others === 1 ? "" : "s"} could too)` : ""}`;
  if (!r.runtime_known) {
    return { ok: true, headline: `${where}. Starts in about ${duration(t.queue_s + t.transfer_s + t.startup_s)}.`, detail: "Add an expected runtime to see when it finishes." };
  }
  return { ok: true, headline: `${where}. Done in about ${duration(t.ect_s)}.`, detail: `${pool}.` };
}

/** Where something that runs until it is stopped (a shared model) fits, or what stands in the way. */
export function summarizeFit(r: EstimateResponse): EstimateSummary {
  const d = r.decision;
  const best = d.candidates.find((c) => c.device_id === d.chosen);
  if (!best) return { ok: false, headline: "No computer can take it right now.", detail: obstacles(d.summary) };
  if (r.packages_wait) return noInstaller(r.packages_wait);
  const others = d.candidates.filter((c) => c.eligible).length - 1;
  return { ok: true, headline: `Fits on ${best.name}${others > 0 ? ` (${others} other${others === 1 ? "" : "s"} could take it too)` : ""}.`, detail: null };
}

/** What stands in the way on up to three computers, in one line. */
function obstacles(summary: string): string {
  const e = explainWaiting(summary);
  const why = e.devices.filter((x) => x.reasons.length > 0).slice(0, 3).map((x) => `${x.name} ${x.reasons.map((y) => y.text).join(" and ")}.`);
  return why.length ? why.join(" ") : e.headline;
}

const noInstaller = (wait: string): EstimateSummary => ({ ok: false, headline: "No computer can install its packages right now.", detail: obstacles(wait) });

/** An automatic split, in the scheduler's numbers (06-scheduling.md: split only if ≥ 20% faster). */
function summarizeSplit(c: SplitChoice, d: Decision): EstimateSummary {
  const eligible = d.candidates.filter((x) => x.eligible).length;
  const pool = `${eligible} of ${d.candidates.length} ${d.candidates.length === 1 ? "computer" : "computers"} can run a partition`;
  if (c.ect_one_s == null || c.ect_s == null) {
    return { ok: false, headline: `No computer can take it right now: it would split into ${c.partitions}, one per computer.`, detail: "Submitting now would wait until a computer can take a partition." };
  }
  if (c.partitions > 1) {
    const on = c.computers === 1 ? "1 computer" : `${c.computers} computers`;
    return { ok: true, headline: `Splits into ${c.partitions} partitions on ${on}. Done in about ${duration(c.ect_s)} instead of ${duration(c.ect_one_s)} on one.`, detail: `${pool}.` };
  }
  return { ok: true, headline: `Runs as one partition: splitting would not be at least 20% faster. Done in about ${duration(c.ect_one_s)}.`, detail: `${pool}.` };
}
