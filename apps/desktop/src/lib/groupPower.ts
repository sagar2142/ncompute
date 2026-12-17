/*
 * What the computers of a group share, together and each: processor cores, memory, graphics cards.
 * "Contributed" is what the owner's limits and the computer's health allow right now, so a laptop
 * on battery or a paused computer counts as nothing.
 */
import { bytes, cores } from "./format";
import { deviceBattery } from "./sharingState";
import type { DeviceView, Layers } from "./types";

export interface Power {
  /** Thousandths of a core. */
  cpu: number;
  memory: number;
  gpus: number;
  vram: number;
}

const NONE: Power = { cpu: 0, memory: 0, gpus: 0, vram: 0 };

/** Of what is shared, what no job has yet. */
export const free = (l: Layers) => Math.max(0, Math.min(l.contributed, l.available + l.utilized) - l.reserved);

function sum(d: DeviceView, of: (l: Layers) => number): Power {
  const c = d.capacity;
  if (!c || !d.online || d.revoked) return NONE;
  const gpus = c.gpus.filter((g) => g.shared);
  return {
    cpu: of(c.cpu_millicores),
    memory: of(c.memory_bytes),
    gpus: gpus.filter((g) => of(g.slot) > 0).length,
    vram: gpus.filter((g) => of(g.slot) > 0).reduce((n, g) => n + of(g.vram_bytes), 0),
  };
}

const add = (a: Power, b: Power): Power => ({ cpu: a.cpu + b.cpu, memory: a.memory + b.memory, gpus: a.gpus + b.gpus, vram: a.vram + b.vram });

export interface GroupPower {
  shared: Power;
  free: Power;
  /** Computers that share something now. */
  sharing: number;
  online: number;
  all: number;
}

export function groupPower(devices: DeviceView[]): GroupPower {
  const current = devices.filter((d) => !d.revoked);
  return {
    shared: current.map((d) => sum(d, (l) => l.contributed)).reduce(add, NONE),
    free: current.map((d) => sum(d, free)).reduce(add, NONE),
    sharing: current.filter((d) => sum(d, (l) => l.contributed).cpu > 0).length,
    online: current.filter((d) => d.online).length,
    all: current.length,
  };
}

export const coresText = (millicores: number) => `${cores(millicores)} ${millicores === 1000 ? "core" : "cores"}`;

const card = (name: string) => name.replace(/^NVIDIA (GeForce )?/, "").replace(/ Laptop GPU$/, "");

/** "shares 8 cores · 5.9 GiB · RTX 4060 (6.0 GiB)", or why it shares nothing. */
export function sharesLine(d: DeviceView): string {
  const c = d.capacity;
  if (!d.online) return "offline";
  if (!c) return "has not reported what it shares";
  if (c.cpu_millicores.contributed === 0) {
    if (deviceBattery(d)) return "shares nothing while on battery";
    return d.summary?.admission?.allow_new_work === false ? "shares nothing right now: protecting its hardware" : "sharing is paused";
  }
  const parts = [coresText(c.cpu_millicores.contributed), bytes(c.memory_bytes.contributed)];
  for (const g of c.gpus) if (g.shared && g.slot.contributed > 0) parts.push(`${card(g.name)} (${bytes(g.vram_bytes.contributed)})`);
  return `shares ${parts.join(" · ")}`;
}
