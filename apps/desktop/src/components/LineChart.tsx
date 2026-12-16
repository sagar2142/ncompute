import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { cx } from "./ui";

export interface Point {
  t: number; // epoch ms
  v: number | null; // null = no reading (gap)
  simulated?: boolean;
}

export interface Threshold {
  value: number;
  label: string;
  tone: "warm" | "throttle" | "critical";
}

/**
 * Single-series time-series chart (dataviz spec): 2px line, 10% wash, hairline solid grid,
 * end dot with a 2px surface ring, crosshair + tooltip on pointer and keyboard, gaps for
 * missing readings, and a table view for accessibility. One series → no legend box; the
 * card title names it.
 */
export function LineChart({
  points,
  min = 0,
  max,
  unit,
  format = (v) => v.toFixed(0),
  thresholds = [],
  height = 132,
  windowMs,
  emptyText = "No readings",
}: {
  points: Point[];
  min?: number;
  max?: number;
  unit: string;
  format?: (v: number) => string;
  thresholds?: Threshold[];
  height?: number;
  windowMs: number;
  emptyText?: string;
}) {
  const wrap = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(480);
  const [hover, setHover] = useState<number | null>(null);
  const [table, setTable] = useState(false);

  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const ro = new ResizeObserver((e) => setWidth(Math.max(200, e[0]?.contentRect.width ?? 480)));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const valid = points.filter((p) => p.v != null) as { t: number; v: number; simulated?: boolean }[];
  const now = points.length ? points[points.length - 1]!.t : Date.now();
  const t0 = now - windowMs;
  const dataMax = valid.reduce((m, p) => Math.max(m, p.v), -Infinity);
  const thrMax = thresholds.reduce((m, t) => Math.max(m, t.value), -Infinity);
  // Thresholds set the scale when present: end just above the highest one, on a round step.
  const yMax = max ?? (thresholds.length ? Math.ceil((Math.max(dataMax, thrMax) + 5) / 10) * 10 : niceCeil(Math.max(dataMax, min + 1) * 1.1));
  const padL = 36, padR = 12, padT = 8, padB = 18;
  const w = width - padL - padR;
  const h = height - padT - padB;
  const x = (t: number) => padL + ((t - t0) / windowMs) * w;
  const y = (v: number) => padT + h - ((Math.min(Math.max(v, min), yMax) - min) / (yMax - min)) * h;

  const { line, area } = useMemo(() => {
    let line = "";
    let area = "";
    let seg: { t: number; v: number }[] = [];
    const flush = () => {
      if (!seg.length) return;
      const d = seg.map((p, i) => `${i ? "L" : "M"}${x(p.t).toFixed(1)},${y(p.v).toFixed(1)}`).join("");
      line += d;
      area += `${d}L${x(seg[seg.length - 1]!.t).toFixed(1)},${(padT + h).toFixed(1)}L${x(seg[0]!.t).toFixed(1)},${(padT + h).toFixed(1)}Z`;
      seg = [];
    };
    for (const p of points) {
      if (p.t < t0) continue;
      if (p.v == null) flush();
      else seg.push({ t: p.t, v: p.v });
    }
    flush();
    return { line, area };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [points, width, height, yMax, min, t0]);

  const ticks = [min, min + (yMax - min) / 2, yMax];
  // Axis ticks are rounded labels; exact values live in the tooltip and table.
  const tickLabel = (v: number) => (yMax - min >= 10 ? Math.round(v).toString() : format(v));
  const visible = points.filter((p) => p.t >= t0);
  // Contiguous runs of simulated samples → shaded, labelled bands (never pass as real).
  const simBands: { a: number; b: number }[] = [];
  for (const p of visible) {
    if (!p.simulated) continue;
    const lastBand = simBands[simBands.length - 1];
    const step = visible.length > 1 ? (visible[visible.length - 1]!.t - visible[0]!.t) / (visible.length - 1) : 2000;
    if (lastBand && p.t - lastBand.b <= step * 1.5) lastBand.b = p.t;
    else simBands.push({ a: p.t, b: p.t });
  }
  const last = [...visible].reverse().find((p) => p.v != null);
  const hp = hover != null ? visible[hover] : undefined;

  const onMove = (e: PointerEvent<SVGRectElement>) => {
    if (!visible.length) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const tx = t0 + ((e.clientX - rect.left) / rect.width) * windowMs;
    let best = 0;
    for (let i = 1; i < visible.length; i++) if (Math.abs(visible[i]!.t - tx) < Math.abs(visible[best]!.t - tx)) best = i;
    setHover(best);
  };
  const onKey = (e: KeyboardEvent) => {
    if (!visible.length) return;
    if (e.key === "ArrowLeft") setHover((h) => Math.max(0, (h ?? visible.length) - 1));
    if (e.key === "ArrowRight") setHover((h) => Math.min(visible.length - 1, (h ?? -1) + 1));
    if (e.key === "Escape") setHover(null);
  };

  if (!valid.length) {
    return (
      <div ref={wrap} className="flex items-center justify-center rounded-md bg-surface-2 text-xs text-ink-3" style={{ height }}>
        {emptyText}
      </div>
    );
  }

  return (
    <div ref={wrap} className="relative">
      {table ? (
        <div className="max-h-[160px] overflow-auto rounded-md bg-surface-2">
          <table className="num w-full text-xs">
            <thead className="sticky top-0 bg-surface-2 text-ink-2">
              <tr>
                <th className="px-2 py-1 text-left font-medium">Time</th>
                <th className="px-2 py-1 text-right font-medium">Value</th>
              </tr>
            </thead>
            <tbody>
              {[...visible].reverse().slice(0, 120).map((p) => (
                <tr key={p.t} className="border-t border-line">
                  <td className="px-2 py-0.5 text-ink-2">{new Date(p.t).toLocaleTimeString()}</td>
                  <td className="px-2 py-0.5 text-right text-ink">
                    {p.v == null ? "—" : `${format(p.v)} ${unit}`}
                    {p.simulated ? " (simulated)" : ""}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <svg
          width={width}
          height={height}
          role="img"
          aria-label={`Time series, latest ${last?.v != null ? format(last.v) : "—"} ${unit}`}
          tabIndex={0}
          onKeyDown={onKey}
          onBlur={() => setHover(null)}
          className="block overflow-visible"
        >
          {ticks.map((v) => (
            <g key={v}>
              <line x1={padL} x2={padL + w} y1={y(v)} y2={y(v)} stroke="var(--grid)" strokeWidth={1} />
              <text x={padL - 6} y={y(v) + 3.5} textAnchor="end" fontSize={10} fill="var(--text-3)" className="num">
                {tickLabel(v)}
              </text>
            </g>
          ))}
          {simBands.map((b) => (
            <g key={b.a}>
              <rect x={x(b.a) - 2} y={padT} width={Math.max(4, x(b.b) - x(b.a) + 4)} height={h} fill="var(--throttle-soft)" />
              <text x={x(b.a)} y={padT + 9} fontSize={9} fontWeight={600} fill="var(--text-2)" letterSpacing="0.04em">
                SIMULATED
              </text>
            </g>
          ))}
          <line x1={padL} x2={padL + w} y1={padT + h} y2={padT + h} stroke="var(--axis)" strokeWidth={1} />
          {[...thresholds]
            .filter((th) => th.value >= min && th.value <= yMax)
            .sort((a, b) => b.value - a.value)
            .map((th, i, arr) => {
              // Highest label above its line, the next below its line, so close pairs don't collide.
              const below = i > 0 && Math.abs(y(th.value) - y(arr[i - 1]!.value)) < 14;
              return (
                <g key={th.label}>
                  <line x1={padL} x2={padL + w} y1={y(th.value)} y2={y(th.value)} stroke={`var(--${th.tone})`} strokeWidth={1} opacity={0.85} />
                  <text x={padL + 4} y={below ? y(th.value) + 11 : y(th.value) - 3} fontSize={10} fill="var(--text-2)">
                    {th.label} {format(th.value)}
                  </text>
                </g>
              );
            })}
          <path d={area} fill="var(--series-wash)" />
          <path d={line} fill="none" stroke="var(--series)" strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
          {last && last.v != null && (
            <circle cx={x(last.t)} cy={y(last.v)} r={4} fill="var(--series)" stroke="var(--surface)" strokeWidth={2} />
          )}
          <text x={padL} y={height - 3} fontSize={10} fill="var(--text-3)">
            −{Math.round(windowMs / 60000)} min
          </text>
          <text x={padL + w} y={height - 3} fontSize={10} fill="var(--text-3)" textAnchor="end">
            now
          </text>
          {hp && (
            <g pointerEvents="none">
              <line x1={x(hp.t)} x2={x(hp.t)} y1={padT} y2={padT + h} stroke="var(--axis)" strokeWidth={1} />
              {hp.v != null && <circle cx={x(hp.t)} cy={y(hp.v)} r={4} fill="var(--series)" stroke="var(--surface)" strokeWidth={2} />}
            </g>
          )}
          <rect
            x={padL}
            y={padT}
            width={w}
            height={h}
            fill="transparent"
            onPointerMove={onMove}
            onPointerLeave={() => setHover(null)}
          />
        </svg>
      )}
      {/* On the time axis, between its two labels: no row of its own. */}
      <div className={cx("flex justify-center", table ? "mt-1.5" : "absolute inset-x-0 bottom-0 pl-6")}>
        <button className="text-[11px] leading-[14px] text-ink-3 underline-offset-2 hover:text-ink hover:underline" onClick={() => setTable((t) => !t)}>
          {table ? "Chart" : "Table"}
        </button>
      </div>
      {hp && !table && (
        <div
          className="pointer-events-none absolute top-0 z-10 rounded-md bg-raised px-2 py-1.5 text-xs shadow-lg"
          style={{ left: Math.min(Math.max(0, x(hp.t) + 8), width - 140) }}
        >
          <div className="num text-[13px] font-semibold text-ink">{hp.v == null ? "no reading" : `${format(hp.v)} ${unit}`}</div>
          <div className="text-ink-3">
            {new Date(hp.t).toLocaleTimeString()}
            {hp.simulated ? " · simulated" : ""}
          </div>
        </div>
      )}
    </div>
  );
}

function niceCeil(v: number): number {
  if (!isFinite(v) || v <= 0) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  const n = v / p;
  const step = n <= 1 ? 1 : n <= 2 ? 2 : n <= 2.5 ? 2.5 : n <= 5 ? 5 : 10;
  return step * p;
}
