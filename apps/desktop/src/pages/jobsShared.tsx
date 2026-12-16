import { useState, type ReactNode } from "react";
import { Empty, inputClass, Page } from "../components/ui";
import { api } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import type { Dataset, RoomView } from "../lib/types";

const KEY = "nc-job-room";

/** The group the Jobs, Datasets and Schedules tabs work in; the choice is shared and remembered. */
export function useJobRoom() {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 15000, [signedIn], "rooms");
  const [roomId, setId] = useState<string | null>(() => {
    try { return localStorage.getItem(KEY); } catch { return null; }
  });
  const room = rooms.data?.find((r) => r.id === roomId) ?? rooms.data?.[0];
  const setRoomId = (id: string) => {
    setId(id);
    try { localStorage.setItem(KEY, id); } catch { /* ignore */ }
  };
  return { signedIn, rooms: rooms.data ?? undefined, room, setRoomId };
}

export function GroupPicker({ rooms, room, onChange }: { rooms: RoomView[] | undefined; room: RoomView | undefined; onChange: (id: string) => void }) {
  if (!rooms || rooms.length < 2) return null;
  return (
    <select className={`${inputClass} w-auto! min-w-[160px]`} aria-label="Group" value={room?.id} onChange={(e) => onChange(e.target.value)}>
      {rooms.map((r) => <option key={r.id} value={r.id}>{r.name}</option>)}
    </select>
  );
}

/** The page to show instead when there is no group to work in, or null. */
export function noGroupPage(title: string, signedIn: boolean, rooms: RoomView[] | undefined, go: (p: string) => void): ReactNode | null {
  const link = (label: string, to: string) => <button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go(to)}>{label}</button>;
  if (!signedIn) return <Page title={title}><Empty title="Sign in to run jobs" action={link("Account", "account")} /></Page>;
  if (rooms && rooms.length === 0) return <Page title={title}><Empty title="Join or create a group first" action={link("Groups", "rooms")} /></Page>;
  return null;
}

/** "Use this dataset" on the Datasets tab opens the job editor on the Jobs tab with it. */
let pendingDataset: Dataset | null = null;
export const datasetHandoff = {
  give(d: Dataset) { pendingDataset = d; },
  take(): Dataset | null { const d = pendingDataset; pendingDataset = null; return d; },
};
