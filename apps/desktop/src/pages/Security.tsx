import { useState } from "react";
import { Button, Card, Empty, Grid, KV, Notice, Page } from "../components/ui";
import { api, AgentError } from "../lib/api";
import { ago, auditDetail, fingerprint } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { PeerTrust } from "../lib/types";

/** Where the device key is kept, in plain words. */
export function keyProtection(storage: string | undefined): string {
  switch (storage) {
    case "tpm":
      return "Security chip (TPM): cannot be copied off this computer";
    case "dpapi":
      return "Encrypted for your Windows account";
    case "file":
      return "File readable only by you";
    default:
      return "Unknown (older Ncompute)";
  }
}

const STATUS: Record<PeerTrust["status"], string> = {
  verified: "Verified",
  first_use: "Pinned on first use (not compared)",
  key_changed: "KEY CHANGED: not connected",
  pending: "Waiting for verification (strict mode)",
};

function PeerKeys() {
  const trust = usePoll(() => api.peerTrust(), 5000, [], "trust");
  const [msg, setMsg] = useState<string | null>(null);
  const t = trust.data;
  return (
    <Card title="Peer keys" aside={<span>{t?.peers.length ?? 0} devices</span>}>
      {t ? (
        <div className="flex flex-col gap-3">
          <div>
            <div className="text-xs text-ink-2">This device's safety code</div>
            <div className="font-mono text-sm tracking-wide text-ink">{t.self_code}</div>
          </div>
          <p className="text-[11px] text-ink-3">
            To verify a peer, compare its code below with the code shown on that device (in person or by phone), then mark it verified.
            A peer whose key changes is never connected until you verify the new code.
            {t.strict ? " Strict mode is on: only verified peers are connected." : ""}
          </p>
          {msg && <Notice tone="info">{msg}</Notice>}
          {t.peers.length === 0 ? (
            <Empty title="No peers yet" />
          ) : (
            <ul className="divide-y divide-line border-t border-line text-xs">
              {t.peers.map((p) => {
                const code = p.offered_code ?? p.pinned_code;
                const fp = p.offered_fingerprint ?? p.pinned_fingerprint;
                return (
                  <li key={p.device_id} className="flex min-h-12 flex-wrap items-center gap-x-5 gap-y-1 py-2">
                    <div className="min-w-[200px] flex-1">
                      <div className="text-[13px] font-medium text-ink">{p.name ?? p.device_id}</div>
                      <div className={p.status === "key_changed" ? "font-medium text-critical" : "text-ink-2"}>{STATUS[p.status]}</div>
                    </div>
                    <div className="min-w-0 flex-1 basis-[300px] font-mono text-[11px] text-ink">
                      {code}
                      {p.status === "key_changed" && p.pinned_code && <div className="text-ink-3">was {p.pinned_code}</div>}
                    </div>
                    {p.status !== "verified" && fp && (
                      <Button
                        onClick={async () => {
                          if (!window.confirm(`Does ${p.name ?? "the other device"} show exactly this safety code?\n\n${code}`)) return;
                          try {
                            await api.verifyPeer(p.device_id, fp);
                            setMsg(`${p.name ?? "Peer"} verified.`);
                            trust.refresh();
                          } catch (e) {
                            setMsg(e instanceof AgentError ? e.message : String(e));
                          }
                        }}
                      >
                        Mark verified
                      </Button>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      ) : (
        <Empty title="Agent not reachable" />
      )}
    </Card>
  );
}

export function Security() {
  const { status } = useAgent();
  const audit = usePoll(() => api.audit(), 10000, [], "audit");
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
                ["Key protection", keyProtection(status.key_storage)],
                ["Agent", `v${status.agent_version} · protocol ${status.protocol_version}`],
                ["Fault injection", status.fault_injection_enabled ? "ENABLED (test mode)" : "disabled"],
              ]}
            />
          ) : (
            <Empty title="Agent not reachable" />
          )}
          <p className="mt-3 text-[11px] text-ink-3">
            The ECDSA P-256 key never leaves this computer{status?.key_storage === "tpm" ? ", and is held by its security chip (TPM), which does not hand it out" : ""}. Other devices verify this fingerprint on every encrypted connection.
          </p>
        </Card>
        <Card title="Account and group host">
          {signedIn ? (
            <div className="flex flex-col gap-3">
              <KV
                rows={[
                  ["Signed in as", status!.control_plane.signed_in_as],
                  ["Group host", status!.control_plane.local_host ? "This computer" : status!.control_plane.url?.replace(/^https?:\/\//, "")],
                  ["Host key", status!.control_plane.local_host ? "pinned to this computer" : status!.control_plane.url?.startsWith("https://") ? "pinned (from your join code)" : "not pinned"],
                  ["Connection", status!.control_plane.connected ? `connected · last heartbeat ${ago(status!.control_plane.last_heartbeat_at)}` : "disconnected"],
                ]}
              />
              {status!.control_plane.last_error && <Notice tone="warn">{status!.control_plane.last_error}</Notice>}
              {status!.control_plane.device_account && <p className="text-[11px] text-ink-3">This computer’s account uses a random password. Windows encrypts the password and session key for your user.</p>}
            </div>
          ) : (
            <Empty title="Not signed in" />
          )}
        </Card>
      </Grid>

      <PeerKeys />

      <Card title="Local audit log" aside={<span>{audit.data?.length ?? 0} entries</span>} pad={false}>
        {audit.error ? (
          <div className="p-4"><Notice tone="error">{audit.error.message}</Notice></div>
        ) : !audit.data?.length ? (
          <div className="p-4"><Empty title="No security events recorded yet" /></div>
        ) : (
          <ul className="max-h-[560px] divide-y divide-line overflow-y-auto text-xs">
            {audit.data.map((a) => (
              <li key={a.seq} className="grid gap-x-5 gap-y-0.5 px-5 py-2 @min-[640px]:grid-cols-[150px_minmax(160px,220px)_minmax(0,1fr)]" title={JSON.stringify(a.detail)}>
                <span className="num text-ink-3">{new Date(a.at).toLocaleString()}</span>
                <span className="font-mono text-ink [overflow-wrap:anywhere]">{a.action}</span>
                <span className="text-ink-2 [overflow-wrap:anywhere]">{auditDetail(a.detail)}</span>
              </li>
            ))}
          </ul>
        )}
      </Card>
    </Page>
  );
}
