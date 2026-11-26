import { useEffect, useState } from "react";
import type { JoinCodeResponse } from "../lib/types";
import { Card, CopyField, Modal, Notice, Toggle } from "./ui";

type TrayEvent = { groups: true } | { room: string; code: JoinCodeResponse } | { error: string };
const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function trayPreference(enabled: boolean | null) {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<boolean>("tray_preference", { enabled });
}

function message(error: unknown) {
  if (error && typeof error === "object" && "message" in error) return String(error.message);
  return String(error);
}

export function useTrayFeedback(openGroups: () => void) {
  const [feedback, setFeedback] = useState<Exclude<TrayEvent, { groups: true }> | null>(null);
  useEffect(() => {
    if (!inTauri) return;
    let active = true;
    const subscription = import("@tauri-apps/api/event").then(({ listen }) => listen<TrayEvent>("tray-feedback", ({ payload }) => {
      if (!active) return;
      if ("groups" in payload) openGroups();
      else setFeedback(payload);
    }));
    void subscription.catch(console.error);
    return () => {
      active = false;
      void subscription.then(unlisten => unlisten(), () => undefined);
    };
  }, [openGroups]);

  if (!feedback) return null;
  const close = () => setFeedback(null);
  return "error" in feedback ? (
    <Modal title="Ncompute tray" onClose={close}><Notice tone="error">{feedback.error}</Notice></Modal>
  ) : (
    <Modal title={`Join ${feedback.room}`} onClose={close}>
      <p className="mb-3 text-[13px] text-ink-2">Share this join code with the person you’re inviting. It expires {new Date(feedback.code.expires_at).toLocaleString()}.</p>
      <CopyField value={feedback.code.join_code} label="Join code" />
    </Modal>
  );
}

export function TraySettings() {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!inTauri) return;
    let active = true;
    void trayPreference(null).then(
      status => { if (active) setEnabled(status); },
      error => { if (active) setError(message(error)); },
    );
    return () => { active = false; };
  }, []);

  async function change(value: boolean) {
    setBusy(true);
    setError(null);
    try { setEnabled(await trayPreference(value)); }
    catch (error) { setError(message(error)); }
    finally { setBusy(false); }
  }

  if (!inTauri) return null;
  return (
    <Card title="System tray">
      <div className="flex items-center justify-between gap-4 text-[13px] text-ink">
        <span>Keep Ncompute running when I close the window</span>
        <Toggle label="Keep Ncompute running when I close the window" checked={enabled ?? false} disabled={enabled === null || busy} onChange={change} />
      </div>
      <p className="text-xs text-ink-2">Your group stays online while Ncompute is in the tray. Open the tray menu to get a join code, pause sharing or quit.</p>
      {error && <Notice tone="error">{error}</Notice>}
    </Card>
  );
}
