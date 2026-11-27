import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";

/** A newer signed release (ADR-0020). */
export interface UpdateInfo {
  version: string;
  current_version: string;
  notes: string | null;
  date: string | null;
  source: "group host" | "online";
}

export type UpdateProgress =
  | { phase: "downloading"; downloaded: number; total: number | null }
  | { phase: "verifying" | "installing" };

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const CHECK_EVERY_MS = 4 * 60 * 60 * 1000;

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    const err = e as { message?: string };
    throw new Error(err.message ?? String(e));
  }
}

interface UpdateStore {
  supported: boolean;
  appVersion: string | null;
  available: UpdateInfo | null;
  checking: boolean;
  lastChecked: Date | null;
  error: string | null;
  check: () => Promise<void>;
  install: (version: string, onProgress: (progress: UpdateProgress) => void) => Promise<void>;
}

const Ctx = createContext<UpdateStore | null>(null);

/** Checks for updates shortly after start and every 4 hours (installed app only). */
export function UpdateProvider({ children }: { children: ReactNode }) {
  const [appVersion, setAppVersion] = useState<string | null>(null);
  const [available, setAvailable] = useState<UpdateInfo | null>(null);
  const [checking, setChecking] = useState(false);
  const [lastChecked, setLastChecked] = useState<Date | null>(null);
  const [error, setError] = useState<string | null>(null);

  const check = useCallback(async () => {
    if (!inTauri) return;
    setChecking(true);
    setError(null);
    try {
      setAvailable(await invoke<UpdateInfo | null>("update_check"));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setChecking(false);
      setLastChecked(new Date());
    }
  }, []);

  const install = useCallback(async (version: string, onProgress: (progress: UpdateProgress) => void) => {
    const { listen } = await import("@tauri-apps/api/event");
    const stop = await listen<UpdateProgress>("update-progress", (e) => onProgress(e.payload));
    try {
      // On success the app closes, the installer runs and the new version starts.
      await invoke<void>("update_install", { version });
    } finally {
      stop();
    }
  }, []);

  useEffect(() => {
    // Development only: `?update=1` previews the update memo, sidebar card and dialog.
    if (import.meta.env.DEV && new URLSearchParams(window.location.search).get("update") === "1") {
      setAppVersion("0.1.3");
      setAvailable({
        version: "0.1.4",
        current_version: "0.1.3",
        notes: "Computers page shows each laptop's battery health.\nFaster sign-in after a restart.",
        date: null,
        source: "online",
      });
      return;
    }
    if (!inTauri) return;
    invoke<string>("app_version").then(setAppVersion, () => undefined);
    // Let the agent start and reach the group host first.
    const first = setTimeout(check, 20000);
    const every = setInterval(check, CHECK_EVERY_MS);
    return () => {
      clearTimeout(first);
      clearInterval(every);
    };
  }, [check]);

  return <Ctx.Provider value={{ supported: inTauri, appVersion, available, checking, lastChecked, error, check, install }}>{children}</Ctx.Provider>;
}

export function useUpdates(): UpdateStore {
  const c = useContext(Ctx);
  if (!c) throw new Error("useUpdates outside UpdateProvider");
  return c;
}
