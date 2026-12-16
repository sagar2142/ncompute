import { useState } from "react";
import { explainWaiting, type Fixer, type WaitingExplanation } from "../lib/explain";
import { Icon } from "./icons";
import { Tag } from "./ui";

const WHO: Record<Fixer, { label: string; tone: "accent" | "warn" | "neutral" }> = {
  you: { label: "You can change this", tone: "accent" },
  owner: { label: "Owner can change this", tone: "warn" },
  wait: { label: "Clears by itself", tone: "neutral" },
};

/** One line for the jobs table: the plain-language headline. */
export function waitingHeadline(raw: string): string {
  return explainWaiting(raw).headline;
}

/** "Why is my job waiting?": per computer, what blocks it and who can fix it. */
export function WaitingExplainer({ reason }: { reason: string }) {
  const e = explainWaiting(reason);
  const [raw, setRaw] = useState(false);
  return (
    <section className="panel min-w-0" aria-label="Why this job is waiting">
      <div className="flex flex-col gap-3 p-5">
        <div className="flex items-start gap-2.5">
          <span className="mt-0.5 text-warm"><Icon.Alert size={16} /></span>
          <div className="min-w-0">
            <h2 className="text-[13px] font-semibold text-ink">Why is this job waiting?</h2>
            <p className="mt-0.5 text-[13px] text-ink-2">{e.headline}</p>
          </div>
        </div>
        <WaitingReasons explained={e} />
        <button type="button" className="self-start text-xs text-ink-3 hover:text-ink" onClick={() => setRaw((v) => !v)} aria-expanded={raw}>
          {raw ? "Hide scheduler details" : "Show scheduler details"}
        </button>
        {raw && <p className="rounded-[6px] bg-surface-2 px-3 py-2 font-mono text-[11px] text-ink-2">{e.raw}</p>}
      </div>
    </section>
  );
}

/** Computer by computer, what blocks it and who can change that. */
export function WaitingReasons({ explained: e }: { explained: WaitingExplanation }) {
  if (e.devices.length === 0) return null;
  return (
    <ul className="flex flex-col divide-y divide-line rounded-[6px] bg-surface-2">
      {e.devices.map((d) => (
        <li key={d.name} className="px-3 py-2.5">
          <div className="text-[13px] font-medium text-ink">{d.name}</div>
          <ul className="mt-1 flex flex-col gap-1.5">
            {d.reasons.map((r, i) => (
              <li key={i} className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 text-xs">
                <span className="text-ink-2">
                  {d.name} {r.text}.{r.fix && <span className="text-ink"> {r.fix}</span>}
                </span>
                <Tag tone={WHO[r.who].tone}>{WHO[r.who].label}</Tag>
              </li>
            ))}
          </ul>
        </li>
      ))}
      {e.more > 0 && <li className="px-3 py-2 text-xs text-ink-3">…and {e.more} more {e.more === 1 ? "computer" : "computers"}</li>}
    </ul>
  );
}
