import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from "react";
import { BrandMark } from "../components/BrandMark";
import { NearbyGroups } from "../components/NearbyGroups";
import { Icon } from "../components/icons";
import { Button, cx, Field, inputClass, Modal, Notice } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { codeFromText } from "../lib/invite";
import { useAgent } from "../lib/store";
import { GroupInvite, GroupOption, HostGroup, type HostedGroup } from "./GroupSetup";

/*
 * Joining without a sign-in (ADR-0023): a computer joins its group with the join code and
 * its owner's name. The group host gets an account for this computer automatically; its
 * password is random and stays encrypted on this computer. Nobody types an email or a
 * password, and the agent signs in again by itself whenever a session ends.
 */

/** Plain-language messages for what the agent and the group host answer. */
export function joinError(e: unknown): string {
  const m = e instanceof AgentError ? e.message : String(e);
  const status = e instanceof AgentError ? e.status : undefined;
  if (/does not match the join code/i.test(m)) return "The computer at that address is not your group's host (its key does not match the join code). Ask the host for a new join code.";
  if (/registered to another account/i.test(m)) return "This computer already belongs to someone else in that group. Ask the group's owner to remove it first.";
  if (/too many attempts/i.test(m)) return m.replace(/^.*?Too many/i, "Too many");
  if (/invite code invalid or expired/i.test(m)) return "This join code has expired or was used too often. Ask the host for a new one.";
  if (/checksum|invalid join code|not a join code|base32|length/i.test(m)) return "That is not a valid join code. Check for typos, or copy it again.";
  if (/error sending request|connect|timed out|unreachable|network/i.test(m) || status === 502)
    return "Could not reach the group's host. Check that both computers are on the same network and that the host is running.";
  return m.replace(/^control plane returned \d+: /, "");
}

/** The name this computer's owner chose, and the account behind it. */
export function useAccountName(): { name: string; email: string; deviceAccount: boolean } {
  const { status } = useAgent();
  return useMemo(() => {
    const cp = status?.control_plane;
    const email = cp?.signed_in_as ?? "";
    const deviceAccount = email.endsWith(".invalid");
    const fallback = deviceAccount ? (email.split("@")[0]?.replace(/\.[0-9a-f]{8}$/, "").replace(/-/g, " ") ?? "") : email.split("@")[0];
    return { name: cp?.display_name || fallback || "You", email, deviceAccount };
  }, [status]);
}

/**
 * Join code + name (+ share the graphics card): joins the group and shares this computer.
 * The code field also takes an invite link or a whole invite message; `initialCode` comes from
 * an invite link that opened the app, and joining still waits for the person to confirm.
 */
