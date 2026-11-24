import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from "react";
import { Icon } from "../components/icons";
import { Button, cx, Field, inputClass, Notice, Segmented } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { useAgent } from "../lib/store";
import type { AccountAuthResponse, AuthMode } from "../lib/types";

/** Plain-language messages for what the agent and the group host answer. */
export function authError(e: unknown): string {
  const m = e instanceof AgentError ? e.message : String(e);
  const status = e instanceof AgentError ? e.status : undefined;
  if (/does not match the join code/i.test(m)) return "The computer at that address is not your group's host (its key does not match the join code). Ask the host for a new join code.";
  if (/registered to another account/i.test(m))
    return "This computer is already registered to another account. Sign in with that account, or ask its owner to remove the computer first.";
  if (/too many attempts/i.test(m)) return m.replace(/^.*?Too many/i, "Too many");
  if (/wrong email or password|invalid email or password/i.test(m)) return "Wrong email or password.";
  if (/already exists|already registered/i.test(m)) return "An account with this email already exists. Sign in instead.";
  if (/invite code invalid or expired/i.test(m)) return "This join code has expired or was used too often. Ask the host for a new one.";
  if (/error sending request|connect|timed out|unreachable|network/i.test(m) || status === 502)
    return "Could not reach the group's host. Check that both computers are on the same network and that the host is running.";
  return m.replace(/^control plane returned \d+: /, "");
}

/** Password strength from length and variety (the host enforces the rules). */
function strength(pw: string): { score: 0 | 1 | 2 | 3; label: string } {
  if (!pw) return { score: 0, label: "" };
  if (pw.length < 10) return { score: 0, label: `${10 - pw.length} more character${10 - pw.length === 1 ? "" : "s"}` };
  const kinds = [/[a-z]/, /[A-Z]/, /\d/, /[^A-Za-z0-9]/].filter((r) => r.test(pw)).length;
  const s = pw.length >= 16 || kinds >= 3 ? (pw.length >= 14 && kinds >= 3 ? 3 : 2) : 1;
  return { score: s as 1 | 2 | 3, label: ["", "Fair", "Good", "Strong"][s]! };
}

export function PasswordInput({ value, onChange, autoComplete, placeholder, id }: { value: string; onChange: (v: string) => void; autoComplete: string; placeholder?: string; id?: string }) {
  const [show, setShow] = useState(false);
  const [caps, setCaps] = useState(false);
  return (
    <div>
      <div className="relative">
        <input
          id={id}
          className={cx(inputClass, "pr-10")}
          type={show ? "text" : "password"}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          onKeyUp={(e) => setCaps(e.getModifierState("CapsLock"))}
          autoComplete={autoComplete}
          placeholder={placeholder}
          required
          maxLength={128}
        />
        <button
          type="button"
          onClick={() => setShow((s) => !s)}
          className="absolute inset-y-0 right-0 flex w-9 items-center justify-center text-ink-3 hover:text-ink"
          aria-label={show ? "Hide password" : "Show password"}
          title={show ? "Hide password" : "Show password"}
        >
          {show ? <Icon.EyeOff size={15} /> : <Icon.Eye size={15} />}
        </button>
      </div>
      {caps && <div className="mt-1 text-[11px] text-throttle">Caps Lock is on.</div>}
    </div>
  );
}

function StrengthMeter({ password }: { password: string }) {
  const s = strength(password);
  if (!password) return <span className="text-[11px] text-ink-3">At least 10 characters. A few unrelated words work well.</span>;
  const tone = s.score >= 3 ? "bg-ok" : s.score === 2 ? "bg-accent" : s.score === 1 ? "bg-warm" : "bg-critical";
  return (
    <div className="flex items-center gap-2.5">
      <div className="grid flex-1 grid-cols-3 gap-1">
        {[1, 2, 3].map((i) => (
          <span key={i} className={cx("h-1 rounded-[1px]", s.score >= i ? tone : "bg-surface-3")} />
        ))}
      </div>
      <span className="w-[110px] text-right text-[11px] text-ink-2">{s.label}</span>
    </div>
  );
}

/**
 * Sign in or create an account. The group host comes from a join code, or is the one this
 * computer used before. With a join code, joining its group is part of the same step.
 */
