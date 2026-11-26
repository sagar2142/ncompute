import { useState, type FormEvent } from "react";
import { Button, Card, Field, inputClass, Notice } from "../components/ui";
import { api } from "../lib/api";
import { base64, saveJobFile } from "../lib/jobWorkspace";
import { useAgent, usePoll } from "../lib/store";
import type { RoomView } from "../lib/types";

export function GroupHealth({ rooms, onEngine }: { rooms: RoomView[]; onEngine: () => void }) {
  const { status } = useAgent();
  const engine = usePoll(api.engine, 4000);
  const onlineDevices = new Map(rooms.flatMap(room => room.devices.filter(device => device.online && !device.revoked).map(device => [device.id, device] as const)));
  const online = status?.control_plane.connected;
  return <Card title="Group health">
    <ul className="space-y-2 text-[13px]">
      <li className={online ? "text-ok" : "text-warn"}>{online ? "Group host reachable" : "Reconnecting to the group host"}</li>
      <li className={engine.data?.available ? "text-ok" : "text-ink-2"}>{engine.data?.available
        ? "Local job engine ready"
        : engine.loading ? "Checking the local job engine…" : "Local job engine needs attention"}
        {!engine.loading && !engine.data?.available && <Button variant="ghost" onClick={onEngine}>Open Engine</Button>}
      </li>
      <li className="text-ink-2">{onlineDevices.size} {onlineDevices.size === 1 ? "computer online" : "computers online"} across your groups</li>
    </ul>
    {onlineDevices.size > 0 && <div className="mt-3 max-h-32 space-y-2 overflow-auto border-t border-line pt-3">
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
      <div className="grid gap-3 sm:grid-cols-2">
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
