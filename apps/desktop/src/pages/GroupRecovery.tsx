import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { Button, Card, cx, Field, inputClass, Modal, Notice } from "../components/ui";
import { api } from "../lib/api";
import { backupCandidates } from "../lib/backupHost";
import { ago } from "../lib/format";
import { base64, saveJobFile } from "../lib/jobWorkspace";
import { useAgent, usePoll } from "../lib/store";
import type { RoomView } from "../lib/types";

/** Status is never colour alone: an icon and the text. */
function HealthLine({ state, children }: { state: "ok" | "warn" | "wait"; children: ReactNode }) {
  return <li className="flex min-h-5 items-center gap-2.5">
    <span className={cx("inline-flex shrink-0", state === "ok" ? "text-ok" : state === "warn" ? "text-warm" : "text-ink-3")} aria-hidden>
      {state === "ok" ? <Icon.Check size={14} /> : state === "warn" ? <Icon.Alert size={14} /> : <Icon.Info size={14} />}
    </span>
    <span className="flex min-w-0 flex-wrap items-center gap-x-2">{children}</span>
  </li>;
}

export function GroupHealth({ rooms, onEngine }: { rooms: RoomView[]; onEngine: () => void }) {
  const { status } = useAgent();
  const engine = usePoll(api.engine, 4000, [], "engine");
  const onlineDevices = new Map(rooms.flatMap(room => room.devices.filter(device => device.online && !device.revoked).map(device => [device.id, device] as const)));
  const online = status?.control_plane.connected;
  return <Card title="Group health">
    <ul className="space-y-2.5 text-[13px] text-ink">
      <HealthLine state={online ? "ok" : "warn"}>{online ? "Group host reachable" : "Reconnecting to the group host"}</HealthLine>
      <HealthLine state={engine.data?.available ? "ok" : engine.loading ? "wait" : "warn"}>
        {engine.data?.available ? "Local job engine ready" : engine.loading ? "Checking the local job engine…" : "Local job engine needs attention"}
        {!engine.loading && !engine.data?.available && <Button variant="ghost" onClick={onEngine}>Open Engine</Button>}
      </HealthLine>
      <HealthLine state={onlineDevices.size > 0 ? "ok" : "warn"}>{onlineDevices.size} {onlineDevices.size === 1 ? "computer online" : "computers online"} across your groups</HealthLine>
    </ul>
    {onlineDevices.size > 0 && <div className="mt-3.5 max-h-40 space-y-2 overflow-auto border-t border-line pt-3.5">
      {[...onlineDevices.values()].map(device => <p key={device.id} className="flex flex-wrap justify-between gap-2 text-xs">
        <span>{device.name}</span>
        <span className="text-ink-2">{!device.summary?.sandbox_available ? "Engine unavailable" :
          device.health === "CRITICAL" ? "Paused for hardware safety" :
          (device.capacity?.cpu_millicores.contributed ?? 0) > 0 ? "CPU sharing enabled" : "CPU sharing paused"}</span>
      </p>)}
    </div>}
  </Card>;
}

export function GroupBackup() {
  const [password, setPassword] = useState("");
  const [confirmed, setConfirmed] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ error: boolean; text: string } | null>(null);
  async function backup(event: FormEvent) {
    event.preventDefault(); setBusy(true); setMessage(null);
    try {
      const result = await api.backupGroup(password);
      saveJobFile("ncompute-group.ncb", result.archive);
      setPassword(""); setConfirmed("");
      setMessage({ error: false, text: "Encrypted backup exported. Keep its passphrase somewhere safe." });
    } catch (err) {
      setMessage({ error: true, text: err instanceof Error ? err.message : String(err) });
    } finally { setBusy(false); }
  }
  return <Card title="Group backup">
    <form onSubmit={backup} className="space-y-3">
      <p className="text-[13px] text-ink-2">Back up this host’s groups, members, and device registrations. Job files and checkpoints are stored separately.</p>
      <div className="grid gap-3 @min-[520px]:grid-cols-2">
        <Field label="Backup passphrase" hint="Use at least 12 characters.">
          <input className={inputClass} type="password" autoComplete="new-password" required minLength={12} maxLength={256} value={password}
            disabled={busy} onChange={e => setPassword(e.target.value)} />
        </Field>
        <Field label="Confirm passphrase">
          <input className={inputClass} type="password" autoComplete="new-password" required value={confirmed}
            disabled={busy} onChange={e => setConfirmed(e.target.value)} />
        </Field>
      </div>
      {message && <Notice tone={message.error ? "error" : "info"}>{message.text}</Notice>}
      <Button type="submit" disabled={busy || password.length < 12 || password !== confirmed}>{busy ? "Exporting…" : "Export encrypted backup"}</Button>
    </form>
  </Card>;
}