export function AccountForm({ onDone, requireCode, defaultMode = "register" }: { onDone: (r: AccountAuthResponse) => void; requireCode: boolean; defaultMode?: AuthMode }) {
  const { status, inventory, refreshStatus } = useAgent();
  const cp = status?.control_plane;
  const [mode, setMode] = useState<AuthMode>(cp?.last_email ? "login" : defaultMode);
  const [name, setName] = useState("");
  const [email, setEmail] = useState(cp?.last_email ?? "");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [code, setCode] = useState("");
  const [showCode, setShowCode] = useState(requireCode);
  const gpu = inventory?.gpus[0];
  const [shareGpu, setShareGpu] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const host = (cp?.url ?? cp?.account_server)?.replace(/^https?:\/\//, "") ?? null;
  const viaAccountServer = !cp?.url && !!cp?.account_server;
  const register = mode === "register";
  const mismatch = register && confirm.length > 0 && confirm !== password;

  useEffect(() => {
    if (cp?.last_email && !email) setEmail(cp.last_email);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cp?.last_email]);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (register && password !== confirm) {
      setError("The two passwords are different.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const r = await api.auth({
        mode,
        join_code: showCode && code.trim() ? code.trim() : null,
        email: email.trim(),
        password,
        display_name: register ? name.trim() : null,
        share_gpu: !!gpu && shareGpu,
      });
      setPassword("");
      setConfirm("");
      await refreshStatus();
      onDone(r);
    } catch (err) {
      setError(authError(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-4" noValidate={false}>
      <Segmented
        label="Account"
        value={mode}
        onChange={(m) => {
          setMode(m);
          setError(null);
        }}
        options={[
          { value: "login", label: "Sign in" },
          { value: "register", label: "Create account" },
        ]}
      />
      {cp?.session_expired && mode === "login" && <Notice tone="warn">Your session ended. Sign in again to manage this computer and your group.</Notice>}
      {register && (
        <Field label="Your name">
          <input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={80} autoComplete="name" placeholder="How your group sees you" />
        </Field>
      )}
      <Field label="Email">
        <input className={inputClass} type="email" value={email} onChange={(e) => setEmail(e.target.value)} required maxLength={254} autoComplete="username" placeholder="you@example.com" />
      </Field>
      <Field label="Password" hint={register ? undefined : undefined}>
        <PasswordInput value={password} onChange={setPassword} autoComplete={register ? "new-password" : "current-password"} />
      </Field>
      {register && (
        <>
          <StrengthMeter password={password} />
          <Field label="Confirm password" error={mismatch ? "The two passwords are different." : null}>
            <PasswordInput value={confirm} onChange={setConfirm} autoComplete="new-password" />
          </Field>
        </>
      )}

      {showCode ? (
        <Field
          label="Join code"
          hint={
            viaAccountServer
              ? "Optional: joins that group too. Leave empty to use your Ncompute account."
              : host && !requireCode
                ? "Joins that group too. Leave empty to use your current group host."
                : "From the person who runs your group. It tells this computer which host to trust."
          }
        >
          <textarea
            className={cx(inputClass, "h-auto resize-none py-2 font-mono text-[13px] uppercase leading-relaxed tracking-wider")}
            rows={2}
            placeholder="XXXXX-XXXXX-XXXXX-…"
            value={code}
            onChange={(e) => setCode(e.target.value)}
            required={requireCode || !host}
            spellCheck={false}
          />
        </Field>
      ) : (
        <div className="flex items-center justify-between gap-3 rounded-[6px] border border-line bg-surface-2 px-3 py-2.5 text-xs">
          <span className="flex min-w-0 items-center gap-2 text-ink-2">
            <Icon.Lock size={14} />
            <span className="truncate">
              {viaAccountServer ? "Ncompute account" : "Group host"} <span className="font-medium text-ink">{host}</span> · {viaAccountServer ? "secure connection" : "key verified"}
            </span>
          </span>
          <button type="button" className="shrink-0 font-medium text-accent hover:underline" onClick={() => setShowCode(true)}>
            Use a join code
          </button>
        </div>
      )}

      {showCode && gpu && code.trim().length > 0 && (
        <label className="flex cursor-pointer items-start gap-3 rounded-[6px] border border-line bg-surface p-3">
          <input type="checkbox" className="mt-0.5 size-4 accent-[var(--accent)]" checked={shareGpu} onChange={(e) => setShareGpu(e.target.checked)} />
          <span>
            <span className="block text-[13px] font-medium text-ink">Also share my graphics card</span>
            <span className="block text-xs text-ink-2">{gpu.name}. Up to three quarters of its memory; jobs pause above 80 °C.</span>
          </span>
        </label>
      )}

      {error && <Notice tone="error">{error}</Notice>}
      <Button type="submit" variant="primary" size="lg" full disabled={busy || mismatch}>
        {busy ? (
          <>
            <Icon.Spinner size={15} /> {register ? "Creating your account" : "Signing in"}
          </>
        ) : register ? (
          "Create account"
        ) : (
          "Sign in"
        )}
      </Button>
      <p className="text-center text-[11px] leading-relaxed text-ink-3">
        Your password goes only to your group's host, encrypted, and is stored there as a one-way hash. This computer keeps a session key, protected by Windows for your user.
        Your name, email and sign-in times are kept by your group's host and may be shared with the Ncompute developer; your password never is.
      </p>
    </form>
  );
}

/** Full-window frame for the account screens: brand panel + one form. */
export function AuthFrame({ title, subtitle, children, aside }: { title: string; subtitle?: ReactNode; children: ReactNode; aside?: ReactNode }) {
  return (
    <div className="grid h-full grid-cols-1 overflow-hidden md:grid-cols-[minmax(300px,380px)_minmax(0,1fr)]">
      <aside className="hidden flex-col bg-side px-9 py-9 text-side-ink md:flex">
        <div className="flex items-center gap-2.5">
          <svg width="30" height="30" viewBox="0 0 32 32" aria-hidden>
            <rect width="32" height="32" rx="7" fill="var(--accent)" />
            <path d="M9 23V9l14 14V9" stroke="#fff" strokeWidth="3" fill="none" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
          <div className="text-[16px] font-semibold tracking-[-0.01em]">Ncompute</div>
        </div>
        <div className="mt-14 text-[22px] font-semibold leading-snug tracking-[-0.015em]">Spare computing power, shared with people you trust.</div>
        <ul className="mt-8 flex flex-col gap-5 text-[13px]">
          <SidePoint icon={<Icon.Lock size={16} />} title="Private groups">Only computers with a join code from your host can come in, over encrypted, key-pinned connections.</SidePoint>
          <SidePoint icon={<Icon.Box size={16} />} title="Jobs in a locked box">A separate engine runs every job. It never sees your files, apps or home network.</SidePoint>
          <SidePoint icon={<Icon.Pause size={16} />} title="You stay in charge">Limits you set, never on battery, paused when hot, and a stop button that always works.</SidePoint>
        </ul>
        <div className="mt-auto">{aside}</div>
      </aside>
      <main className="min-h-0 overflow-y-auto bg-bg">
        <div className="mx-auto flex min-h-full w-full max-w-[440px] flex-col justify-center px-6 py-10">
          <h1 className="text-[24px] font-semibold leading-tight tracking-[-0.02em] text-ink">{title}</h1>
          {subtitle && <p className="mt-2 text-[13px] leading-relaxed text-ink-2">{subtitle}</p>}
          <div className="mt-7">{children}</div>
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

/** Signed out on a computer that has been in a group before. */
export function SignInScreen({ onDone }: { onDone: (r: AccountAuthResponse) => void }) {
  const { status } = useAgent();
  const expired = status?.control_plane.session_expired;
  return (
    <AuthFrame
      title={expired ? "Sign in again" : "Welcome back"}
      subtitle={
        expired
          ? `Your session ended. ${status?.device_name ?? "This computer"} keeps working for your group; sign in to manage it.`
          : `Sign in to manage ${status?.device_name ?? "this computer"} and your group. Sharing was paused when you signed out.`
      }
    >
      <AccountForm onDone={onDone} requireCode={false} defaultMode="login" />
    </AuthFrame>
  );
}

/**
 * Accounts that an earlier version created automatically for a join code get a real email
 * and password once (the account, its computers and groups stay the same).
 */
export function ClaimScreen({ onDone }: { onDone: () => void }) {
  const { status, refreshStatus } = useAgent();
  const [name, setName] = useState(status?.control_plane.display_name ?? "");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mismatch = confirm.length > 0 && confirm !== password;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (password !== confirm) return setError("The two passwords are different.");
    setBusy(true);
    setError(null);
    try {
      await api.claimAccount({ email: email.trim(), display_name: name.trim(), password });
      await refreshStatus();
      onDone();
    } catch (err) {
      setError(authError(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <AuthFrame
      title="Finish setting up your account"
      subtitle="This computer joined its group with a code, before Ncompute had accounts. Add your email and a password so you can sign in again later. Your group and settings stay as they are."
    >
      <form onSubmit={submit} className="flex flex-col gap-4">
        <Field label="Your name">
          <input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={80} autoComplete="name" />
        </Field>
        <Field label="Email">
          <input className={inputClass} type="email" value={email} onChange={(e) => setEmail(e.target.value)} required maxLength={254} autoComplete="username" placeholder="you@example.com" />
        </Field>
        <Field label="Password">
          <PasswordInput value={password} onChange={setPassword} autoComplete="new-password" />
        </Field>
        <StrengthMeter password={password} />
        <Field label="Confirm password" error={mismatch ? "The two passwords are different." : null}>
          <PasswordInput value={confirm} onChange={setConfirm} autoComplete="new-password" />
        </Field>
        {error && <Notice tone="error">{error}</Notice>}
        <Button type="submit" variant="primary" size="lg" full disabled={busy || mismatch}>
          {busy ? (
            <>
              <Icon.Spinner size={15} /> Saving
            </>
          ) : (
            "Save account"
          )}
        </Button>
      </form>
    </AuthFrame>
  );
}

/** Account settings: who is signed in, change password, sign out. */
export function useAccountName(): { name: string; email: string } {
  const { status } = useAgent();
  return useMemo(() => {
    const cp = status?.control_plane;
    const email = cp?.signed_in_as ?? "";
    return { name: cp?.display_name || email.split("@")[0] || "Account", email };
  }, [status]);
}
