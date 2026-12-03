import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { summarizeEstimate, type EstimateSummary } from "../lib/estimate";
import type { JobSpec } from "../lib/types";
import { Icon } from "./icons";
import { cx } from "./ui";

/**
 * "Where will this run, and how long will it take?" before submitting. Asks the scheduler for a
 * dry run 600 ms after the last change; nothing is submitted or reserved.
 */
export function EstimatePanel({ roomId, spec, tasks }: { roomId: string; spec: JobSpec | null; tasks: number }) {
  const [state, setState] = useState<{ key: string; s: EstimateSummary } | { key: string; error: true } | null>(null);
  const key = spec ? JSON.stringify([roomId, spec, tasks]) : "";
  useEffect(() => {
    if (!spec) return;
    let live = true;
    const t = setTimeout(() => {
      api.estimateJob(roomId, spec)
        .then((r) => live && setState({ key, s: summarizeEstimate(r, tasks) }))
        .catch(() => live && setState({ key, error: true }));
    }, 600);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // `key` captures every input.
  }, [key]);
  if (!spec) return null;
  const current = state?.key === key ? state : null;
  if (current && "error" in current) return null; // older control plane without estimates: say nothing
  const s = current && "s" in current ? current.s : null;
  return (
    <div className={cx("flex items-start gap-2.5 rounded-[6px] px-3 py-2.5 text-xs", s && !s.ok ? "bg-warm/10" : "bg-surface-2")} aria-live="polite">
      <span className={cx("mt-px", s && !s.ok ? "text-warm" : "text-ink-2")}>{s ? (s.ok ? <Icon.Info size={14} /> : <Icon.Alert size={14} />) : <Icon.Spinner size={14} />}</span>
      <div className="min-w-0">
        <div className="font-medium text-ink">{s ? s.headline : "Estimating…"}</div>
        {s?.detail && <div className="mt-0.5 text-ink-2">{s.detail}</div>}
      </div>
    </div>
  );
}