export function RestoreGroup({ onBack, onDone }: { onBack: () => void; onDone: () => void }) {
  const { refreshStatus } = useAgent();
  const [archive, setArchive] = useState<File | null>(null);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function restore(event: FormEvent) {
    event.preventDefault();
    if (!archive || busy) return;
    setBusy(true); setError(null);
    try {
      if (archive.size > 10 * 1024 * 1024) throw new Error("Choose a backup of up to 10 MiB.");
      await api.restoreGroup(password, base64(await archive.arrayBuffer()));
      await refreshStatus();
      onDone();
    } catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  }
  return <form onSubmit={restore} className="space-y-4">
    <p className="text-[13px] text-ink-2">Close Ncompute on the old host before moving a group. When the new host is ready, share a fresh join code with its members.</p>
    <Field label="Encrypted group backup"><input type="file" accept=".ncb" className="w-full text-sm" required disabled={busy} onChange={e => setArchive(e.target.files?.[0] ?? null)} /></Field>
    <Field label="Backup passphrase"><input type="password" autoComplete="current-password" className={inputClass} required minLength={12} maxLength={256} disabled={busy} value={password} onChange={e => setPassword(e.target.value)} /></Field>
    {error && <Notice tone="error">{error}</Notice>}
    <div className="flex justify-between gap-2">
      <Button variant="ghost" disabled={busy} onClick={onBack}>Back</Button>
      <Button variant="primary" disabled={busy || !archive} type="submit">{busy ? "Restoring group…" : "Restore group"}</Button>
    </div>
  </form>;
}

const errorText = (err: unknown) => (err instanceof Error ? err.message : String(err));

/** On the hosting computer: choose which computer keeps a copy and can take over (ADR-0027). */
export function BackupHostChoice({ rooms }: { rooms: RoomView[] }) {
  const { status } = useAgent();
  const choice = usePoll(api.backupHostChoice, 15000);
  const candidates = backupCandidates(rooms, status?.device_id);
  const current = choice.data?.backup ?? null;
  // 404: the group host still runs a control plane from before backup hosts (it restarts with the app).
  const unsupported = choice.error?.status === 404;
  const [picked, setPicked] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ error: boolean; text: string } | null>(null);
  useEffect(() => { setPicked(current?.device_id ?? ""); }, [current?.device_id]);

  async function save(deviceId: string | null) {
    setBusy(true); setMessage(null);
    try {
      await api.setBackupHost(deviceId);
      await choice.refresh();
      setMessage({ error: false, text: deviceId ? "Backup host chosen. It copies the group within a minute while it is online." : "This group has no backup host now. Its copy is removed the next time it connects." });
    } catch (err) { setMessage({ error: true, text: errorText(err) }); }
    finally { setBusy(false); }
  }

  return <Card title="Backup host">
    <div className="space-y-3 text-[13px]">
      <p className="text-ink-2">If this computer is away, the backup host can keep the group running. Members move to it by themselves on this network. It receives this host’s key and becomes an admin of your groups, so choose a computer you trust.</p>
      {current && <p>
        <span className="font-medium">{current.name}</span>{" "}
        <span className="text-ink-2">{current.synced_at ? `· copied the group ${ago(current.synced_at)}` : "· waits to copy the group (it needs to be online)"}</span>
      </p>}
      {unsupported
        ? <Notice>The group host on this computer started before this version. Quit Ncompute from the tray and open it again to choose a backup host.</Notice>
        : choice.error && <Notice tone="error">{choice.error.message}</Notice>}
      {unsupported ? null : candidates.length === 0 && !current
        ? <p className="text-ink-3">No other computer in your groups can host yet. Computers running the Ncompute desktop app 0.4 or newer can.</p>
        : <div className="flex flex-wrap items-end gap-2">
          <div className="min-w-[200px] flex-1"><Field label="Computer">
            <select className={inputClass} value={picked} disabled={busy} onChange={e => setPicked(e.target.value)}>
              <option value="">None</option>
              {candidates.map(d => <option key={d.id} value={d.id}>{d.name}{d.online ? "" : " (offline)"}</option>)}
              {current && !candidates.some(d => d.id === current.device_id) && <option value={current.device_id}>{current.name}</option>}
            </select>
          </Field></div>
          <Button variant="primary" disabled={busy || picked === (current?.device_id ?? "")} onClick={() => save(picked || null)}>{busy ? "Saving…" : "Save"}</Button>
        </div>}
      {message && <Notice tone={message.error ? "error" : "ok"}>{message.text}</Notice>}
    </div>
  </Card>;
}

