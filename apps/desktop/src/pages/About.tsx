import { useState } from "react";
import { Icon } from "../components/icons";
import { Button, Card, Columns, KV, Modal, Notice, Page, Progress, Stack } from "../components/ui";
import { api } from "../lib/api";
import { bytes } from "../lib/format";
import { usePoll, useAgent } from "../lib/store";
import { useUpdates, type UpdateInfo } from "../lib/updates";
import { UPDATED_KEY } from "../components/UpdateNotice";
import { TraySettings } from "../components/Tray";

/** Version, where updates come from, and the update itself. */
export function About() {
  const { status } = useAgent();
  const u = useUpdates();
  const engine = usePoll(() => api.engine(), 15000);
  const [open, setOpen] = useState(false);

  return (
    <Page title="About & updates" subtitle="Which version runs here, and how new versions reach this computer.">
      <Columns>
        <Stack>
          <Card title="Updates">
            {!u.supported ? (
              <p className="text-[13px] text-ink-2">Updates are installed by the Ncompute app (not available in this browser preview).</p>
            ) : (
              <div className="flex flex-col gap-4">
                {u.available ? (
                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-[6px] border border-accent/30 bg-accent-soft px-4 py-3">
                    <div>
                      <div className="text-[14px] font-semibold text-ink">Version {u.available.version} is ready</div>
                      <div className="text-xs text-ink-2">
                        From your {u.available.source === "group host" ? "group host" : "update site"}, signed by the Ncompute developer.
                      </div>
                    </div>
                    <Button variant="primary" onClick={() => setOpen(true)}>
                      <Icon.Download size={15} /> Update now
                    </Button>
                  </div>
                ) : (
                  <div className="flex items-center gap-3 text-[13px] text-ink">
                    <span className="flex size-8 items-center justify-center rounded-[6px] bg-ok-soft text-ok">
                      <Icon.Check size={15} />
                    </span>
                    {u.checking ? "Checking…" : u.lastChecked ? "Ncompute is up to date." : "Not checked yet."}
                  </div>
                )}
                {u.error && <Notice tone="warn">Could not check: {u.error}</Notice>}
                <div className="flex items-center gap-3">
                  <Button onClick={() => u.check()} disabled={u.checking}>
                    <Icon.Refresh size={15} /> {u.checking ? "Checking…" : "Check now"}
                  </Button>
                  <span className="text-xs text-ink-3">{u.lastChecked ? `Last checked ${u.lastChecked.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}` : ""} · checks every 4 hours</span>
                </div>
              </div>
            )}
          </Card>
          {u.available?.notes && (
            <Card title={`What's new in ${u.available.version}`}>
              <p className="whitespace-pre-line text-[13px] leading-relaxed text-ink-2">{u.available.notes}</p>
            </Card>
          )}
        </Stack>
        <Stack>
          <Card title="This installation">
            <KV
              rows={[
                ["App", u.appVersion ? `v${u.appVersion}` : "—"],
                ["Agent", status ? `v${status.agent_version}` : "—"],
                ["Engine", engine.data?.version ?? "—"],
                ["Computer", status?.device_name ?? "—"],
              ]}
            />
          </Card>
          <TraySettings />
          <Card title="How updates stay safe">
            <ul className="flex flex-col gap-3 text-xs leading-relaxed text-ink-2">
              <li className="flex gap-2.5">
                <span className="mt-0.5 text-accent">
                  <Icon.Key size={14} />
                </span>
                Every release is signed with the developer's private key. This app has the matching public key built in and refuses anything else, even from
                your own group host.
              </li>
              <li className="flex gap-2.5">
                <span className="mt-0.5 text-accent">
                  <Icon.Lock size={14} />
                </span>
                Releases come from your group's host over the same encrypted, key-pinned connection as everything else.
              </li>
              <li className="flex gap-2.5">
                <span className="mt-0.5 text-accent">
                  <Icon.Move size={14} />
                </span>
                Before installing, jobs running here save their progress and continue on other computers.
              </li>
            </ul>
          </Card>
        </Stack>
      </Columns>
      {open && u.available && <UpdateDialog info={u.available} onClose={() => setOpen(false)} />}
    </Page>
  );
}

/** Confirm, download with progress, then the app restarts on the new version. */
export function UpdateDialog({ info, onClose }: { info: UpdateInfo; onClose: () => void }) {
  const u = useUpdates();
  const [phase, setPhase] = useState<"ask" | "downloading" | "installing" | "failed">("ask");
  const [got, setGot] = useState<{ d: number; t: number | null }>({ d: 0, t: null });
  const [error, setError] = useState<string | null>(null);
  const start = async () => {
    setPhase("downloading");
    try {
      // Shown once by the new version ("Updated to …: what's new").
      localStorage.setItem(UPDATED_KEY, JSON.stringify({ version: info.version, notes: info.notes }));
    } catch {
      /* storage unavailable: no memo after the update */
    }
    try {
      await u.install((d, t) => {
        setGot({ d, t });
        if (t && d >= t) setPhase("installing");
      });
      setPhase("installing");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setPhase("failed");
    }
  };
  return (
    <Modal
      title={`Update to version ${info.version}`}
      onClose={phase === "ask" || phase === "failed" ? onClose : () => undefined}
      footer={
        phase === "ask" ? (
          <>
            <Button onClick={onClose}>Later</Button>
            <Button variant="primary" onClick={start}>
              <Icon.Download size={15} /> Restart and update
            </Button>
          </>
        ) : phase === "failed" ? (
          <Button onClick={onClose}>Close</Button>
        ) : undefined
      }
    >
      {phase === "ask" && (
        <div className="flex flex-col gap-3">
          {info.notes?.trim() && (
            <div className="rounded-[6px] border border-line bg-surface-2 px-3.5 py-3">
              <div className="text-xs font-semibold text-ink">What's new in {info.version}</div>
              <p className="mt-1 max-h-[180px] overflow-y-auto whitespace-pre-line text-[13px] leading-relaxed text-ink-2">{info.notes.trim()}</p>
            </div>
          )}
          <p className="text-[13px] leading-relaxed text-ink-2">
            Ncompute downloads version {info.version} (you have {info.current_version}), checks the developer's signature, and restarts. Jobs running here
            save their progress and continue on other computers; this takes about a minute.
          </p>
        </div>
      )}
      {(phase === "downloading" || phase === "installing") && (
        <div className="flex flex-col gap-3">
          <div className="flex justify-between text-xs">
            <span className="font-medium text-ink">{phase === "downloading" ? "Downloading" : "Checking the signature and installing…"}</span>
            <span className="num text-ink-3">
              {bytes(got.d)}
              {got.t ? ` of ${bytes(got.t)}` : ""}
            </span>
          </div>
          {got.t && phase === "downloading" ? <Progress value={got.d} max={got.t} /> : <Progress />}
          <p className="text-xs text-ink-3">The app closes and opens again on the new version.</p>
        </div>
      )}
      {phase === "failed" && <Notice tone="error">The update was not installed: {error}. Nothing was changed.</Notice>}
    </Modal>
  );
}
