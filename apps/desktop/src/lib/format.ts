import type { GpuSample } from "./types";

export const GiB = 1024 ** 3;
export const MiB = 1024 ** 2;

export function bytes(n: number | null | undefined, digits = 1): string {
  if (n == null) return "—";
  if (n >= 1024 ** 4) return `${(n / 1024 ** 4).toFixed(digits)} TiB`;
  if (n >= GiB) return `${(n / GiB).toFixed(digits)} GiB`;
  if (n >= MiB) return `${(n / MiB).toFixed(0)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(0)} KiB`;
  return `${n} B`;
}

export function pct(n: number | null | undefined, digits = 0): string {
  return n == null ? "—" : `${n.toFixed(digits)}%`;
}

export function temp(n: number | null | undefined): string {
  return n == null ? "—" : `${n.toFixed(0)} °C`;
}

export function watts(n: number | null | undefined): string {
  return n == null ? "—" : `${n.toFixed(n < 10 ? 1 : 0)} W`;
}

export function mhz(n: number | null | undefined): string {
  if (n == null) return "—";
  return n >= 1000 ? `${(n / 1000).toFixed(2)} GHz` : `${n.toFixed(0)} MHz`;
}

export function cores(millicores: number): string {
  const c = millicores / 1000;
  return Number.isInteger(c) ? `${c}` : c.toFixed(1);
}

export function ago(iso: string | null | undefined): string {
  if (!iso) return "never";
  const s = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
  if (s < 5) return "just now";
  if (s < 60) return `${Math.floor(s)} s ago`;
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

export function duration(s: number): string {
  if (s < 60) return `${Math.floor(s)} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  const h = Math.floor(s / 3600);
  return `${h} h ${Math.floor((s % 3600) / 60)} min`;
}

export function shortId(id: string | null | undefined, n = 8): string {
  return id ? id.slice(0, n) : "—";
}

/** The eight characters shown for a job, as `ncompute jobs` shows them (and finds the job by):
 * job IDs are ordered by time, so jobs started in the same minute share their first characters. */
export function jobShortId(id: string): string {
  return id.replace(/-/g, "").slice(-8);
}

export function fingerprint(hex: string): string {
  return (hex.match(/.{1,4}/g) ?? []).slice(0, 8).join(" ");
}

/** `{"job":"01a2…"}` as "job 35d48d88": long IDs by their end, the rest as it is (the full record is the tooltip). */
export function auditDetail(detail: unknown): string {
  if (detail === null || detail === undefined) return "";
  if (typeof detail !== "object") return String(detail).replace(/\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b/g, (id) => jobShortId(id));
  return Object.entries(detail)
    .filter(([, v]) => v !== null && v !== "" && !(Array.isArray(v) && v.length === 0))
    .map(([k, v]) => `${k.replace(/_/g, " ")} ${Array.isArray(v) ? v.map(auditDetail).join(", ") : typeof v === "object" ? `(${auditDetail(v)})` : auditDetail(v)}`)
    .join(" · ");
}

type GpuReading = Pick<GpuSample, "utilization_pct" | "power_w" | "power_limit_w" | "temperature_c" | "vram_used_bytes" | "vram_total_bytes">;

/** Laptop drivers give no usage number while the card sleeps. Without one, only a card that
 * draws real power may be working. */
export function gpuResting(g: GpuReading): boolean {
  return g.utilization_pct == null && !(g.power_w != null && g.power_limit_w && g.power_w >= g.power_limit_w / 4);
}

/** "49% busy · 3.5 GiB of 8.0 GiB · 55 °C". The memory shows that a model is loaded on a card
 * that has nothing to answer right now. */
export function gpuLine(g: GpuReading, usage = true): string {
  return [
    g.utilization_pct != null ? (usage ? `${pct(g.utilization_pct)} busy` : null) : gpuResting(g) ? "asleep" : "no usage reading",
    g.vram_used_bytes != null && g.vram_total_bytes ? `${bytes(g.vram_used_bytes)} of ${bytes(g.vram_total_bytes)}` : null,
    // A sleeping card's driver repeats the temperature from before it fell asleep.
    g.temperature_c != null ? `${gpuResting(g) ? "last " : ""}${temp(g.temperature_c)}` : null,
  ].filter(Boolean).join(" · ");
}

export const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
