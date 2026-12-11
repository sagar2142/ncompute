import { useCallback, useEffect, useState } from "react";
import { isDesktop } from "./api";

/**
 * The join code of an invite link (`ncompute://join/<code>`) that opened Ncompute, or that was
 * clicked while it runs, until the app has shown it. The desktop shell keeps the code until the
 * window takes it, so a link that arrives before the window is ready is not lost.
 */
export function useInviteLink(): [string | null, () => void] {
  const [code, setCode] = useState<string | null>(null);
  useEffect(() => {
    if (!isDesktop) return;
    let gone = false;
    let stop: (() => void) | undefined;
    const take = async () => {
      const { invoke } = await import("@tauri-apps/api/core");
      const c = await invoke<string | null>("take_invite").catch(() => null);
      if (!gone && c) setCode(c);
    };
    void take();
    void import("@tauri-apps/api/event")
      .then(({ listen }) => listen("invite", () => void take()))
      .then((unlisten) => (gone ? unlisten() : (stop = unlisten)))
      .catch(() => undefined);
    return () => {
      gone = true;
      stop?.();
    };
  }, []);
  return [code, useCallback(() => setCode(null), [])];
}