export function JoinForm({ onDone, onBack, initialCode }: { onDone: () => void; onBack?: () => void; initialCode?: string | null }) {
  const { status, inventory, refreshStatus } = useAgent();
  const [code, setCode] = useState(initialCode ?? "");
  const joinCode = codeFromText(code);
  const [name, setName] = useState(status?.control_plane.display_name ?? "");
  const gpu = inventory?.gpus[0];
  const [shareGpu, setShareGpu] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const [checkResult, setCheckResult] = useState<string | null>(null);
  const cores = inventory ? Math.min(8, Math.max(1, Math.floor(inventory.cpu.logical_cores / 2))) : null;
  const memGiB = inventory ? Math.max(1, Math.min(8, Math.floor(inventory.memory.total_bytes / 4 / 2 ** 30))) : null;

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.joinWithCode(joinCode, name.trim(), !!gpu && shareGpu);
      await refreshStatus();
      onDone();
    } catch (err) {
      setError(joinError(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-4">
      {initialCode ? (
        <Notice tone="info">Opened from an invite link. Join only if you expected an invite to this group: its members' jobs will run on this computer, within your limits.</Notice>
      ) : (
        <NearbyGroups />
      )}
      <Field label="Join code" hint="From the person who runs your group: the code, the invite link or the whole invite message. It tells this computer exactly which host to trust.">
        <textarea
          className={cx(inputClass, "h-auto resize-none py-2 font-mono text-[13px] uppercase leading-relaxed tracking-wider")}
          rows={2}
          placeholder="XXXXX-XXXXX-XXXXX-…"
          value={code}
          onChange={(e) => { setCode(e.target.value); setCheckResult(null); }}
          required
          spellCheck={false}
          autoFocus={!initialCode}
        />
      </Field>
      <Field label="Your name" hint="How your group sees you and this computer.">
        <input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={60} autoComplete="name" placeholder="For example Maria" autoFocus={!!initialCode && !name} />
      </Field>
      {gpu ? (
        <label className="flex cursor-pointer items-start gap-3 rounded-[6px] bg-surface-2 p-3">
          <input type="checkbox" className="mt-0.5 size-4 accent-[var(--accent)]" checked={shareGpu} onChange={(e) => setShareGpu(e.target.checked)} />
          <span>
            <span className="block text-[13px] font-medium text-ink">Also share my graphics card</span>
            <span className="block text-xs text-ink-2">{gpu.name}. Up to three quarters of its memory; jobs pause above 80 °C.</span>
          </span>
        </label>
      ) : (
        <div className="flex items-center gap-2.5 rounded-[6px] bg-surface-2 px-3 py-2.5 text-xs text-ink-2">
          <Icon.Chip size={14} /> No NVIDIA graphics card here: this computer shares its processor and memory.
        </div>
      )}
      <div className="rounded-[6px] bg-surface-2 px-3 py-2.5 text-xs leading-relaxed text-ink-2">
        Starts with modest limits
        {cores !== null && memGiB !== null ? (
          <>
            : up to <b className="text-ink">{cores} cores</b> and <b className="text-ink">{memGiB} GiB</b> of memory
          </>
        ) : null}
        , never on battery. Change them any time under Resource sharing.
      </div>
      {error && <Notice tone="error">{error}</Notice>}
      {checkResult && <Notice tone="info">{checkResult}</Notice>}
      <Button disabled={checking || busy || !joinCode} onClick={async () => {
        setChecking(true); setError(null); setCheckResult(null);
        try {
          const checks = await api.checkGroup(joinCode);
          const where = checks.found_on_network ? "Host verified at its new address on this network." : "Host verified.";
          setCheckResult(checks.engine_ready
            ? `${where} This computer's job engine is ready.`
            : `${where} Finish engine setup before running jobs on this computer.`);
        } catch (err) {
          setError(err instanceof Error ? err.message : String(err));
        } finally { setChecking(false); }
      }}>{checking ? "Checking the host…" : "Check group connection"}</Button>
      <Button type="submit" variant="primary" size="lg" full disabled={busy || checking || !joinCode || !name.trim()}>
        {busy ? (
          <>
            <Icon.Spinner size={15} /> Joining
          </>
        ) : (
          "Join group"
        )}
      </Button>
      <p className="text-center text-[11px] leading-relaxed text-ink-3">
        No email or password needed: your group's host creates an account for this computer, whose key stays encrypted here. Your name may be shared with
        the Ncompute developer.
      </p>
      {onBack && <div><Button variant="ghost" disabled={busy} onClick={onBack}>Back</Button></div>}
    </form>
  );
}

/** Full-window frame: brand panel + one task. */
export function AuthFrame({ title, subtitle, children }: { title: string; subtitle?: ReactNode; children: ReactNode }) {
  return (
    <div className="grid h-full grid-cols-1 overflow-hidden md:grid-cols-[minmax(300px,380px)_minmax(0,1fr)]">
      <aside className="hidden flex-col bg-side px-9 py-9 text-side-ink md:flex">
        <div className="flex items-center gap-2.5">
          <BrandMark size={30} />
          <div className="text-[16px] font-semibold tracking-[-0.01em]">Ncompute</div>
        </div>
        <div className="mt-14 text-[22px] font-semibold leading-snug tracking-[-0.015em]">Spare computing power, shared with people you trust.</div>
        <ul className="mt-8 flex flex-col gap-5 text-[13px]">
          <SidePoint icon={<Icon.Lock size={16} />} title="Private groups">Only computers with a join code from your host can come in, over encrypted, key-pinned connections.</SidePoint>
          <SidePoint icon={<Icon.Box size={16} />} title="Jobs in a locked box">A separate engine runs every job. It never sees your files, apps or home network.</SidePoint>
          <SidePoint icon={<Icon.Pause size={16} />} title="You stay in charge">Limits you set, never on battery, paused when hot, and a stop button that always works.</SidePoint>
        </ul>
      </aside>
      <main className="min-h-0 overflow-y-auto bg-bg">
        <div className="mx-auto flex min-h-full w-full max-w-[440px] flex-col justify-center px-6 py-10">
          <h1 className="text-[24px] font-semibold leading-tight tracking-[-0.02em] text-ink">{title}</h1>
          {subtitle && <p className="mt-2 text-[13px] leading-relaxed text-ink-2">{subtitle}</p>}
          <div className="@container mt-7">{children}</div>
        </div>
      </main>
    </div>
  );
}

function SidePoint({ icon, title, children }: { icon: ReactNode; title: string; children: ReactNode }) {
  return (
    <li className="flex gap-3">
      <span className="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-[6px] bg-side-2 text-[var(--ok)]">{icon}</span>
      <span>
        <span className="block font-semibold">{title}</span>
        <span className="mt-0.5 block text-xs leading-relaxed text-side-muted">{children}</span>
      </span>
    </li>
  );
}

/**
 * This computer has a group but no session: it was disconnected by its owner, or its
 * session ended and the agent could not sign in again. Joining with a code reconnects it.
 */
export function ReconnectScreen({ onDone, onHost, inviteCode }: { onDone: () => void; onHost: () => void; inviteCode?: string | null }) {
  const { status, refreshStatus } = useAgent();
  const [waited, setWaited] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [joining, setJoining] = useState(!!inviteCode);
  useEffect(() => {
    if (inviteCode) setJoining(true);
  }, [inviteCode]);
  useEffect(() => {
    // The agent signs in again by itself after a session ends: give it a moment first.
    const t = setTimeout(() => setWaited(true), status?.control_plane.session_expired ? 0 : 8000);
    return () => clearTimeout(t);
  }, [status?.control_plane.session_expired]);
  if (!waited)
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 bg-bg text-[13px] text-ink-2">
        <Icon.Spinner size={18} /> Reconnecting to your group…
      </div>
    );
  if (status?.control_plane.local_host) {
    return (
      <AuthFrame title="Reconnect to your group" subtitle="This computer hosts the group. Reconnect to manage it and create join codes.">
        <div className="flex flex-col gap-4">
          {error && <Notice tone="error">{error}</Notice>}
          <Button variant="primary" size="lg" full disabled={busy} onClick={async () => {
            setBusy(true);
            setError(null);
            try {
              await api.resumeHost();
              await refreshStatus();
              onDone();
            } catch (err) {
              setError(err instanceof Error ? err.message : String(err));
            } finally {
              setBusy(false);
            }
          }}>
            {busy ? "Reconnecting…" : "Reconnect"}
          </Button>
        </div>
      </AuthFrame>
    );
  }
  if (joining) return (
    <AuthFrame title="Join your group" subtitle={`${status?.device_name ?? "This computer"} is not connected to a group. Paste a join code from the group's host to connect it.`}>
      <JoinForm key={inviteCode ?? ""} initialCode={inviteCode} onDone={onDone} onBack={() => setJoining(false)} />
    </AuthFrame>
  );
  return (
    <AuthFrame title="Host or join a group">
      <div className="flex flex-col gap-3">
        <GroupOption icon={<Icon.Group size={18} />} title="Host a group" onClick={onHost}>
          Start a private group on this computer and get a join code to share.
        </GroupOption>
        <GroupOption icon={<Icon.Arrow size={18} />} title="Join a group" onClick={() => setJoining(true)}>
          Connect to a group with a join code from its host.
        </GroupOption>
      </div>
    </AuthFrame>
  );
}

