import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";

/** One run's curve of a metric: `[step, value]` pairs in step order. */
export interface StepLine {
  id: string;
  label: string;
  points: [number, number][];
  /** Drawn dashed and recessive (a trial stopped early). */
  dashed?: boolean;
}

/**
 * A metric by training step (dataviz spec, highlight form): the focused run is a 2px ink line
 * with an end dot ringed in the surface color; every other run is a thin recessive line, so
 * any number of trials stays legible without a categorical palette. Crosshair and tooltip
 * follow the nearest point under the pointer (and arrow keys along the focused run); a table
 * view lists the focused run's points.
 */
export function StepChart({
  lines,
  focus,
  onFocus,
  format = fmt,
  height = 180,
  emptyText = "No points yet",
  others = "Other runs",
}: {
  lines: StepLine[];
  focus: string | null;
  onFocus?: (id: string) => void;
  format?: (v: number) => string;
  height?: number;
  emptyText?: string;
  /** What the recessive lines are. */
  others?: string;
}) {
  const wrap = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(480);
  const [hover, setHover] = useState<{ line: string; i: number } | null>(null);
  const [table, setTable] = useState(false);

  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const ro = new ResizeObserver((e) => setWidth(Math.max(220, e[0]?.contentRect.width ?? 480)));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const all = lines.flatMap((l) => l.points);
  const [lo, hi] = useMemo(() => {
    if (!all.length) return [0, 1];
    let a = Infinity, b = -Infinity;
    for (const [, v] of all) { a = Math.min(a, v); b = Math.max(b, v); }
    if (a === b) { a -= Math.abs(a) * 0.1 || 1; b += Math.abs(b) * 0.1 || 1; }
    const pad = (b - a) * 0.08;
    return [a - pad, b + pad];
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lines]);
  const maxStep = all.reduce((m, [s]) => Math.max(m, s), 0);
  const minStep = all.reduce((m, [s]) => Math.min(m, s), maxStep);
  const padL = 44, padR = 14, padT = 8, padB = 20;
  const w = width - padL - padR;
  const h = height - padT - padB;
  const span = Math.max(1, maxStep - minStep);
  const x = (s: number) => padL + ((s - minStep) / span) * w;
  const y = (v: number) => padT + h - ((v - lo) / (hi - lo)) * h;
  const path = (pts: [number, number][]) => pts.map(([s, v], i) => `${i ? "L" : "M"}${x(s).toFixed(1)},${y(v).toFixed(1)}`).join("");

  const focused = lines.find((l) => l.id === focus) ?? null;
  const shown = hover ? lines.find((l) => l.id === hover.line) : null;
  const hp = shown && hover ? shown.points[hover.i] : undefined;

  const onMove = (e: PointerEvent<SVGRectElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const px = e.clientX - rect.left + padL, py = e.clientY - rect.top + padT;
    let best: { line: string; i: number; d: number } | null = null;
    for (const l of lines) {
      l.points.forEach(([s, v], i) => {
        const d = Math.hypot(x(s) - px, y(v) - py);
        if (!best || d < best.d) best = { line: l.id, i, d };
      });
    }
    const b = best as { line: string; i: number; d: number } | null;
    setHover(b && b.d <= 28 ? { line: b.line, i: b.i } : null);
  };
  const onKey = (e: KeyboardEvent) => {
    const l = focused ?? lines[0];
    if (!l?.points.length) return;
    const at = hover?.line === l.id ? hover.i : null;
    if (e.key === "ArrowLeft") setHover({ line: l.id, i: Math.max(0, (at ?? l.points.length) - 1) });
    if (e.key === "ArrowRight") setHover({ line: l.id, i: Math.min(l.points.length - 1, (at ?? -1) + 1) });
    if (e.key === "Escape") setHover(null);
  };

  if (!all.length) {
    return (
      <div ref={wrap} className="flex items-center justify-center rounded-md bg-surface-2 text-xs text-ink-3" style={{ height }}>
        {emptyText}
      </div>
    );
  }
  const ticks = niceTicks(lo, hi);
  const last = focused?.points[focused.points.length - 1];

  return (
    <div ref={wrap} className="relative">
      <div className="mb-1 flex items-center justify-between gap-3 text-[11px] text-ink-3">
        <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
          {focused && <span className="flex items-center gap-1.5"><svg width="14" height="6" aria-hidden><line x1="0" x2="14" y1="3" y2="3" stroke="var(--series)" strokeWidth="2" /></svg>{focused.label}</span>}
          {lines.length > 1 && <span className="flex items-center gap-1.5"><svg width="14" height="6" aria-hidden><line x1="0" x2="14" y1="3" y2="3" stroke="var(--axis)" strokeWidth="1.5" /></svg>{focused ? others : "Runs"}</span>}
          {lines.some((l) => l.dashed) && <span className="flex items-center gap-1.5"><svg width="14" height="6" aria-hidden><line x1="0" x2="14" y1="3" y2="3" stroke="var(--axis)" strokeWidth="1.5" strokeDasharray="3 3" /></svg>Stopped early</span>}
        </span>
        <button className="underline-offset-2 hover:text-ink hover:underline" onClick={() => setTable((t) => !t)}>
          {table ? "Chart" : "Table"}
        </button>
      </div>
      {table ? (
        <div className="max-h-[200px] overflow-auto rounded-md bg-surface-2">
          <table className="num w-full text-xs">
            <thead className="sticky top-0 bg-surface-2 text-ink-2">
              <tr>
                <th className="px-2 py-1 text-left font-medium">Run</th>
                <th className="px-2 py-1 text-right font-medium">Step</th>
                <th className="px-2 py-1 text-right font-medium">Value</th>
              </tr>
            </thead>
            <tbody>
              {(focused ? [focused] : lines).flatMap((l) => [...l.points].reverse().slice(0, 200).map(([s, v]) => (
                <tr key={`${l.id}/${s}`} className="border-t border-line">
                  <td className="px-2 py-0.5 text-ink-2">{l.label}</td>
                  <td className="px-2 py-0.5 text-right text-ink-2">{s}</td>
                  <td className="px-2 py-0.5 text-right text-ink">{format(v)}</td>
                </tr>
              )))}
            </tbody>
          </table>
        </div>
      ) : (
        <svg width={width} height={height} role="img" tabIndex={0} onKeyDown={onKey} onBlur={() => setHover(null)} className="block overflow-visible"
          aria-label={focused && last ? `${focused.label}: ${format(last[1])} at step ${last[0]}` : `${lines.length} runs`}>
          {ticks.map((v) => (
            <g key={v}>
              <line x1={padL} x2={padL + w} y1={y(v)} y2={y(v)} stroke="var(--grid)" strokeWidth={1} />
              <text x={padL - 6} y={y(v) + 3.5} textAnchor="end" fontSize={10} fill="var(--text-3)" className="num">{format(v)}</text>
            </g>
          ))}
          <line x1={padL} x2={padL + w} y1={padT + h} y2={padT + h} stroke="var(--axis)" strokeWidth={1} />
          <text x={padL} y={height - 4} fontSize={10} fill="var(--text-3)" className="num">step {minStep}</text>
          <text x={padL + w} y={height - 4} fontSize={10} fill="var(--text-3)" textAnchor="end" className="num">{maxStep}</text>
          {lines.filter((l) => l.id !== focus).map((l) => (
            <path key={l.id} d={path(l.points)} fill="none" stroke="var(--axis)" strokeWidth={hover?.line === l.id ? 2 : 1.25}
              strokeDasharray={l.dashed ? "3 3" : undefined} strokeLinejoin="round" strokeLinecap="round" />
          ))}
          {focused && (
            <path d={path(focused.points)} fill="none" stroke="var(--series)" strokeWidth={2} strokeDasharray={focused.dashed ? "4 3" : undefined}
              strokeLinejoin="round" strokeLinecap="round" />
          )}
          {last && <circle cx={x(last[0])} cy={y(last[1])} r={4} fill="var(--series)" stroke="var(--surface)" strokeWidth={2} />}
          {hp && (
            <g pointerEvents="none">
              <line x1={x(hp[0])} x2={x(hp[0])} y1={padT} y2={padT + h} stroke="var(--axis)" strokeWidth={1} />
              <circle cx={x(hp[0])} cy={y(hp[1])} r={4} fill={hover?.line === focus ? "var(--series)" : "var(--text-3)"} stroke="var(--surface)" strokeWidth={2} />
            </g>
          )}
          <rect x={padL} y={padT} width={w} height={h} fill="transparent" onPointerMove={onMove} onPointerLeave={() => setHover(null)}
            onClick={() => { if (hover && onFocus) onFocus(hover.line); }} style={{ cursor: hover && onFocus ? "pointer" : undefined }} />
        </svg>
      )}
      {hp && shown && !table && (
        <div className="pointer-events-none absolute top-6 z-10 rounded-md bg-raised px-2 py-1.5 text-xs shadow-lg"
          style={{ left: Math.min(Math.max(0, x(hp[0]) + 8), width - 160) }}>
          <div className="num text-[13px] font-semibold text-ink">{format(hp[1])}</div>
          <div className="text-ink-3">{shown.label} · step {hp[0]}{shown.dashed ? " · stopped early" : ""}</div>
        </div>
      )}
    </div>
  );
}

/**
 * Round values for the y-axis grid lines between lo and hi: steps of 1, 2, 2.5 or 5
 * times a power of ten, so the labels read 0.2, 0.4, 0.6 rather than 0.1303, 0.5212.
 */
export function niceTicks(lo: number, hi: number, count = 4): number[] {
  if (!isFinite(lo) || !isFinite(hi) || hi <= lo) return [];
  const rough = (hi - lo) / count;
  const mag = 10 ** Math.floor(Math.log10(rough));
  const step = ([1, 2, 2.5, 5, 10].find((m) => m * mag >= rough) ?? 10) * mag;
  const out: number[] = [];
  for (let k = Math.ceil(lo / step); k * step <= hi; k++) out.push(Number((k * step).toPrecision(12)));
  return out;
}

/** Up to 4 significant digits, without trailing zeros. */
export function fmt(v: number): string {
  if (!isFinite(v)) return "—";
  const a = Math.abs(v);
  if (a !== 0 && (a < 1e-3 || a >= 1e6)) return v.toExponential(2);
  return String(Number(v.toPrecision(4)));
}