/** On the backup host: its copy, and moving hosting here when the host is away (ADR-0027). */
export function BackupHostStandby() {
  const { refreshStatus } = useAgent();
  const backup = usePoll(api.backupHost, 5000);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const b = backup.data;
  if (!b || (!b.chosen && !b.copied_at)) return null;

  async function takeOver() {
    setBusy(true); setError(null);
    try {
      await api.takeOverHosting();
      setConfirm(false);
      await refreshStatus();
      await backup.refresh();
    } catch (err) { setError(errorText(err)); }
    finally { setBusy(false); }
  }

  const away = !b.host_reachable;
  return <Card title="Backup host">
    <div className="space-y-3 text-[13px]">
      <p className="text-ink-2">This computer keeps a copy of your group, so it can host the group when the host computer is away.</p>
      <p>{b.copied_at ? `Last copy ${ago(b.copied_at)}.` : b.can_host ? "Copying the group…" : "This installation can’t host a group."}</p>
      {b.last_error && <Notice tone="warn">Couldn’t update the copy: {b.last_error}</Notice>}
      {away && b.can_take_over && <Notice tone="warn">The group host hasn’t answered since {ago(b.last_contact)}. If it won’t be back soon, host the group from this computer.</Notice>}
      {b.can_take_over && <Button variant={away ? "primary" : "secondary"} onClick={() => setConfirm(true)}>{away ? "Host the group from this computer" : "Move hosting to this computer"}</Button>}
      {error && !confirm && <Notice tone="error">{error}</Notice>}
    </div>
    {confirm && <Modal title="Host the group from this computer?" onClose={busy ? undefined : () => setConfirm(false)}
      footer={<>
        <Button variant="ghost" disabled={busy} onClick={() => setConfirm(false)}>Cancel</Button>
        <Button variant="primary" disabled={busy} onClick={takeOver}>{busy ? "Starting the group host…" : "Host the group here"}</Button>
      </>}>
      <div className="space-y-3 text-[13px]">
        <p>This computer starts hosting the group with its copy. Computers on this network move to it within a minute, with the same join codes and accounts.</p>
        <p className="text-ink-2">Jobs that were running or waiting on the old host, and its job history, stay on that computer. Submit them again here. When the old host comes back, it joins this computer as a member.</p>
        {!away && <p className="text-ink-2">The current host still answers. It stops hosting as soon as it sees this computer take over.</p>}
        {error && <Notice tone="error">{error}</Notice>}
      </div>
    </Modal>}
  </Card>;
}
