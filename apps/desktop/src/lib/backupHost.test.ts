import { describe, expect, it } from "vitest";
import { backupCandidates } from "./backupHost";
import type { DeviceView, RoomView } from "./types";

const device = (id: string, name: string, extra: Partial<DeviceView> = {}, canHost = true): DeviceView =>
  ({ id, name, online: true, revoked: false, summary: { can_host: canHost }, ...extra }) as unknown as DeviceView;

const room = (my_role: RoomView["my_role"], devices: DeviceView[]): RoomView =>
  ({ id: `r-${my_role}`, name: "group", owner_id: "o", my_role, created_at: "", members: [], devices }) as RoomView;

describe("backupCandidates", () => {
  it("offers other computers that can host, in groups this account owns", () => {
    const rooms = [
      room("owner", [
        device("self", "host-pc"),
        device("b", "Beta", { online: false }),
        device("a", "alpha"),
        device("old", "Old app", {}, false),
        device("gone", "Removed", { revoked: true }),
      ]),
      room("member", [device("x", "someone else's group")]),
    ];
    expect(backupCandidates(rooms, "self").map((d) => d.id)).toEqual(["a", "b"]);
  });

  it("lists a computer shared into several groups once", () => {
    const shared = device("a", "alpha");
    expect(backupCandidates([room("owner", [shared]), room("owner", [shared])], null)).toHaveLength(1);
  });

  it("treats a missing summary as unable to host", () => {
    const d = { ...device("a", "alpha"), summary: null } as DeviceView;
    expect(backupCandidates([room("owner", [d])], null)).toEqual([]);
  });
});
