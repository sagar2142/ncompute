import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api } from "./api";
import { forgetPolls, usePoll } from "./poll";
import type { HardwareInventory, StatusResponse, TelemetryLatest, TelemetrySample } from "./types";

export { usePoll } from "./poll";

interface AgentStore {
  status: StatusResponse | null;
  inventory: HardwareInventory | null;
  offline: string | null;
  refreshStatus: () => Promise<void>;
}

interface Telemetry {
  latest: TelemetryLatest | null;
  history: TelemetrySample[];
}

const AgentCtx = createContext<AgentStore | null>(null);
const TelemetryCtx = createContext<Telemetry>({ latest: null, history: [] });
const HISTORY_SECONDS = 900;
const SAMPLE_MS = 2000;

/**
 * The local agent, shared by all pages: real readings, nothing synthesized. Readings change every
 * two seconds, so they have their own context: only what shows them is drawn again.
 */
export function AgentProvider({ children }: { children: ReactNode }) {
  // Job alerts need to know who is signed in, also when the app starts into the background.
  const status = usePoll(() => api.status(), 5000, [], "status", 30000);
  const [inventory, setInventory] = useState<HardwareInventory | null>(null);
  const past = useRef<{ history: TelemetrySample[]; at: number }>({ history: [], at: 0 });
  const readings = usePoll(async (): Promise<Telemetry> => {
    const kept = past.current;
    let history = kept.history;
    try {
      // The first reading, and the first one after a pause: the agent has the samples in between.
      if (Date.now() - kept.at > 4 * SAMPLE_MS) {
        const [inv, seen] = await Promise.all([api.hardware(), api.history(HISTORY_SECONDS)]);
        setInventory((old) => (JSON.stringify(old) === JSON.stringify(inv) ? old : inv));
        history = seen;
      }
      const latest = await api.latest();
      if ((history.at(-1)?.seq ?? -1) < latest.sample.seq) {
        const cutoff = Date.now() - HISTORY_SECONDS * 1000;
        const from = history.findIndex((s) => new Date(s.at).getTime() >= cutoff);
        history = [...(from < 0 ? [] : history.slice(from)), latest.sample];
      }
      past.current = { history, at: Date.now() };
      return { latest, history };
    } catch (e) {
      past.current = { history, at: 0 };
      throw e;
    }
  }, SAMPLE_MS);

  // Another account, or another group host: what closed pages remember is not theirs.
  const who = status.data && `${status.data.control_plane.url} ${status.data.control_plane.signed_in_as}`;
  const was = useRef(who);
  useEffect(() => {
    if (was.current && who !== was.current) forgetPolls();
    was.current = who;
  }, [who]);

  const offline = readings.error?.message ?? status.error?.message ?? null;
  const refreshStatus = status.refresh;
  const agent = useMemo(() => ({ status: status.data, inventory, offline, refreshStatus }), [status.data, inventory, offline, refreshStatus]);
  const telemetry = useMemo(() => readings.data ?? { latest: null, history: [] }, [readings.data]);
  return (
    <AgentCtx.Provider value={agent}>
      <TelemetryCtx.Provider value={telemetry}>{children}</TelemetryCtx.Provider>
    </AgentCtx.Provider>
  );
}

export function useAgent(): AgentStore {
  const c = useContext(AgentCtx);
  if (!c) throw new Error("useAgent outside AgentProvider");
  return c;
}

/** Live readings of this computer (every two seconds). Use it only where they are shown. */
export function useTelemetry(): Telemetry {
  return useContext(TelemetryCtx);
}
