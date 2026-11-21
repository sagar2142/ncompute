import type { ReactNode } from "react";
import type { Confidence, HealthState } from "../lib/types";

export function cx(...c: (string | false | null | undefined)[]): string {
  return c.filter(Boolean).join(" ");
}

// ------------------------------------------------------------------ status

const STATUS: Record<HealthState, { label: string; fg: string; bg: string; icon: ReactNode }> = {
  HEALTHY: { label: "Healthy", fg: "text-ok", bg: "bg-ok-soft", icon: <IconCheck /> },
  WARM: { label: "Warm", fg: "text-warm", bg: "bg-warm-soft", icon: <IconThermo /> },
  THROTTLING: { label: "Throttling", fg: "text-throttle", bg: "bg-throttle-soft", icon: <IconDown /> },
  CRITICAL: { label: "Critical", fg: "text-critical", bg: "bg-critical-soft", icon: <IconStop /> },
  UNAVAILABLE: { label: "Unavailable", fg: "text-na", bg: "bg-na-soft", icon: <IconUnknown /> },
};

/** Status is never color alone: icon + label, always. */
export function StatusBadge({ state, size = "sm" }: { state: HealthState | null | undefined; size?: "sm" | "md" }) {
  const s = STATUS[state ?? "UNAVAILABLE"];
  return (
    <span
      className={cx(
        "inline-flex items-center gap-1.5 rounded-full font-medium whitespace-nowrap",
        s.bg,
        size === "sm" ? "px-2 py-0.5 text-[11px]" : "px-2.5 py-1 text-xs",
      )}
    >
      <span className={cx("inline-flex", s.fg)} aria-hidden>
        {s.icon}
      </span>
      <span className="text-ink">{s.label}</span>
    </span>
  );
}

export function ConfidenceNote({ c }: { c: Confidence }) {
  if (c === "high") return null;
  const text = c === "none" ? "no sensors" : c === "low" ? "limited sensors" : "partial sensors";
  return <span className="text-[11px] text-ink-3">· {text}</span>;
}

export function Dot({ tone }: { tone: "ok" | "na" | "critical" }) {
  const c = tone === "ok" ? "bg-ok" : tone === "critical" ? "bg-critical" : "bg-na";
  return <span className={cx("inline-block size-2 rounded-full", c)} aria-hidden />;
}

export function subsystemLabel(s: { kind: string; index?: number }): string {
  switch (s.kind) {
    case "cpu":
      return "CPU";
    case "gpu":
      return `GPU ${s.index ?? ""}`.trim();
    case "memory":
      return "Memory";
    case "power":
      return "Power";
    case "agent":
      return "Agent";
    default:
      return s.kind;
  }
}

// ------------------------------------------------------------------ layout

export function Page({ title, subtitle, actions, children }: { title: string; subtitle?: ReactNode; actions?: ReactNode; children: ReactNode }) {
  return (
    <div className="mx-auto w-full max-w-[1280px] px-7 py-6">
      <header className="mb-5 flex items-end justify-between gap-4">
        <div>
          <h1 className="text-[20px] font-semibold tracking-[-0.01em] text-ink">{title}</h1>
          {subtitle && <p className="mt-0.5 text-[13px] text-ink-2">{subtitle}</p>}
        </div>
        {actions && <div className="flex items-center gap-2">{actions}</div>}
      </header>
      <div className="flex flex-col gap-4">{children}</div>
    </div>
  );
}

export function Card({ title, aside, children, className, pad = true }: { title?: ReactNode; aside?: ReactNode; children: ReactNode; className?: string; pad?: boolean }) {
  return (
    <section className={cx("rounded-[var(--radius)] border border-line bg-surface shadow-[var(--shadow)]", className)}>
      {(title || aside) && (
        <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2.5">
          <h2 className="text-[13px] font-semibold text-ink">{title}</h2>
          {aside && <div className="flex items-center gap-2 text-xs text-ink-2">{aside}</div>}
        </div>
      )}
      <div className={pad ? "p-4" : undefined}>{children}</div>
    </section>
  );
}

export function Grid({ cols = 4, children }: { cols?: 2 | 3 | 4; children: ReactNode }) {
  const c = cols === 2 ? "lg:grid-cols-2" : cols === 3 ? "lg:grid-cols-3" : "md:grid-cols-2 xl:grid-cols-4";
  return <div className={cx("grid grid-cols-1 gap-4", c)}>{children}</div>;
}

/** Stat tile: label · value · optional sub-line. */
export function Stat({ label, value, sub, tone }: { label: string; value: ReactNode; sub?: ReactNode; tone?: HealthState }) {
  return (
    <div className="rounded-[var(--radius)] border border-line bg-surface px-4 py-3 shadow-[var(--shadow)]">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-ink-2">{label}</span>
        {tone && <StatusBadge state={tone} />}
      </div>
      <div className="mt-1 text-[24px] font-semibold tracking-[-0.01em] text-ink">{value}</div>
      {sub && <div className="mt-0.5 text-xs text-ink-3">{sub}</div>}
    </div>
  );
}

