import type { DeviceView, RoomView } from "./types";

/**
 * Computers the hosting owner may choose as the backup host (ADR-0027): in a group this
 * account owns, not revoked, not this computer, and running an app that can host a group.
 * Online computers first, then by name.
 */
export function backupCandidates(rooms: RoomView[], selfId: string | null | undefined): DeviceView[] {
  const byId = new Map<string, DeviceView>();
  for (const room of rooms) {
    if (room.my_role !== "owner") continue;
    for (const d of room.devices) {
      if (d.revoked || d.id === selfId || !d.summary?.can_host) continue;
      byId.set(d.id, d);
    }
  }
  return [...byId.values()].sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name));
}
