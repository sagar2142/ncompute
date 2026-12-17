/*
 * What the sharing switch really means right now. "On" in the settings is not enough: a laptop on
 * battery, hours that are not open, a game or a computer that is too hot hold work back. The switch
 * shows what happens, and what to do about it.
 */
import type { DeviceView, HealthReport, HealthState, SharingPolicy, TelemetryLatest } from "./types";

export type SharingKind = "off" | "battery" | "battery-low" | "hours" | "busy" | "game" | "held" | "on";

export interface SharingState {
  kind: SharingKind;
  /** The computer takes work from the group now. */
  active: boolean;
  /** Next to the switch: one or two words. */
  short: string;
  title: string;
  /** Why it is held back, and what ends that. */
  detail: string | null;
}

/** The owner's hours (minutes of the local day, days from Monday); a window may go past midnight. */
export function openNow(a: SharingPolicy["availability"], now: Date): boolean {
  if (a.windows.length === 0) return true;
  const day = (now.getDay() + 6) % 7;
  const before = (day + 6) % 7;
  const minute = now.getHours() * 60 + now.getMinutes();
  return a.windows.some((w) =>
    w.start_minute <= w.end_minute
      ? w.days.includes(day) && minute >= w.start_minute && minute < w.end_minute
      : (w.days.includes(day) && minute >= w.start_minute) || (w.days.includes(before) && minute < w.end_minute),
  );
}

/** On battery, with settings that do not share then (or not at this charge). */
function batteryHolds(p: SharingPolicy, latest: TelemetryLatest | null): "battery" | "battery-low" | null {
  const power = latest?.sample.power;
  if (!power?.battery_present || power.on_ac !== false) return null;
  if (!p.power.allow_on_battery) return "battery";
  return (power.battery_pct ?? 0) < p.power.min_battery_pct ? "battery-low" : null;
}

export function sharingState(p: SharingPolicy, latest: TelemetryLatest | null, ownerBusy: string | null | undefined, now = new Date()): SharingState {
  if (!p.enabled) return { kind: "off", active: false, short: "Paused", title: "Sharing is paused", detail: null };
  const battery = batteryHolds(p, latest);
  if (battery === "battery") {
    return { kind: battery, active: false, short: "Not sharing", title: "Not sharing while on battery", detail: "Your settings share this computer only while it is plugged in. It starts again by itself when you plug it in." };
  }
  if (battery === "battery-low") {
    return { kind: battery, active: false, short: "Not sharing", title: "Not sharing: battery is low", detail: `Your settings stop sharing below ${p.power.min_battery_pct}% battery. It starts again by itself when you plug it in.` };
  }
  if (!openNow(p.availability, now)) {
    return { kind: "hours", active: false, short: "Outside hours", title: "Outside your sharing hours", detail: "It starts again by itself when your sharing hours begin." };
  }
  if (ownerBusy) {
    const game = ownerBusy.includes("game mode");
    return {
      kind: game ? "game" : "busy", active: false, short: game ? "Game mode" : "You're active",
      title: game ? "Holding back for your full-screen app" : "Holding back while you use this computer",
      detail: game ? "New work waits until the full-screen app closes." : "New work waits until you are away.",
    };
  }
  if (latest && !latest.health.admission.allow_new_work) {
    const why = heldBy(latest.health);
    return { kind: "held", active: false, short: "Held back", title: "Protecting this computer", detail: `It takes no new work${why ? `: ${why}` : ""}. It starts again by itself once that has passed.` };
  }
  return { kind: "on", active: true, short: "Sharing", title: "Sharing is on", detail: null };
}

/** The reason of the part that is worst off. */
function heldBy(h: HealthReport): string | null {
  return h.subsystems.find((s) => s.state === h.overall)?.reasons[0] ?? null;
}

const bad = (s: HealthState) => s !== "HEALTHY" && s !== "WARM";

/**
 * The state to show for a computer whose owner does not share on battery. That is a choice, not a
 * computer in trouble: "Throttling" sent people looking for heat. Null: show its health as it is.
 */
export function batteryLabel(onAc: boolean | null | undefined, parts: { subsystem: unknown; state: HealthState }[] | null | undefined): string | null {
  if (onAc !== false || !parts) return null;
  const power = parts.find((s) => s.subsystem === "power");
  if (!power || !bad(power.state)) return null;
  // Another part is as bad: that comes first.
  return parts.some((s) => s !== power && bad(s.state)) ? null : "On battery";
}

export const deviceBattery = (d: DeviceView) => batteryLabel(d.summary?.on_ac, d.summary?.subsystems);

const plain = (x: unknown): x is Record<string, unknown> => typeof x === "object" && x !== null && !Array.isArray(x);

/**
 * Settings that are being edited, after they changed elsewhere (the switch at the top, a model that
 * asked for rights): what the owner edited stays, everything else is as it is now. Saving an old
 * copy would quietly undo the other change.
 */
export function rebase<T>(edited: T, before: T, now: T): T {
  if (plain(edited) && plain(before) && plain(now)) {
    const keys = new Set([...Object.keys(now), ...Object.keys(edited)]);
    return Object.fromEntries([...keys].map((k) => [k, rebase(edited[k], before[k], now[k])])) as T;
  }
  return JSON.stringify(edited) === JSON.stringify(before) ? now : edited;
}
