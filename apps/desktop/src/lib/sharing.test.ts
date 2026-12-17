import { describe, expect, it } from "vitest";
import { groupPower, sharesLine } from "./groupPower";
import { batteryLabel, openNow, rebase, sharingState } from "./sharingState";
import type { DeviceView, SharingPolicy, TelemetryLatest } from "./types";

const policy = (change: object = {}) =>
  ({ enabled: true, power: { allow_on_battery: false, min_battery_pct: 40 }, availability: { windows: [] }, ...change }) as unknown as SharingPolicy;
const reading = (power: object, health: object = { overall: "HEALTHY", subsystems: [], admission: { allow_new_work: true } }) =>
  ({ sample: { power: { battery_present: true, on_ac: true, battery_pct: 98, ...power } }, health }) as unknown as TelemetryLatest;

describe("sharingState", () => {
  it("is not on while a laptop that shares only plugged in is on battery", () => {
    expect(sharingState(policy(), reading({ on_ac: false }), null)).toMatchObject({ kind: "battery", active: false, short: "Not sharing" });
    expect(sharingState(policy(), reading({ on_ac: true }), null)).toMatchObject({ kind: "on", active: true });
    const both = policy({ power: { allow_on_battery: true, min_battery_pct: 40 } });
    expect(sharingState(both, reading({ on_ac: false }), null).kind).toBe("on");
    expect(sharingState(both, reading({ on_ac: false, battery_pct: 39 }), null).kind).toBe("battery-low");
    // A computer without a battery, or with no reading yet, is never "on battery".
    expect(sharingState(policy(), reading({ battery_present: false, on_ac: false }), null).kind).toBe("on");
    expect(sharingState(policy(), null, null).kind).toBe("on");
  });

  it("names what else holds work back", () => {
    expect(sharingState(policy({ enabled: false }), reading({ on_ac: false }), null).kind).toBe("off");
    expect(sharingState(policy(), reading({}), "owner is using a full-screen app (game mode)").kind).toBe("game");
    expect(sharingState(policy(), reading({}), "owner is using this computer").kind).toBe("busy");
    const hot = { overall: "THROTTLING", subsystems: [{ subsystem: "cpu", state: "THROTTLING", reasons: ["95 °C"] }], admission: { allow_new_work: false } };
    expect(sharingState(policy(), reading({}, hot), null)).toMatchObject({ kind: "held", detail: "It takes no new work: 95 °C. It starts again by itself once that has passed." });
  });

  it("knows the owner's hours, also past midnight", () => {
    const nights = { windows: [{ days: [4], start_minute: 22 * 60, end_minute: 6 * 60 }] } as unknown as SharingPolicy["availability"];
    const at = (day: number, hour: number) => new Date(2026, 11, day, hour);
    expect(openNow(nights, at(18, 23))).toBe(true); // Friday
    expect(openNow(nights, at(19, 5))).toBe(true);
    expect(openNow(nights, at(19, 7))).toBe(false);
    expect(openNow(nights, at(18, 5))).toBe(false);
  });
});

describe("batteryLabel", () => {
  it("does not call a laptop on battery throttling, unless something else is wrong too", () => {
    const power = { subsystem: "power", state: "THROTTLING" as const };
    expect(batteryLabel(false, [power, { subsystem: "cpu", state: "WARM" }])).toBe("On battery");
    expect(batteryLabel(false, [power, { subsystem: "cpu", state: "CRITICAL" }])).toBeNull();
    expect(batteryLabel(true, [power])).toBeNull();
    expect(batteryLabel(false, [{ subsystem: "power", state: "WARM" }])).toBeNull();
  });
});

const layers = (contributed: number, reserved = 0) => ({ physical: contributed * 2, available: contributed * 2, contributed, reserved, utilized: 0 });
const GiB = 1024 ** 3;
const computer = (o: { cores: number; gib: number; vram?: number; reserved?: number; online?: boolean; summary?: object }) =>
  ({
    online: o.online ?? true, revoked: false, summary: o.summary ?? {},
    capacity: {
      cpu_millicores: layers(o.cores * 1000, (o.reserved ?? 0) * 1000), memory_bytes: layers(o.gib * GiB),
      gpus: o.vram === undefined ? [] : [{ name: "NVIDIA GeForce RTX 4060 Laptop GPU", shared: o.vram > 0, slot: layers(o.vram > 0 ? 1 : 0), vram_bytes: layers(o.vram * GiB) }],
    },
  }) as unknown as DeviceView;

describe("groupPower", () => {
  it("adds up what computers share, and how much of it is free", () => {
    const p = groupPower([computer({ cores: 8, gib: 6, vram: 6, reserved: 3 }), computer({ cores: 4, gib: 8 }), computer({ cores: 0, gib: 0, vram: 0 }), computer({ cores: 16, gib: 16, online: false })]);
    expect(p.shared).toEqual({ cpu: 12000, memory: 14 * GiB, gpus: 1, vram: 6 * GiB });
    expect(p.free.cpu).toBe(9000);
    expect(p).toMatchObject({ sharing: 2, online: 3, all: 4 });
  });

  it("says what a computer shares, or why nothing", () => {
    expect(sharesLine(computer({ cores: 6.4, gib: 5.9, vram: 6 }))).toBe("shares 6.4 cores · 5.9 GiB · RTX 4060 (6.0 GiB)");
    const battery = { on_ac: false, subsystems: [{ subsystem: "power", state: "THROTTLING" }], admission: { allow_new_work: false } };
    expect(sharesLine(computer({ cores: 0, gib: 0, summary: battery }))).toBe("shares nothing while on battery");
    expect(sharesLine(computer({ cores: 0, gib: 0, summary: { admission: { allow_new_work: true } } }))).toBe("sharing is paused");
  });
});

describe("rebase", () => {
  const before = { version: 3, enabled: true, power: { allow_on_battery: false, min_battery_pct: 40 }, gpus: [{ uuid: "a", shared: false }] };

  it("keeps what is being edited and takes over what changed elsewhere", () => {
    const now = { ...before, version: 4, power: { allow_on_battery: true, min_battery_pct: 40 } };
    expect(rebase(before, before, now)).toEqual(now);
    const edited = { ...before, power: { allow_on_battery: false, min_battery_pct: 25 }, gpus: [{ uuid: "a", shared: true }] };
    expect(rebase(edited, before, now)).toEqual({ ...now, power: { allow_on_battery: true, min_battery_pct: 25 }, gpus: [{ uuid: "a", shared: true }] });
    // Edited here and changed there: the owner is looking at this one.
    expect(rebase({ ...before, enabled: false }, before, { ...now, enabled: true }).enabled).toBe(false);
  });
});
