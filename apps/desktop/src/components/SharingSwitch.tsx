import { useState } from "react";
import { api } from "../lib/api";
import { sharingState, type SharingState } from "../lib/sharingState";
import { useAgent, usePoll, useTelemetry } from "../lib/store";
import type { SharingPolicy } from "../lib/types";
import { Button, cx, Modal, Notice, Toggle } from "./ui";

/** This computer's sharing as it is right now, not only as it is set. */
export function useSharing() {
  const { status } = useAgent();
  const { latest } = useTelemetry();
  const policy = usePoll(() => api.sharing(), 4000, [], "sharing");
  const judge = (p: SharingPolicy) => sharingState(p, latest, status?.owner_busy);
  return { policy, judge, state: policy.data ? judge(policy.data) : null };
}

const onBattery = (s: SharingState | null) => s?.kind === "battery" || s?.kind === "battery-low";

/**
 * The sharing switch (top bar, Home). It is off while the battery keeps this computer from sharing,
 * even if the settings say on; pressing it then says why and offers to share on battery too.
 */
export function SharingSwitch({ go, className }: { go: (p: string) => void; className?: string }) {
  const { policy, judge, state } = useSharing();
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  /** Save the switch; what sharing is then, or null if it could not be saved. */
  const save = async (enabled: boolean, battery = false) => {
    setBusy(true);
    setError(null);
    try {
      const p = await api.sharing();
      const next = { ...p, enabled, power: { ...p.power, allow_on_battery: p.power.allow_on_battery || battery } };
      await api.saveSharing(next);
      await policy.refresh();
      return judge(next);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return null;
    } finally {
      setBusy(false);
    }
  };
  const press = async (on: boolean) => {
    if (onBattery(state)) return setAsking(true);
    // Turned on, but the battery keeps it from sharing: say so at once.
    if (onBattery(await save(on))) setAsking(true);
  };
  const close = () => {
    setAsking(false);
    setError(null);
  };

  return (
    <>
      <div className={cx("flex h-8 items-center gap-2.5 rounded-[6px] px-2.5", className)} title={state?.detail ?? undefined}>
        <span className={cx("text-xs font-medium whitespace-nowrap", state?.active ? "text-ink" : "text-ink-2")}>{state?.short ?? "Sharing"}</span>
        {/* A game, heat or closed hours pass by themselves: the switch stays on, the words say it. */}
        <Toggle checked={!!policy.data?.enabled && !onBattery(state)} onChange={(v) => void press(v)} label="Share this computer" disabled={!policy.data || busy} />
      </div>
      {asking && (
        <Modal
          title={state?.title ?? "Sharing"}
          onClose={close}
          footer={
            <>
              <Button disabled={busy} onClick={async () => { if (await save(false)) close(); }}>Turn sharing off</Button>
              <Button disabled={busy} onClick={close}>Wait until plugged in</Button>
              {state?.kind === "battery-low" ? (
                <Button variant="primary" onClick={() => { close(); go("sharing"); }}>Open settings</Button>
              ) : (
                <Button variant="primary" disabled={busy} onClick={async () => { const next = await save(true, true); if (next && !onBattery(next)) close(); }}>Share on battery</Button>
              )}
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">{state?.detail}</p>
          {state?.kind === "battery" && (
            <p className="mt-2 text-[13px] leading-relaxed text-ink-2">
              Shared work uses the battery faster. On battery this computer takes short jobs and jobs that save their progress, with half of what it shares otherwise, and stops
              below {policy.data?.power.min_battery_pct}%. You can change this under This PC → Sharing.
            </p>
          )}
          {error && <div className="mt-3"><Notice tone="error">{error}</Notice></div>}
        </Modal>
      )}
      {error && !asking && (
        <Modal title="Sharing settings" onClose={() => setError(null)} footer={<Button onClick={() => setError(null)}>OK</Button>}>
          <Notice tone="error">{error}</Notice>
        </Modal>
      )}
    </>
  );
}
