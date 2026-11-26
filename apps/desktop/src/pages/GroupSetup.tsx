import { useState, type FormEvent, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { Button, CopyField, Field, inputClass, Notice } from "../components/ui";
import { api } from "../lib/api";
import { useAgent } from "../lib/store";
import type { JoinCodeResponse } from "../lib/types";

export type HostedGroup = { name: string; invite: JoinCodeResponse };

export function GroupOption({ icon, title, children, onClick }: { icon: ReactNode; title: string; children: ReactNode; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} className="flex w-full items-center gap-4 rounded-[var(--radius)] border border-line bg-surface p-4 text-left shadow-[var(--shadow)] transition-colors hover:border-accent hover:bg-surface-2">
      <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-accent-soft text-accent">{icon}</span>
      <span className="flex-1">
        <span className="block text-[14px] font-semibold text-ink">{title}</span>
        <span className="mt-0.5 block text-[13px] text-ink-2">{children}</span>
      </span>
      <span className="shrink-0 text-ink-3"><Icon.Arrow size={15} /></span>
    </button>
  );
}

export function HostGroup({ onBack, onDone }: { onBack: () => void; onDone: (group: HostedGroup) => void }) {
  const { refreshStatus } = useAgent();
  const [group, setGroup] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const invite = await api.hostGroup(group.trim(), name.trim());
      await refreshStatus();
      onDone({ name: group.trim(), invite });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-4">
      <Field label="Group name">
        <input className={inputClass} value={group} onChange={(e) => setGroup(e.target.value)} required maxLength={80} disabled={busy} autoFocus />
      </Field>
      <Field label="Your name" hint="How your group sees you.">
        <input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={60} autoComplete="name" disabled={busy} />
      </Field>
      <p className="text-[13px] leading-relaxed text-ink-2">Computers join over your local network. If Windows asks for network access, choose private networks.</p>
      {error && <Notice tone="error">{error}</Notice>}
      <div className="flex items-center justify-between">
        <Button variant="ghost" disabled={busy} onClick={onBack}>Back</Button>
        <Button type="submit" variant="primary" size="lg" disabled={busy || !group.trim() || !name.trim()}>
          {busy ? <><Icon.Spinner size={15} /> Starting host…</> : "Create group"}
        </Button>
      </div>
    </form>
  );
}

export function GroupInvite({ group, done }: { group: HostedGroup; done: () => void }) {
  return (
    <div className="flex flex-col gap-4">
      <p className="text-[13px] leading-relaxed text-ink-2">
        Open Ncompute on another computer on the same local network, choose Join a group, and paste this code. Keep Ncompute open on this computer.
      </p>
      <p className="text-[13px] leading-relaxed text-ink-2">
        To run jobs on this computer, turn on resource sharing from Home.
      </p>
      <div className="flex flex-col gap-3 rounded-[var(--radius)] border border-line bg-surface p-5 shadow-[var(--shadow)]">
        <CopyField label="Join code" value={group.invite.join_code} />
        <p className="text-xs text-ink-3">Expires {new Date(group.invite.expires_at).toLocaleDateString()}. You can create another code from Groups.</p>
      </div>
      <div className="flex justify-end">
        <Button variant="primary" size="lg" onClick={done}>Open Ncompute <Icon.Arrow size={15} /></Button>
      </div>
    </div>
  );
}
