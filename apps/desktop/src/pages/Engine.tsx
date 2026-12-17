import { useState, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { Button, Card, Columns, KV, Meter, Modal, Notice, Page, Stack } from "../components/ui";
import { AgentError, api, isDesktop } from "../lib/api";
import { bytes } from "../lib/format";
import { usePoll } from "../lib/store";
import { EngineChecklist, ImageList } from "./Onboarding";

/** The Ncompute engine (ADR-0017): what it is, its state, its job environments. */
export function Engine() {
  const engine = usePoll(() => api.engine(), 2000, [], "engine");
  const e = engine.data;
  const [confirm, setConfirm] = useState(false);
  const [msg, setMsg] = useState<{ tone: "info" | "error"; text: string } | null>(null);
  const [importing, setImporting] = useState(false);
  const managed = e?.kind === "ncompute";
  const missing = e?.images.some((i) => i.state === "waiting" || i.state === "failed");

  const run = async (f: () => Promise<unknown>, ok: string) => {
    setMsg(null);
    try {
      await f();
      setMsg({ tone: "info", text: ok });
      await engine.refresh();
    } catch (err) {
      setMsg({ tone: "error", text: err instanceof AgentError ? err.message : String(err) });
    }
  };

  const importFile = async () => {
    setImporting(true);
    setMsg(null);
    try {
      if (await api.importEnvironment()) {
        setMsg({ tone: "info", text: "The engine is checking the file and installing the job environment." });
        await engine.refresh();
      }
    } catch (err) {
      setMsg({ tone: "error", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setImporting(false);
    }
  };

  return (
    <Page
      title="Engine"
      subtitle="The private environment where jobs from your group run on this computer."
      actions={
        managed && (
          <>
            <Button onClick={() => run(() => api.restartEngine(), "Restarting the engine")}>
              <Icon.Refresh size={15} /> Restart
            </Button>
            <Button variant="danger" onClick={() => setConfirm(true)}>
              <Icon.Trash size={15} /> Remove
            </Button>
          </>
        )
      }
    >
      {msg && <Notice tone={msg.tone === "error" ? "error" : "info"}>{msg.text}</Notice>}
      {engine.error && <Notice tone="error">{engine.error.message}</Notice>}
      <Columns>
        <Stack>
          <EngineChecklist engine={e} />
          <Card
            title="Job environments"
            aside={isDesktop && missing && (
              <Button disabled={importing || !e?.available} onClick={importFile} title="A .tar or .tar.001 file from the Ncompute release page">
                Import from a file
              </Button>
            )}
            pad={!(e && e.images.length > 0)}
          >
            {e && e.images.length > 0 ? (
              <ImageList images={e.images} flush />
            ) : (
              <p className="text-xs text-ink-2">
                {e?.kind === "docker" ? "Development mode: jobs use the images in Docker on this computer." : "This build pins no job environments."}
              </p>
            )}
          </Card>
          <StorageCard />
        </Stack>
        <Stack>
          <Card title="Details">
            <KV
              rows={[
                ["Engine", e ? (e.kind === "ncompute" ? "Ncompute engine (WSL 2)" : "Docker (development)") : "…"],
                ["Version", e?.version ?? "—"],
                ["Processors visible", e?.cpus ?? "—"],
                ["Memory visible", e?.memory_bytes ? bytes(e.memory_bytes) : "—"],
                ["GPU jobs", e?.gpu ? "Supported" : "Not available"],
              ]}
            />
          </Card>
          <Card title="How it keeps this computer safe">
            <ul className="flex flex-col gap-3">
              <Point icon={<Icon.Lock size={15} />} title="Sees one folder">
                The engine cannot see your drives. Only Ncompute's own job folder is shared with it.
              </Point>
              <Point icon={<Icon.Shield size={15} />} title="Locked-down jobs">
                Every job runs as an unprivileged user, read-only, without network unless you allow it, inside a virtual machine.
              </Point>
              <Point icon={<Icon.Link size={15} />} title="Private control line">
                Only this app's agent can command the engine: mutual TLS with keys made fresh at every start.
              </Point>
              <Point icon={<Icon.Box size={15} />} title="Verified software">
                Job environments come with the app, from your group's computers or from the Ncompute release page, and are checked against fingerprints built into this app.
              </Point>
            </ul>
          </Card>
        </Stack>
      </Columns>
      {confirm && (
        <Modal
          title="Remove the engine?"
          onClose={() => setConfirm(false)}
          footer={
            <>
              <Button onClick={() => setConfirm(false)}>Cancel</Button>
              <Button
                variant="danger"
                onClick={() => {
                  setConfirm(false);
                  run(() => api.removeEngine(), "Engine removed. Sharing is off; restart the engine to use it again.");
                }}
              >
                Remove engine
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            Running jobs stop (with a checkpoint where possible) and continue on another computer. Sharing turns off, and the engine is deleted
            with its job environments, freeing the disk space it used. Uninstalling Ncompute does this too.
          </p>
        </Modal>
      )}
    </Page>
  );
}

/** What the group's work keeps on this computer's disk, against the limit the owner set. */
function StorageCard() {
  const storage = usePoll(() => api.storage(), 30000, [], "storage");
  const s = storage.data;
  const packages = s?.environments_bytes ?? 0;
  const used = (s?.usage_bytes ?? 0) + packages;
  return (
    <Card title="Disk used for the group" aside={s && !s.quota_bytes ? <span className="num">{bytes(used)}</span> : undefined}>
      {storage.error ? <Notice tone="error">{storage.error.message}</Notice> : !s ? <p className="text-xs text-ink-3">Reading…</p> : (
        <div className="flex flex-col gap-4">
          {/* The limit covers both (the agent removes unpacked packages first). */}
          {!!s.quota_bytes && <Meter value={used} max={s.quota_bytes} label="Of your limit" detail={`${bytes(used)} of ${bytes(s.quota_bytes)}`} tone={used > s.quota_bytes ? "warn" : "accent"} />}
          <KV
            rows={[
              ["Files and checkpoints", bytes(s.usage_bytes)],
              ...(s.environments_bytes !== undefined ? [["Packages for jobs", packages ? bytes(packages) : "none installed"] as [string, string]] : []),
            ]}
          />
          <p className="text-[11px] text-ink-3">Packages no job used for a week are removed; at the limit, packages and then old files go first. Set the limit under Sharing.</p>
        </div>
      )}
    </Card>
  );
}

function Point({ icon, title, children }: { icon: ReactNode; title: string; children: ReactNode }) {
  return (
    <li className="flex gap-3">
      <span className="mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-lg bg-accent-soft text-accent">{icon}</span>
      <div>
        <div className="text-[13px] font-semibold text-ink">{title}</div>
        <div className="text-xs leading-relaxed text-ink-2">{children}</div>
      </div>
    </li>
  );
}