/** Horizontal meter. Fill = used/reserved, track = lighter neutral. */
export function Meter({ value, max, label, detail }: { value: number; max: number; label: string; detail?: string }) {
  const f = max > 0 ? Math.min(1, Math.max(0, value / max)) : 0;
  return (
    <div>
      <div className="mb-1 flex items-baseline justify-between text-xs">
        <span className="text-ink-2">{label}</span>
        <span className="num text-ink">{detail}</span>
      </div>
      <div className="h-2 overflow-hidden rounded-full bg-surface-3" role="meter" aria-valuenow={Math.round(f * 100)} aria-valuemin={0} aria-valuemax={100} aria-label={label}>
        <div className="h-full rounded-full bg-[var(--series)]" style={{ width: `${f * 100}%` }} />
      </div>
    </div>
  );
}

export function KV({ rows }: { rows: [ReactNode, ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[minmax(120px,max-content)_1fr] gap-x-6 gap-y-1.5 text-[13px]">
      {rows.map(([k, v], i) => (
        <div key={i} className="contents">
          <dt className="text-ink-2">{k}</dt>
          <dd className="num min-w-0 truncate text-ink">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Empty({ title, children, action }: { title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-center justify-center gap-2 rounded-[var(--radius)] border border-dashed border-line-strong bg-surface-2 px-6 py-10 text-center">
      <div className="text-[13px] font-semibold text-ink">{title}</div>
      {children && <div className="max-w-[520px] text-xs text-ink-2">{children}</div>}
      {action && <div className="mt-2">{action}</div>}
    </div>
  );
}

export function Notice({ tone = "info", children }: { tone?: "info" | "warn" | "error"; children: ReactNode }) {
  const c = tone === "error" ? "border-critical/40 bg-critical-soft" : tone === "warn" ? "border-throttle/40 bg-throttle-soft" : "border-line bg-surface-2";
  return <div className={cx("rounded-[var(--radius)] border px-3 py-2 text-xs text-ink", c)}>{children}</div>;
}

export function SimulatedTag() {
  return (
    <span className="rounded border border-throttle px-1.5 py-px text-[10px] font-semibold tracking-wide text-ink" title="Values overridden by the fault-injection harness">
      SIMULATED
    </span>
  );
}

// ------------------------------------------------------------------ controls

export function Button({
  children,
  onClick,
  variant = "secondary",
  disabled,
  type = "button",
  title,
}: {
  children: ReactNode;
  onClick?: () => void;
  variant?: "primary" | "secondary" | "danger" | "ghost";
  disabled?: boolean;
  type?: "button" | "submit";
  title?: string;
}) {
  const v = {
    primary: "bg-accent text-accent-fg hover:bg-accent-hover border-transparent",
    secondary: "bg-surface text-ink border-line-strong hover:bg-surface-2",
    danger: "bg-surface text-critical border-critical/50 hover:bg-critical-soft",
    ghost: "bg-transparent text-ink-2 border-transparent hover:bg-surface-2 hover:text-ink",
  }[variant];
  return (
    <button
      type={type}
      title={title}
      disabled={disabled}
      onClick={onClick}
      className={cx("inline-flex h-8 items-center gap-1.5 rounded-md border px-3 text-[13px] font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50", v)}
    >
      {children}
    </button>
  );
}

export function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1">
      <span className="text-xs font-medium text-ink">{label}</span>
      {children}
      {hint && <span className="text-[11px] text-ink-3">{hint}</span>}
    </label>
  );
}

export const inputClass =
  "h-8 rounded-md border border-line-strong bg-surface px-2.5 text-[13px] text-ink placeholder:text-ink-3 focus:border-accent focus:outline-none";

export function Toggle({ checked, onChange, label }: { checked: boolean; onChange: (v: boolean) => void; label: string }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      onClick={() => onChange(!checked)}
      className={cx("relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors", checked ? "bg-accent" : "bg-line-strong")}
    >
      <span className={cx("inline-block size-4 rounded-full bg-white shadow transition-transform", checked ? "translate-x-[18px]" : "translate-x-0.5")} />
    </button>
  );
}

// ------------------------------------------------------------------ icons (16px, stroke)

function Svg({ children }: { children: ReactNode }) {
  return (
    <svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      {children}
    </svg>
  );
}
function IconCheck() {
  return <Svg><path d="M3 8.5l3 3 7-7" /></Svg>;
}
function IconThermo() {
  return <Svg><path d="M8 2v8" /><circle cx="8" cy="12" r="2" /></Svg>;
}
function IconDown() {
  return <Svg><path d="M8 3v10M4 9l4 4 4-4" /></Svg>;
}
function IconStop() {
  return <Svg><path d="M5 2h6l3 3v6l-3 3H5l-3-3V5z" /><path d="M8 5v4M8 11.5v.01" /></Svg>;
}
function IconUnknown() {
  return <Svg><circle cx="8" cy="8" r="6" strokeDasharray="2 2" /></Svg>;
}
