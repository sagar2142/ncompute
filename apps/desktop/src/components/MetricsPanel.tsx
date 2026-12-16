import { useState } from "react";
import { api } from "../lib/api";
import { planLabel } from "../lib/jobWorkspace";
import { bestRun, earlyStop, lowerIsBetter, metricNames, stoppedEarly, summarize } from "../lib/metrics";
import { usePoll } from "../lib/store";
import type { JobView, RunMetrics } from "../lib/types";
import { fmt, StepChart } from "./StepChart";
import { Card } from "./ui";

const TERMINAL = ["SUCCEEDED", "FAILED", "CANCELLED"];

/** What a job (or each trial of a sweep) recorded with `ncompute.metric`, refreshed while it runs. */
export function useJobMetrics(job: JobView) {
  const running = !TERMINAL.includes(job.state);
  return usePoll(() => api.jobMetrics(job.id), running ? 5000 : 0, [job.id, job.state]);
}

/** One small chart per metric of a single run. */
export function RunMetricsPanel({ runs }: { runs: RunMetrics[] }) {
  const run = runs[0];
  if (!run) return null;
  const names = metricNames(runs);
  if (!names.length) {
    return <Card title="Metrics"><p className="text-xs text-ink-3">Nothing recorded yet. In the job, call <code className="font-mono">ncompute.metric(loss=..., step=epoch)</code>.</p></Card>;
  }
  return (
    <div className="grid gap-5 @min-[640px]:grid-cols-2">
      {names.map((name) => {
        const s = summarize(run.series[name] ?? [], lowerIsBetter(name));
        return (
          <Card key={name} title={<span className="font-mono">{name}</span>}
            aside={s && <span className="num">{fmt(s.last)} at step {s.step} · best {fmt(s.best)}</span>}>
            <StepChart lines={[{ id: run.job_id, label: name, points: run.series[name] ?? [] }]} focus={run.job_id} />
          </Card>
        );
      })}
    </div>
  );
}

/** A sweep's trials on one metric at a time: every curve, the chosen (default: best) one in focus. */
export function TrialMetrics({ job, runs, onStage }: { job: JobView; runs: RunMetrics[]; onStage: (id: string) => void }) {
  const plan = job.spec.plan;
  const rule = earlyStop(plan);
  const names = metricNames(runs, rule?.metric);
  const [picked, setPicked] = useState<string | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  if (!plan || !names.length) return null;
  const metric = picked && names.includes(picked) ? picked : names[0]!;
  const lower = lowerIsBetter(metric, rule);
  const best = bestRun(runs, metric, lower);
  const focused = focus ?? best?.job_id ?? null;
  const errors = new Map((job.children ?? []).map((c) => [c.id, c.error]));
  const label = (r: RunMetrics) => planLabel(plan, r.partition ?? 0);
  const stopped = runs.filter((r) => stoppedEarly(errors.get(r.job_id))).length;
  return (
    <Card title="Metrics by trial" aside={
      <label className="flex items-center gap-2">
        <span className="sr-only">Metric</span>
        <select className="rounded-[6px] bg-surface-2 px-2 py-1 text-xs text-ink" value={metric} onChange={(e) => setPicked(e.target.value)}>
          {names.map((n) => <option key={n} value={n}>{n}{rule?.metric === n ? " · compared for early stopping" : ""}</option>)}
        </select>
      </label>
    }>
      <div className="flex flex-col gap-4">
        {rule && (
          <p className="text-xs text-ink-2">
            Trials whose best <span className="font-mono">{rule.metric}</span> falls behind the median of the others ({rule.goal === "min" ? "lower" : "higher"} is better, from step {rule.after_steps ?? 5}) are stopped early so waiting trials get their computers.
            {stopped > 0 && ` ${stopped} ${stopped === 1 ? "trial was" : "trials were"} stopped early.`}
          </p>
        )}
        <StepChart
          lines={runs.filter((r) => r.series[metric]?.length).map((r) => ({
            id: r.job_id, label: `${label(r)}${r.job_id === best?.job_id ? " (best)" : ""}`, points: r.series[metric]!, dashed: stoppedEarly(errors.get(r.job_id)),
          }))}
          focus={focused} onFocus={setFocus} height={220} />
        <div className="max-h-[320px] overflow-auto">
          <table className="w-full text-left text-xs">
            <thead className="text-ink-2"><tr>
              <th className="p-2 font-medium">Trial</th><th className="p-2 font-medium">State</th>
              <th className="p-2 text-right font-medium">Last</th><th className="p-2 text-right font-medium">Best ({lower ? "lowest" : "highest"})</th>
            </tr></thead>
            <tbody>
              {runs.map((r) => {
                const s = summarize(r.series[metric] ?? [], lower);
                const early = stoppedEarly(errors.get(r.job_id));
                return (
                  <tr key={r.job_id} className={r.job_id === focused ? "bg-surface-2" : "hover:bg-surface-2"} onClick={() => setFocus(r.job_id)}>
                    <td className="p-2"><button type="button" className="text-left text-ink hover:underline" onClick={(e) => { e.stopPropagation(); onStage(r.job_id); }}>{label(r)}</button>{r.job_id === best?.job_id && <span className="ml-2 text-ink-3">best</span>}</td>
                    <td className="p-2 text-ink-2">{early ? "stopped early" : r.state.toLowerCase()}</td>
                    <td className="num p-2 text-right text-ink">{s ? `${fmt(s.last)} @${s.step}` : "—"}</td>
                    <td className="num p-2 text-right text-ink">{s ? fmt(s.best) : "—"}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </Card>
  );
}