export function HostGroupScreen({ onBack, onDone }: { onBack: () => void; onDone: () => void }) {
  const [group, setGroup] = useState<HostedGroup | null>(null);
  if (group) return (
    <AuthFrame title={`Invite computers to “${group.name}”`}>
      <GroupInvite group={group} done={onDone} />
    </AuthFrame>
  );
  return (
    <AuthFrame title="Host a group" subtitle="Create a group on this computer. Ncompute will connect this computer to the new group.">
      <HostGroup onBack={onBack} onDone={setGroup} />
    </AuthFrame>
  );
}

/**
 * An invite link clicked while this computer is already in a group. Another room on the same
 * host is simply joined; a code for another host moves this computer to that group, so the
 * dialog says so before the person confirms.
 */
export function JoinInviteDialog({ code, onClose, onJoined }: { code: string; onClose: () => void; onJoined: () => void }) {
  const [info, setInfo] = useState<{ connected: boolean; current_host: boolean } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setInfo(null);
    setError(null);
    api.codeInfo(code).then(
      (i) => live && setInfo(i),
      (e) => live && setError(joinError(e)),
    );
    return () => {
      live = false;
    };
  }, [code]);
  return (
    <Modal title="Join a group from an invite link" onClose={onClose} width={480}>
      {error ? (
        <div className="flex flex-col gap-3">
          <Notice tone="error">{error}</Notice>
          <div className="flex justify-end"><Button onClick={onClose}>Close</Button></div>
        </div>
      ) : !info ? (
        <div className="flex items-center gap-2 py-6 text-[13px] text-ink-2"><Icon.Spinner size={15} /> Reading the invite…</div>
      ) : (
        <div className="flex max-h-[70vh] flex-col gap-3 overflow-y-auto">
          {info.connected && !info.current_host && (
            <Notice tone="warn">
              This invite is for another group host. Joining moves this computer to that group: it stops taking jobs from your current group, and you can
              come back later with a join code from your current host.
            </Notice>
          )}
          <JoinForm key={code} initialCode={code} onDone={onJoined} onBack={onClose} />
        </div>
      )}
    </Modal>
  );
}
