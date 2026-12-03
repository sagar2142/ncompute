import { useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "./icons";
import type { Confidence, HealthState } from "../lib/types";

/*
 * Building blocks (ADR-0010). One shape language everywhere: cards 8px, controls 6px,
 * tags 4px, bars 2px. No pill or capsule shapes.
 */

export function cx(...c: (string | false | null | undefined)[]): string {
  return c.filter(Boolean).join(" ");
}

// ------------------------------------------------------------------ status

const STATUS: Record<HealthState, { label: string; fg: string; bg: string; line: string; icon: ReactNode }> = {
  HEALTHY: { label: "Healthy", fg: "text-ok", bg: "bg-ok-soft", line: "border-ok/30", icon: <IconCheck /> },
  WARM: { label: "Warm", fg: "text-warm", bg: "bg-warm-soft", line: "border-warm/40", icon: <IconThermo /> },
  THROTTLING: { label: "Throttling", fg: "text-throttle", bg: "bg-throttle-soft", line: "border-throttle/40", icon: <IconDown /> },
  CRITICAL: { label: "Critical", fg: "text-critical", bg: "bg-critical-soft", line: "border-critical/40", icon: <IconStop /> },
  UNAVAILABLE: { label: "Unavailable", fg: "text-na", bg: "bg-na-soft", line: "border-line-strong", icon: <IconUnknown /> },
};

/** Status is never color alone: icon + label, always. A square-cornered tag. */
export function StatusBadge({ state, size = "sm" }: { state: HealthState | null | undefined; size?: "sm" | "md" }) {
  const s = STATUS[state ?? "UNAVAILABLE"];
  return (
    <span
      className={cx(
        "inline-flex items-center gap-1.5 rounded-[4px] border font-medium whitespace-nowrap",
        s.bg,
        s.line,
        size === "sm" ? "h-[22px] px-1.5 text-[11px]" : "h-7 px-2 text-xs",
      )}
    >
      <span className={cx("inline-flex", s.fg)} aria-hidden>
        {s.icon}
      </span>
      <span className="text-ink">{s.label}</span>
    </span>
  );
}

/** A neutral square tag (roles, "this computer", counts). */
export function Tag({ children, tone = "neutral", title }: { children: ReactNode; tone?: "neutral" | "accent" | "warn"; title?: string }) {
  const c = tone === "accent" ? "border-accent/30 bg-accent-soft text-ink" : tone === "warn" ? "border-warm/40 bg-warm-soft text-ink" : "border-line-strong bg-surface-2 text-ink-2";
  return (
    <span title={title} className={cx("inline-flex h-5 items-center rounded-[4px] border px-1.5 text-[11px] font-medium whitespace-nowrap", c)}>
      {children}
    </span>
  );
}

export function ConfidenceNote({ c }: { c: Confidence }) {
  if (c === "high") return null;
  const text = c === "none" ? "no sensors" : c === "low" ? "limited sensors" : "partial sensors";
  return <span className="text-[11px] text-ink-3">· {text}</span>;
}

/** Small square status marker. */
export function Dot({ tone }: { tone: "ok" | "na" | "critical" | "warn" }) {
  const c = tone === "ok" ? "bg-ok" : tone === "critical" ? "bg-critical" : tone === "warn" ? "bg-throttle" : "bg-na";
  return <span className={cx("inline-block size-2 shrink-0 rounded-[2px]", c)} aria-hidden />;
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

/** Every page: the same width, gutters and header. */
export function Page({ title, subtitle, actions, children, back }: { title: string; subtitle?: ReactNode; actions?: ReactNode; children: ReactNode; back?: ReactNode }) {
  return (
    <div className="mx-auto w-full max-w-[1200px] px-8 pb-12 pt-7">
      {back && <div className="mb-3">{back}</div>}
      <header className="mb-6 flex flex-wrap items-end justify-between gap-x-6 gap-y-3">
        <div className="min-w-0">
          <h1 className="text-[22px] font-semibold leading-tight tracking-[-0.015em] text-ink">{title}</h1>
          {subtitle && <p className="mt-1 text-[13px] text-ink-2">{subtitle}</p>}
        </div>
        {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
      </header>
      <div className="flex flex-col gap-5">{children}</div>
    </div>
  );
}

/** Main + side column, aligned to the page grid (the Engine page layout). */
export function Columns({ children, side = "wide" }: { children: ReactNode; side?: "wide" | "even" }) {
  return <div className={cx("grid grid-cols-1 items-start gap-5", side === "even" ? "lg:grid-cols-2" : "lg:grid-cols-[minmax(0,1.35fr)_minmax(0,1fr)]")}>{children}</div>;
}

export function Stack({ children }: { children: ReactNode }) {
  return <div className="flex min-w-0 flex-col gap-5">{children}</div>;
}

export function Card({ title, aside, children, className, pad = true }: { title?: ReactNode; aside?: ReactNode; children: ReactNode; className?: string; pad?: boolean }) {
  return (
    <section className={cx("panel min-w-0", className)}>
      {(title || aside) && (
        <div className="flex min-h-11 items-center justify-between gap-3 border-b border-line/40 px-5 py-2.5">
          <h2 className="min-w-0 truncate text-[13px] font-semibold text-ink">{title}</h2>
          {aside && <div className="flex shrink-0 items-center gap-2 text-xs text-ink-2">{aside}</div>}
        </div>
      )}
      <div className={pad ? "p-5" : undefined}>{children}</div>
    </section>
  );
}

/** Tables scroll inside their card, never the page. */
export function TableWrap({ children }: { children: ReactNode }) {
  return <div className="max-w-full overflow-x-auto">{children}</div>;
}

export const th = "px-5 py-2.5 text-left text-xs font-medium text-ink-2 whitespace-nowrap";
export const td = "px-5 py-2.5 align-middle";

export function Grid({ cols = 4, children }: { cols?: 2 | 3 | 4; children: ReactNode }) {
  const c = cols === 2 ? "lg:grid-cols-2" : cols === 3 ? "lg:grid-cols-3" : "sm:grid-cols-2 xl:grid-cols-4";
  return <div className={cx("grid grid-cols-1 gap-5", c)}>{children}</div>;
}

/** Stat tile: label · value · optional sub-line. */
export function Stat({ label, value, sub, tone, icon }: { label: string; value: ReactNode; sub?: ReactNode; tone?: HealthState; icon?: ReactNode }) {
  return (
    <div className="panel min-w-0 px-5 py-4">
      <div className="flex items-center justify-between gap-2">
        <span className="flex items-center gap-2 text-xs text-ink-2">
          {icon && <span className="text-ink-3">{icon}</span>}
          {label}
        </span>
        {tone && <StatusBadge state={tone} />}
      </div>
      <div className="num mt-1.5 truncate text-[22px] font-semibold tracking-[-0.01em] text-ink">{value}</div>
      {sub && <div className="mt-0.5 truncate text-xs text-ink-3">{sub}</div>}
    </div>
  );
}

/** Horizontal bar (2px corners). */
export function Bar({ value, max = 100, tone = "series", height = 6 }: { value: number | null; max?: number; tone?: "series" | "accent" | "ok" | "warn" | "critical"; height?: number }) {
  const f = value === null || max <= 0 ? 0 : Math.min(1, Math.max(0, value / max));
  const fill = { series: "bg-[var(--series)]", accent: "bg-accent", ok: "bg-ok", warn: "bg-throttle", critical: "bg-critical" }[tone];
  return (
    <div className="w-full overflow-hidden rounded-[2px] bg-surface-3" style={{ height }} role="meter" aria-valuenow={Math.round(f * 100)} aria-valuemin={0} aria-valuemax={100}>
      {value !== null && <div className={cx("h-full rounded-[2px] transition-[width] duration-500", fill)} style={{ width: `${f * 100}%` }} />}
    </div>
  );
}

/** Labelled meter. */
export function Meter({ value, max, label, detail, tone }: { value: number; max: number; label: string; detail?: string; tone?: "series" | "accent" | "ok" | "warn" | "critical" }) {
  return (
    <div>
      <div className="mb-1.5 flex items-baseline justify-between gap-3 text-xs">
        <span className="text-ink-2">{label}</span>
        <span className="num truncate text-ink">{detail}</span>
      </div>
      <Bar value={value} max={max} tone={tone} />
    </div>
  );
}

export function KV({ rows }: { rows: [ReactNode, ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[minmax(110px,max-content)_minmax(0,1fr)] gap-x-6 gap-y-2 text-[13px]">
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

/**
 * Inline message. No border: a faint tint that blends into the card, with the colour only on the
 * icon. Warnings and errors share the amber "warm" colour; the icon and text say which it is.
 */
export function Notice({ tone = "info", children }: { tone?: "info" | "warn" | "error" | "ok"; children: ReactNode }) {
  const alert = tone === "error" || tone === "warn";
  const c = alert ? "bg-warm/10" : tone === "ok" ? "bg-ok/10" : "bg-surface-2";
  const icon = alert ? <Icon.Alert size={14} /> : tone === "ok" ? <Icon.Check size={14} /> : <Icon.Info size={14} />;
  const ic = alert ? "text-warm" : tone === "ok" ? "text-ok" : "text-ink-3";
  return (
    <div className={cx("flex gap-2.5 rounded-[6px] px-3 py-2.5 text-xs leading-relaxed text-ink", c)} role={tone === "error" ? "alert" : undefined}>
      <span className={cx("mt-px shrink-0", ic)}>{icon}</span>
      <div className="select-text min-w-0">{children}</div>
    </div>
  );
}

export function SimulatedTag() {
  return (
    <span className="rounded-[4px] border border-throttle px-1.5 py-px text-[10px] font-semibold tracking-wide text-ink" title="Values overridden by the fault-injection harness">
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
  "aria-label": ariaLabel,
  size = "md",
  full,
  "aria-pressed": pressed,
}: {
  children: ReactNode;
  onClick?: () => void;
  variant?: "primary" | "secondary" | "danger" | "stop" | "ghost";
  disabled?: boolean;
  type?: "button" | "submit";
  title?: string;
  "aria-label"?: string;
  size?: "md" | "lg";
  full?: boolean;
  "aria-pressed"?: boolean;
}) {
  const v = {
    primary: "bg-accent text-accent-fg hover:bg-accent-hover border-transparent",
    secondary: "bg-surface text-ink border-line-strong hover:bg-surface-2",
    danger: "bg-surface text-critical border-critical/50 hover:bg-critical-soft",
    stop: "bg-stop text-stop-text hover:bg-stop-hover border-transparent",
    ghost: "bg-transparent text-ink-2 border-transparent hover:bg-surface-2 hover:text-ink",
  }[variant];
  return (
    <button
      type={type}
      title={title}
      aria-label={ariaLabel}
      aria-pressed={pressed}
      disabled={disabled}
      onClick={onClick}
      className={cx(
        "inline-flex items-center justify-center gap-1.5 rounded-[6px] border font-medium whitespace-nowrap transition-colors disabled:cursor-not-allowed disabled:opacity-50",
        size === "lg" ? "h-10 px-4 text-[14px]" : "h-8 px-3 text-[13px]",
        full && "w-full",
        v,
      )}
    >
      {children}
    </button>
  );
}

export function Field({ label, hint, children, error }: { label: string; hint?: ReactNode; children: ReactNode; error?: string | null }) {
  return (
    <label className="flex flex-col gap-1.5">
      <span className="text-xs font-medium text-ink">{label}</span>
      {children}
      {error ? <span className="text-[11px] text-critical">{error}</span> : hint && <span className="text-[11px] text-ink-3">{hint}</span>}
    </label>
  );
}

export const inputClass =
  "h-9 w-full rounded-[6px] border border-line-strong bg-surface px-3 text-[13px] text-ink placeholder:text-ink-3 focus:border-accent focus:outline-none focus:ring-2 focus:ring-accent/20";

/** On/off switch with square corners. */
export function Toggle({ checked, onChange, label, disabled }: { checked: boolean; onChange: (v: boolean) => void; label: string; disabled?: boolean }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cx(
        "relative inline-flex h-5 w-9 shrink-0 items-center rounded-[4px] border transition-colors disabled:opacity-50",
        checked ? "border-accent bg-accent" : "border-line-strong bg-surface-3",
      )}
    >
      <span className={cx("inline-block size-3.5 rounded-[2px] shadow-sm transition-transform", checked ? "translate-x-[18px] bg-white" : "translate-x-[2px] bg-ink-3")} />
    </button>
  );
}

/** Mutually exclusive options (square segments). */
export function Segmented<T extends string>({ value, options, onChange, label, size = "md" }: { value: T; options: { value: T; label: ReactNode; title?: string }[]; onChange: (v: T) => void; label: string; size?: "sm" | "md" }) {
  return (
    <div role="radiogroup" aria-label={label} className="inline-flex w-full rounded-[6px] border border-line-strong bg-surface-2 p-0.5">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          title={o.title}
          onClick={() => onChange(o.value)}
          className={cx(
            "flex flex-1 items-center justify-center gap-1.5 rounded-[4px] font-medium transition-colors",
            size === "sm" ? "h-6 text-[11px]" : "h-8 text-[13px]",
            value === o.value ? "bg-surface text-ink shadow-sm ring-1 ring-inset ring-line-strong" : "text-ink-3 hover:text-ink",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

/** Initials in a square. */
export function Avatar({ name, size = 28 }: { name: string; size?: number }) {
  const initials = name
    .split(/[\s@._-]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((p) => p[0]!.toUpperCase())
    .join("");
  return (
    <span className="inline-flex shrink-0 items-center justify-center rounded-[6px] bg-accent font-semibold text-accent-fg" style={{ width: size, height: size, fontSize: size * 0.4 }} aria-hidden>
      {initials || "?"}
    </span>
  );
}

/** A menu anchored under its trigger; closes on outside click and Esc. */
export function Menu({ trigger, children, align = "right" }: { trigger: (open: boolean) => ReactNode; children: (close: () => void) => ReactNode; align?: "left" | "right" }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => ref.current && !ref.current.contains(e.target as Node) && setOpen(false);
    const key = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    window.addEventListener("mousedown", down);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("mousedown", down);
      window.removeEventListener("keydown", key);
    };
  }, [open]);
  return (
    <div ref={ref} className="relative">
      <div onClick={() => setOpen((o) => !o)}>{trigger(open)}</div>
      {open && (
        <div role="menu" className={cx("absolute top-[calc(100%+6px)] z-40 min-w-[240px] rounded-[var(--radius)] border border-line bg-surface p-1 shadow-xl", align === "right" ? "right-0" : "left-0")}>
          {children(() => setOpen(false))}
        </div>
      )}
    </div>
  );
}

export function MenuItem({ children, onClick, danger, icon }: { children: ReactNode; onClick: () => void; danger?: boolean; icon?: ReactNode }) {
  return (
    <button role="menuitem" onClick={onClick} className={cx("flex w-full items-center gap-2.5 rounded-[6px] px-2.5 py-2 text-left text-[13px] hover:bg-surface-2", danger ? "text-critical" : "text-ink")}>
      {icon && <span className={danger ? "text-critical" : "text-ink-3"}>{icon}</span>}
      {children}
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
  return <Svg><rect x="2.5" y="2.5" width="11" height="11" rx="2" strokeDasharray="2 2" /></Svg>;
}

// ------------------------------------------------------------------ newer building blocks

/** Determinate (value/max) or indeterminate progress. */
export function Progress({ value, max, tone = "accent" }: { value?: number; max?: number; tone?: "accent" | "ok" }) {
  const f = value !== undefined && max ? Math.min(1, Math.max(0, value / max)) : null;
  return (
    <div className="h-1.5 overflow-hidden rounded-[2px] bg-surface-3" role="progressbar" aria-valuenow={f === null ? undefined : Math.round(f * 100)} aria-valuemin={0} aria-valuemax={100}>
      {f === null ? (
        <div className={cx("nc-indeterminate h-full w-1/3 rounded-[2px]", tone === "ok" ? "bg-ok" : "bg-accent")} />
      ) : (
        <div className={cx("h-full rounded-[2px] transition-[width] duration-500", tone === "ok" ? "bg-ok" : "bg-accent")} style={{ width: `${f * 100}%` }} />
      )}
    </div>
  );
}

/** Read-only value with a copy button (join codes, safety codes). */
export function CopyField({ value, mono = true, label }: { value: string; mono?: boolean; label?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      /* clipboard unavailable: the text is selectable */
    }
  };
  return (
    <div className="flex items-stretch overflow-hidden rounded-[6px] border border-line-strong bg-surface-2">
      <div className={cx("min-w-0 flex-1 select-all break-all px-3 py-2 text-[13px] text-ink", mono && "font-mono tracking-wide")} aria-label={label}>
        {value}
      </div>
      <button type="button" onClick={copy} className="flex shrink-0 items-center gap-1.5 border-l border-line-strong px-3 text-xs font-medium text-ink-2 hover:bg-surface-3 hover:text-ink">
        {copied ? <Icon.Check size={14} /> : <Icon.Copy size={14} />}
        {copied ? "Copied" : "Copy"}
      </button>
    </div>
  );
}

/** Centered dialog with a dimmed backdrop. Esc and the backdrop close it. */
export function Modal({ title, onClose, children, footer, width = 520 }: { title: string; onClose?: () => void; children: ReactNode; footer?: ReactNode; width?: number }) {
  useEffect(() => {
    if (!onClose) return;
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-6" onMouseDown={(e) => e.target === e.currentTarget && onClose?.()}>
      <div role="dialog" aria-modal aria-label={title} className="w-full rounded-[var(--radius)] border border-line bg-surface shadow-2xl" style={{ maxWidth: width }}>
        <div className="flex items-center justify-between border-b border-line px-5 py-3.5">
          <h2 className="text-[15px] font-semibold text-ink">{title}</h2>
          {onClose && (
            <button onClick={onClose} className="rounded-[4px] p-1 text-ink-3 hover:bg-surface-2 hover:text-ink" aria-label="Close">
              <Icon.X />
            </button>
          )}
        </div>
        <div className="px-5 py-4">{children}</div>
        {footer && <div className="flex justify-end gap-2 border-t border-line px-5 py-3">{footer}</div>}
      </div>
    </div>
  );
}

/** Friendly names for the standard job environments. */
export function imageLabel(ref: string): { name: string; detail: string } {
  if (ref.includes("cu1")) return { name: "PyTorch with CUDA", detail: "GPU jobs" };
  if (ref.includes("worker-pytorch")) return { name: "PyTorch", detail: "CPU machine learning" };
  if (ref.includes("worker-python")) return { name: "Python", detail: "General jobs" };
  if (ref.includes("egress-proxy")) return { name: "Network gate", detail: "Filters internet access for jobs" };
  return { name: ref, detail: "" };
}
