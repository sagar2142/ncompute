import { useState, type FormEvent } from "react";
import { Icon } from "../components/icons";
import { Avatar, Button, Card, Columns, Field, KV, Modal, Notice, Page, Stack } from "../components/ui";
import { api } from "../lib/api";
import { ago } from "../lib/format";
import { useAgent } from "../lib/store";
import { authError, PasswordInput, useAccountName } from "./Auth";

/** The signed-in account: profile, password, sign out. */
export function Account() {
  const { status, refreshStatus } = useAgent();
  const { name, email } = useAccountName();
  const cp = status?.control_plane;
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);

  return (
    <Page title="Account" subtitle="Your sign-in for this group, and how this computer is connected to it.">
      <Columns>
        <Stack>
          <Card title="Profile">
            <div className="flex items-center gap-4">
              <Avatar name={name} size={48} />
              <div className="min-w-0">
                <div className="truncate text-[15px] font-semibold text-ink">{name}</div>
                <div className="truncate text-[13px] text-ink-2">{email}</div>
              </div>
            </div>
          </Card>
          <ChangePassword />
        </Stack>
        <Stack>
          <Card title="Connection">
            <KV
              rows={[
                ["Group host", cp?.url?.replace(/^https?:\/\//, "") ?? "—"],
                ["Host key", cp?.url?.startsWith("https://") ? "pinned by your join code" : "—"],
                ["This computer", status?.device_name ?? "—"],
                ["Status", cp?.connected ? `connected · ${ago(cp.last_heartbeat_at)}` : "reconnecting"],
              ]}
            />
            {cp?.last_error && (
              <div className="mt-4">
                <Notice tone="warn">{cp.last_error}</Notice>
              </div>
            )}
          </Card>
          <Card title="Sign out">
            <p className="text-[13px] leading-relaxed text-ink-2">
              Signing out pauses sharing on this computer; jobs running here continue on other computers. This computer stays registered, so you can sign in again
              any time.
            </p>
            <div className="mt-4">
              <Button variant="danger" onClick={() => setConfirm(true)}>
                <Icon.SignOut size={15} /> Sign out
              </Button>
            </div>
          </Card>
        </Stack>
      </Columns>
      {confirm && (
        <Modal
          title="Sign out of Ncompute?"
          onClose={() => setConfirm(false)}
          footer={
            <>
              <Button onClick={() => setConfirm(false)}>Cancel</Button>
              <Button
                variant="danger"
                disabled={busy}
                onClick={async () => {
                  setBusy(true);
                  try {
                    await api.signOut();
                  } finally {
                    setBusy(false);
                    setConfirm(false);
                    await refreshStatus();
                  }
                }}
              >
                {busy ? "Signing out…" : "Sign out"}
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">Sharing pauses and your session ends on this computer and on the group host.</p>
        </Modal>
      )}
    </Page>
  );
}

function ChangePassword() {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ tone: "ok" | "error"; text: string } | null>(null);
  const mismatch = again.length > 0 && again !== next;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (next !== again) return;
    setBusy(true);
    setMsg(null);
    try {
      await api.changePassword(current, next);
      setCurrent("");
      setNext("");
      setAgain("");
      setMsg({ tone: "ok", text: "Password changed. Other sessions of your account were signed out." });
    } catch (err) {
      setMsg({ tone: "error", text: authError(err) });
    } finally {
      setBusy(false);
    }
  };
  return (
    <Card title="Password">
      <form onSubmit={submit} className="flex flex-col gap-4">
        <Field label="Current password">
          <PasswordInput value={current} onChange={setCurrent} autoComplete="current-password" />
        </Field>
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field label="New password" hint="At least 10 characters.">
            <PasswordInput value={next} onChange={setNext} autoComplete="new-password" />
          </Field>
          <Field label="Confirm new password" error={mismatch ? "The two passwords are different." : null}>
            <PasswordInput value={again} onChange={setAgain} autoComplete="new-password" />
          </Field>
        </div>
        {msg && <Notice tone={msg.tone}>{msg.text}</Notice>}
        <div>
          <Button type="submit" variant="primary" disabled={busy || mismatch || !current || !next}>
            <Icon.Key size={15} /> {busy ? "Changing…" : "Change password"}
          </Button>
        </div>
      </form>
    </Card>
  );
}
