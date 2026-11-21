import { useState, type FormEvent } from "react";
import { Button, Card, Empty, Field, Grid, inputClass, KV, Notice, Page } from "../components/ui";
import { api, AgentError } from "../lib/api";
import { ago, fingerprint } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";

export function Security() {
  const { status, refreshStatus } = useAgent();
  const audit = usePoll(() => api.audit(), 10000);
  const signedIn = !!status?.control_plane.signed_in_as;

  return (
    <Page title="Security" subtitle="Device identity, account, permissions and the audit trail.">
      <Grid cols={2}>
        <Card title="Device identity">
          {status ? (
            <KV
              rows={[
                ["Device name", status.device_name],
                ["Device ID", status.device_id ?? "not registered"],
                ["Key fingerprint", <span className="font-mono text-xs" title={status.fingerprint}>{fingerprint(status.fingerprint)}…</span>],
                ["Agent", `v${status.agent_version} · protocol ${status.protocol_version}`],
                ["Fault injection", status.fault_injection_enabled ? "ENABLED (test mode)" : "disabled"],
              ]}
            />
          ) : (
            <Empty title="Agent not reachable" />
          )}
          <p className="mt-3 text-[11px] text-ink-3">
            The ECDSA P-256 key never leaves this computer. Other devices verify this fingerprint on every encrypted connection.
          </p>
        </Card>
        <Card title="Control plane account">
          {signedIn ? (
            <div className="flex flex-col gap-3">
              <KV
                rows={[
                  ["Signed in as", status!.control_plane.signed_in_as],
                  ["Control plane", status!.control_plane.url],
                  ["Connection", status!.control_plane.connected ? `connected · last heartbeat ${ago(status!.control_plane.last_heartbeat_at)}` : "disconnected"],
                ]}
              />
              {status!.control_plane.last_error && <Notice tone="warn">{status!.control_plane.last_error}</Notice>}
              <div>
                <Button
                  onClick={async () => {
                    await api.signOut();
                    await refreshStatus();
                  }}
                >
                  Sign out
                </Button>
              </div>
            </div>
          ) : (
            <SignInForm onDone={refreshStatus} />
          )}
        </Card>
      </Grid>

      <Card title="Local audit log" aside={<span>{audit.data?.length ?? 0} entries</span>} pad={false}>
        {audit.error ? (
          <div className="p-4"><Notice tone="error">{audit.error.message}</Notice></div>
        ) : !audit.data?.length ? (
          <div className="p-4"><Empty title="No security events recorded yet" /></div>
        ) : (
          <table className="w-full text-[13px]">
            <thead className="bg-surface-2 text-left text-xs text-ink-2">
              <tr>
                <th className="px-4 py-2 font-medium">Time</th>
                <th className="px-4 py-2 font-medium">Action</th>
                <th className="px-4 py-2 font-medium">Detail</th>
              </tr>
            </thead>
            <tbody>
              {audit.data.map((a) => (
                <tr key={a.seq} className="border-t border-line align-top">
                  <td className="num whitespace-nowrap px-4 py-1.5 text-ink-2">{new Date(a.at).toLocaleString()}</td>
                  <td className="px-4 py-1.5 font-mono text-xs text-ink">{a.action}</td>
                  <td className="max-w-[560px] truncate px-4 py-1.5 font-mono text-xs text-ink-2" title={JSON.stringify(a.detail)}>
                    {JSON.stringify(a.detail)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </Page>
  );
}

function SignInForm({ onDone }: { onDone: () => Promise<void> }) {
  const [url, setUrl] = useState("http://127.0.0.1:47700");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [name, setName] = useState("");
  const [create, setCreate] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr(null);
    try {
      await api.signIn({ control_plane_url: url, email, password, create_account: create, display_name: name || undefined });
      await onDone();
    } catch (e2) {
      setErr(e2 instanceof AgentError ? e2.message : String(e2));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <Field label="Control plane URL" hint="https:// required except for localhost development.">
        <input className={inputClass} value={url} onChange={(e) => setUrl(e.target.value)} required />
      </Field>
      <Field label="Email">
        <input className={inputClass} type="email" value={email} onChange={(e) => setEmail(e.target.value)} required autoComplete="username" />
      </Field>
      <Field label="Password" hint={create ? "At least 10 characters." : undefined}>
        <input className={inputClass} type="password" value={password} onChange={(e) => setPassword(e.target.value)} required autoComplete={create ? "new-password" : "current-password"} />
      </Field>
      {create && (
        <Field label="Display name">
          <input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} />
        </Field>
      )}
      {err && <Notice tone="error">{err}</Notice>}
      <div className="flex items-center gap-3">
        <Button type="submit" variant="primary" disabled={busy}>
          {busy ? "Working…" : create ? "Create account & register" : "Sign in & register"}
        </Button>
        <button type="button" className="text-xs text-ink-2 hover:text-ink hover:underline" onClick={() => setCreate((c) => !c)}>
          {create ? "I already have an account" : "Create an account"}
        </button>
      </div>
    </form>
  );
}
