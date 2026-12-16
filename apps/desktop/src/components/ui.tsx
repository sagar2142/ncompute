import { Fragment, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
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

const STATUS: Record<HealthState, { label: string; fg: string; bg: string; icon: ReactNode }> = {
  HEALTHY: { label: "Healthy", fg: "text-ok", bg: "bg-ok-soft", icon: <IconCheck /> },
  WARM: { label: "Warm", fg: "text-warm", bg: "bg-warm-soft", icon: <IconThermo /> },
  THROTTLING: { label: "Throttling", fg: "text-throttle", bg: "bg-throttle-soft", icon: <IconDown /> },
  CRITICAL: { label: "Critical", fg: "text-critical", bg: "bg-critical-soft", icon: <IconStop /> },
  UNAVAILABLE: { label: "Unavailable", fg: "text-na", bg: "bg-na-soft", icon: <IconUnknown /> },
};

/** Status is never color alone: icon + label, always. A tinted tag with no outline. */
export function StatusBadge({ state, size = "sm" }: { state: HealthState | null | undefined; size?: "sm" | "md" }) {
  const s = STATUS[state ?? "UNAVAILABLE"];
  return (
    <span
      className={cx(
        "inline-flex items-center gap-1.5 rounded-[4px] font-medium whitespace-nowrap",
        s.bg,
        size === "sm" ? "h-[22px] px-1.5 text-[11px]" : "h-8 px-2.5 text-xs",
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
  const c = tone === "accent" ? "bg-accent-soft text-ink" : tone === "warn" ? "bg-warm-soft text-ink" : "bg-surface-3 text-ink-2";
  return (
    <span title={title} className={cx("inline-flex h-5 items-center rounded-[4px] px-1.5 text-[11px] font-medium whitespace-nowrap", c)}>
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

/**
 * Every page: the same width, gutters and header, in line with the tabs above it. The page is a
 * container: its parts react to the room the page really has (the sidebar can be open or folded),
 * not to the size of the window. Two columns need 820 px, three 1200 px.
 */
export const pageWidth = "mx-auto w-full max-w-[1480px] px-4 sm:px-8";

export function Page({ title, subtitle, actions, children, back }: { title: string; subtitle?: ReactNode; actions?: ReactNode; children: ReactNode; back?: ReactNode }) {
  return (
    <div className={cx(pageWidth, "@container/page pb-10 pt-6")}>
      {back && <div className="mb-3">{back}</div>}
      <header className="mb-5">
        <div className="flex min-h-8 flex-wrap items-center justify-between gap-x-6 gap-y-3">
          <h1 className="min-w-0 text-[22px] font-semibold leading-tight tracking-[-0.015em] text-ink">{title}</h1>
          {actions && <div className="flex min-w-0 flex-wrap items-center gap-2">{actions}</div>}
        </div>
        {subtitle && <p className="mt-1 max-w-[110ch] text-[13px] text-ink-2">{subtitle}</p>}
      </header>
      <div className="flex flex-col gap-5">{children}</div>
    </div>
  );
}

/**
 * Main + side column, aligned to the page grid (the Engine page layout). Both columns end on
 * the same line: a single card stretches, and in a Stack the last card takes up the rest.
 */
export function Columns({ children, side = "wide" }: { children: ReactNode; side?: "wide" | "even" }) {
  return <div className={cx("grid grid-cols-1 items-stretch gap-5", side === "even" ? "@min-[820px]:grid-cols-2" : "@min-[820px]:grid-cols-[minmax(0,1.35fr)_minmax(0,1fr)]")}>{children}</div>;
}

export function Stack({ children }: { children: ReactNode }) {
  return <div className="flex min-w-0 flex-col gap-5 [&>:last-child]:flex-1">{children}</div>;
}

export function Card({ title, aside, children, className, pad = true }: { title?: ReactNode; aside?: ReactNode; children: ReactNode; className?: string; pad?: boolean }) {
  return (
    <section className={cx("panel flex min-w-0 flex-col", className)}>
      {(title || aside) && (
        <div className="flex min-h-12 flex-wrap items-center justify-between gap-x-3 gap-y-2 border-b border-line/40 px-5 py-2">
          <h2 className="min-w-0 text-[13px] font-semibold text-ink [overflow-wrap:anywhere]">{title}</h2>
          {aside && <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs text-ink-2">{aside}</div>}
        </div>
      )}
      <div className={cx("min-h-0 flex-1", pad && "p-5")}>{children}</div>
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
  const c = cols === 2 ? "@min-[820px]:grid-cols-2" : cols === 3 ? "@min-[820px]:grid-cols-3" : "@min-[440px]:grid-cols-2 @min-[820px]:grid-cols-4";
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
      {/* No sliding to the new value: it made the app draw 100 frames a second for half of every two seconds. */}
      {value !== null && <div className={cx("h-full rounded-[2px]", fill)} style={{ width: `${f * 100}%` }} />}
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
          <dd className="num min-w-0 text-ink [overflow-wrap:anywhere]">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Empty({ title, children, action }: { title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-center justify-center gap-2 rounded-[var(--radius)] bg-surface-2 px-6 py-10 text-center">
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
    <span className="rounded-[4px] bg-throttle-soft px-1.5 py-px text-[10px] font-semibold tracking-wide text-ink" title="Values overridden by the fault-injection harness">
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
    primary: "bg-accent text-accent-fg hover:bg-accent-hover",
    secondary: "bg-surface-3 text-ink hover:bg-line-strong/60",
    danger: "bg-critical-soft text-critical hover:bg-critical/20",
    stop: "bg-stop text-stop-text hover:bg-stop-hover",
    ghost: "bg-transparent text-ink-2 hover:bg-surface-3 hover:text-ink",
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
        "inline-flex items-center justify-center gap-1.5 rounded-[6px] font-medium whitespace-nowrap transition-colors disabled:cursor-not-allowed disabled:opacity-50",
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

/** Filled field, no outline; focus shows a ring. */
export const inputClass =
  "h-9 w-full rounded-[6px] bg-surface-3 px-3 text-[13px] text-ink placeholder:text-ink-3 transition-colors hover:bg-line-strong/40 focus:bg-surface focus:outline-none focus:ring-2 focus:ring-accent/40";

/** On/off switch with square corners and no outline. */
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
        "relative inline-flex h-5 w-9 shrink-0 items-center rounded-[4px] transition-colors disabled:opacity-50",
        checked ? "bg-accent" : "bg-line-strong",
      )}
    >
      <span className={cx("inline-block size-3.5 rounded-[2px] bg-white shadow-sm transition-transform", checked ? "translate-x-[19px]" : "translate-x-[3px]")} />
    </button>
  );
}

/** Mutually exclusive options (square segments). */
export function Segmented<T extends string>({ value, options, onChange, label, size = "md" }: { value: T; options: { value: T; label: ReactNode; title?: string }[]; onChange: (v: T) => void; label: string; size?: "sm" | "md" }) {
  return (
    <div role="radiogroup" aria-label={label} className="inline-flex w-full rounded-[6px] bg-surface-3 p-0.5">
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
            value === o.value ? "bg-raised text-ink shadow-sm" : "text-ink-3 hover:text-ink",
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
        <div role="menu" className={cx("absolute top-[calc(100%+6px)] z-40 min-w-[240px] rounded-[var(--radius)] bg-raised p-1 shadow-xl", align === "right" ? "right-0" : "left-0")}>
          {children(() => setOpen(false))}
        </div>
      )}
    </div>
  );
}

export function MenuItem({ children, onClick, danger, icon }: { children: ReactNode; onClick: () => void; danger?: boolean; icon?: ReactNode }) {
  return (
    <button role="menuitem" onClick={onClick} className={cx("flex w-full items-center gap-2.5 rounded-[6px] px-2.5 py-2 text-left text-[13px] hover:bg-surface-3", danger ? "text-critical" : "text-ink")}>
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

/** Determinate (value/max) progress, or a moving bar for a short wait. Not for something that can take hours: the movement keeps the graphics busy. */
export function Progress({ value, max, tone = "accent" }: { value?: number; max?: number; tone?: "accent" | "ok" }) {
  const f = value !== undefined && max ? Math.min(1, Math.max(0, value / max)) : null;
  return (
    <div className="h-1.5 overflow-hidden rounded-[2px] bg-surface-3" role="progressbar" aria-valuenow={f === null ? undefined : Math.round(f * 100)} aria-valuemin={0} aria-valuemax={100}>
      {f === null ? (
        <div className={cx("nc-indeterminate h-full w-1/3 rounded-[2px]", tone === "ok" ? "bg-ok" : "bg-accent")} />
      ) : (
        <div className={cx("h-full rounded-[2px]", tone === "ok" ? "bg-ok" : "bg-accent")} style={{ width: `${f * 100}%` }} />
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
    <div className="flex items-stretch overflow-hidden rounded-[6px] bg-surface-3">
      <div className={cx("min-w-0 flex-1 select-all px-3 py-2 text-[13px] text-ink [overflow-wrap:anywhere]", mono && "font-mono tracking-wide")} aria-label={label}>
        {/* A join code or an ID wraps after a dash, not in the middle of a group. */}
        {value.split("-").map((part, i, all) => (
          <Fragment key={i}>
            {part}
            {i < all.length - 1 && <>-<wbr /></>}
          </Fragment>
        ))}
      </div>
      <button type="button" onClick={copy} className="flex shrink-0 items-center gap-1.5 px-3 text-xs font-medium text-ink-2 hover:bg-line-strong/60 hover:text-ink">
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
  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 sm:p-6" onMouseDown={(e) => e.target === e.currentTarget && onClose?.()}>
      <div role="dialog" aria-modal aria-label={title} className="flex max-h-full w-full flex-col rounded-[var(--radius)] bg-surface shadow-2xl" style={{ maxWidth: width }}>
        <div className="flex shrink-0 items-center justify-between gap-3 border-b border-line px-5 py-3.5">
          <h2 className="text-[15px] font-semibold text-ink">{title}</h2>
          {onClose && (
            <button onClick={onClose} className="rounded-[4px] p-1 text-ink-3 hover:bg-surface-2 hover:text-ink" aria-label="Close">
              <Icon.X />
            </button>
          )}
        </div>
        <div className="@container min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
        {footer && <div className="flex shrink-0 flex-wrap justify-end gap-2 border-t border-line px-5 py-3">{footer}</div>}
      </div>
    </div>,
    document.body,
  );
}

/** Friendly names for the standard job environments. */
export function imageLabel(ref: string): { name: string; detail: string } {
  if (ref.includes("cu1")) return { name: "PyTorch with CUDA", detail: "GPU jobs" };
  if (ref.includes("worker-pytorch")) return { name: "PyTorch", detail: "CPU machine learning" };
  if (ref.includes("worker-python")) return { name: "Python", detail: "Python and Bash jobs" };
  if (ref.includes("worker-node")) return { name: "Node.js", detail: "JavaScript jobs" };
  if (ref.includes("egress-proxy")) return { name: "Network gate", detail: "Filters internet access for jobs" };
  return { name: ref, detail: "" };
}
