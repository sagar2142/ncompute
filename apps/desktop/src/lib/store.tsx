import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { AgentError, api } from "./api";
import type { HardwareInventory, StatusResponse, TelemetryLatest, TelemetrySample } from "./types";

interface AgentStore {
  status: StatusResponse | null;
  inventory: HardwareInventory | null;
  latest: TelemetryLatest | null;
  history: TelemetrySample[];
  offline: string | null;
  refreshStatus: () => Promise<void>;
}

const Ctx = createContext<AgentStore | null>(null);
const HISTORY_SECONDS = 900;

/** Single poller shared by all pages: real telemetry from the local agent, nothing synthesized. */
export function AgentProvider({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<StatusResponse | null>(null);
  const [inventory, setInventory] = useState<HardwareInventory | null>(null);
  const [latest, setLatest] = useState<TelemetryLatest | null>(null);
  const [history, setHistory] = useState<TelemetrySample[]>([]);
  const [offline, setOffline] = useState<string | null>(null);
  const seeded = useRef(false);

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await api.status());
      setOffline(null);
    } catch (e) {
      setOffline(e instanceof AgentError ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    let alive = true;
    const tick = async () => {
      try {
        if (!seeded.current) {
          const [inv, hist] = await Promise.all([api.hardware(), api.history(HISTORY_SECONDS)]);
          if (!alive) return;
          setInventory(inv);
          setHistory(hist);
          seeded.current = true;
        }
        const l = await api.latest();
        if (!alive) return;
        setLatest(l);
        setOffline(null);
        setHistory((h) => {
          if (h.length && h[h.length - 1]!.seq >= l.sample.seq) return h;
          const cutoff = Date.now() - HISTORY_SECONDS * 1000;
          const next = [...h, l.sample].filter((s) => new Date(s.at).getTime() >= cutoff);
          return next;
        });
      } catch (e) {
        if (!alive) return;
        seeded.current = false;
        setOffline(e instanceof AgentError ? e.message : String(e));
      }
    };
    tick();
    const t = setInterval(tick, 2000);
    refreshStatus();
    const s = setInterval(refreshStatus, 5000);
    return () => {
      alive = false;
      clearInterval(t);
      clearInterval(s);
    };
  }, [refreshStatus]);

  return <Ctx.Provider value={{ status, inventory, latest, history, offline, refreshStatus }}>{children}</Ctx.Provider>;
}

export function useAgent(): AgentStore {
  const c = useContext(Ctx);
  if (!c) throw new Error("useAgent outside AgentProvider");
  return c;
}

/** Poll an arbitrary endpoint. Errors are surfaced, never hidden behind fake data. */
export function usePoll<T>(fn: () => Promise<T>, ms: number, deps: unknown[] = []) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<AgentError | null>(null);
  const [loading, setLoading] = useState(true);
  const fnRef = useRef(fn);
  fnRef.current = fn;
  const run = useCallback(async () => {
    try {
      setData(await fnRef.current());
      setError(null);
    } catch (e) {
      setError(e instanceof AgentError ? e : new AgentError("ERROR", String(e)));
    } finally {
      setLoading(false);
    }
  }, []);
  useEffect(() => {
    run();
    if (ms <= 0) return;
    const t = setInterval(run, ms);
    return () => clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ms, run, ...deps]);
  return { data, error, loading, refresh: run };
}
