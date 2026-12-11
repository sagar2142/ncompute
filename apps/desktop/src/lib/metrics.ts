import type { EarlyStop, JobPlan, RunMetrics } from "./types";

/** Every metric name the runs recorded, the sweep's early-stop metric first. */
export function metricNames(runs: RunMetrics[], first?: string | null): string[] {
  const names = new Set<string>();
  for (const run of runs) for (const name of Object.keys(run.series)) names.add(name);
  const sorted = [...names].sort();
  if (first && names.has(first)) return [first, ...sorted.filter((n) => n !== first)];
  return sorted;
}

/** Whether lower values of a metric are better: the sweep's rule says so, else guess from the name. */
export function lowerIsBetter(metric: string, rule?: EarlyStop | null): boolean {
  if (rule && rule.metric === metric) return rule.goal === "min";
  return /loss|err|mse|mae|rmse|perplex|time|latency|cost|regret/i.test(metric);
}

export interface Summary {
  last: number;
  step: number;
  best: number;
}

/** The last value (and its step) and the best one of a series. */
export function summarize(points: [number, number][], lower: boolean): Summary | null {
  if (!points.length) return null;
  const [step, last] = points[points.length - 1]!;
  const best = points.reduce((b, [, v]) => (lower ? Math.min(b, v) : Math.max(b, v)), lower ? Infinity : -Infinity);
  return { last, step, best };
}

/** The run with the best value of a metric (ties: the first), or null when none recorded it. */
export function bestRun(runs: RunMetrics[], metric: string, lower: boolean): RunMetrics | null {
  let best: { run: RunMetrics; v: number } | null = null;
  for (const run of runs) {
    const s = summarize(run.series[metric] ?? [], lower);
    if (s && (!best || (lower ? s.best < best.v : s.best > best.v))) best = { run, v: s.best };
  }
  return best?.run ?? null;
}

/** A trial the group host stopped early (it fell behind the others). */
export function stoppedEarly(error: string | null | undefined): boolean {
  return !!error?.startsWith("Stopped early");
}

/** The sweep's early-stop rule, if it has one. */
export function earlyStop(plan: JobPlan | null | undefined): EarlyStop | null {
  return plan?.kind === "sweep" ? plan.stop_early ?? null : null;
}
