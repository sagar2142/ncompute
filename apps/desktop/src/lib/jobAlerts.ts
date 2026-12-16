import { useEffect, useRef, useState } from "react";
import { api } from "./api";
import { pieceCounts, pieces, type PieceCounts } from "./rerun";
import type { JobHistoryItem, JobState, RoomView } from "./types";
import { windowVisible } from "./windowVisible";

/**
 * "Tell me when my job finishes": a desktop notification when a job you submitted ends.
 * Runs in the app window, which stays alive when it is closed to the tray.
 */

const TERMINAL: JobState[] = ["SUCCEEDED", "FAILED", "CANCELLED"];
const KEY = "nc-job-alerts";
/** How often finished jobs are looked for, with the window open and in the background. */
const POLL_MS = 5000;
const HIDDEN_POLL_MS = 15000;
/** The groups themselves change rarely. */
const ROOMS_MS = 60000;

export interface Finished {
  id: string;
  name: string;
  state: JobState;
  /** A batch or sweep: its items or trials are counted before the alert. */
  plan?: boolean;
  counts?: PieceCounts | null;
}

/**
 * Jobs of `me` that were seen unfinished before and are finished now. `seen` is updated in place.
 * Jobs seen for the first time are only recorded, so opening the app never replays old results.
 */
export function newlyFinished(seen: Map<string, JobState>, jobs: (Pick<JobHistoryItem, "id" | "name" | "state" | "submitter_email"> & { plan_kind?: string | null })[], me: string): Finished[] {
  const out: Finished[] = [];
  const mine = me.toLowerCase();
  for (const j of jobs) {
    if (j.submitter_email.toLowerCase() !== mine) continue;
    const before = seen.get(j.id);
    seen.set(j.id, j.state);
    if (before && !TERMINAL.includes(before) && TERMINAL.includes(j.state)) out.push({ id: j.id, name: j.name, state: j.state, plan: !!j.plan_kind });
  }
  return out;
}

export function alertText(f: Finished): { title: string; body: string } {
  const c = f.counts;
  if (c && f.state !== "CANCELLED") {
    if (c.ok === c.total) return { title: "Job finished", body: `${f.name}: ${c.total === 1 ? `the ${c.noun}` : `all ${pieces(c.total, c.noun)}`} succeeded.` };
    const stopped = c.stopped ? `${c.stopped} ${c.stopped === 1 ? "was" : "were"} stopped early` : "";
    if (c.ok > 0 && c.failed === 0 && stopped) return { title: "Job finished", body: `${f.name}: ${c.ok} of ${pieces(c.total, c.noun)} succeeded; ${stopped}.` };
    if (c.ok === 0) return { title: "Job failed", body: `${f.name}: none of the ${pieces(c.total, c.noun)} succeeded. Open Run jobs to see why.` };
    return {
      title: `Job finished, ${pieces(c.failed, c.noun)} failed`,
      body: `${f.name}: ${c.ok} of ${pieces(c.total, c.noun)} succeeded${stopped ? `, ${stopped}` : ""}. Open the job to rerun the ${c.failed === 1 ? "one" : `${c.failed}`} that failed.`,
    };
  }
  if (f.state === "SUCCEEDED") return { title: "Job finished", body: `${f.name} finished. Open Run jobs to see results.` };
  if (f.state === "FAILED") return { title: "Job failed", body: `${f.name} failed. Open Run jobs to see the log.` };
  return { title: "Job cancelled", body: `${f.name} was cancelled.` };
}

export function useJobAlertsSetting(): [boolean, (v: boolean) => void] {
  const [on, setOn] = useState(() => {
    try {
      return localStorage.getItem(KEY) !== "off";
    } catch {
      return true;
    }
  });
  const set = (v: boolean) => {
    setOn(v);
    try {
      localStorage.setItem(KEY, v ? "on" : "off");
    } catch {
      /* ignore */
    }
    window.dispatchEvent(new Event(KEY));
    if (v) void permission();
  };
  useEffect(() => {
    const f = () => setOn(localStorage.getItem(KEY) !== "off");
    window.addEventListener(KEY, f);
    return () => window.removeEventListener(KEY, f);
  }, []);
  return [on, set];
}

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function permission(): Promise<boolean> {
  if (inTauri) {
    const n = await import("@tauri-apps/plugin-notification");
    return (await n.isPermissionGranted()) || (await n.requestPermission()) === "granted";
  }
  if (!("Notification" in window)) return false;
  return Notification.permission === "granted" || (await Notification.requestPermission()) === "granted";
}

async function notify(f: Finished) {
  const { title, body } = alertText(f);
  if (!(await permission())) return;
  if (inTauri) {
    const n = await import("@tauri-apps/plugin-notification");
    n.sendNotification({ title, body });
  } else {
    new Notification(title, { body });
  }
}

/** Watches the newest jobs in each of your groups and notifies when yours finish. */
export function useJobAlerts(me: string | null | undefined) {
  const [on] = useJobAlertsSetting();
  const seen = useRef(new Map<string, JobState>());
  useEffect(() => {
    if (!on || !me) return;
    let stop = false;
    let rooms: RoomView[] = [];
    let roomsAt = 0;
    const tick = async () => {
      try {
        if (rooms.length === 0 || Date.now() - roomsAt > ROOMS_MS) {
          rooms = await api.rooms();
          roomsAt = Date.now();
        }
        for (const r of rooms) {
          const jobs = await api.jobHistory(r.id);
          for (const f of newlyFinished(seen.current, jobs, me)) {
            // A batch or sweep says how many of its items or trials succeeded.
            if (f.plan) f.counts = await api.job(f.id).then(pieceCounts).catch(() => null);
            await notify(f);
          }
        }
      } catch {
        // The agent is restarting or offline, or a group is gone: try again on the next tick.
        rooms = [];
      }
      if (!stop) timer = setTimeout(tick, windowVisible() ? POLL_MS : HIDDEN_POLL_MS);
    };
    let timer = setTimeout(tick, 0);
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [on, me]);
}
