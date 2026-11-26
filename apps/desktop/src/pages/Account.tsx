import { useState } from "react";
import { Icon } from "../components/icons";
import { Avatar, Button, Card, Columns, KV, Modal, Notice, Page, Stack } from "../components/ui";
import { api } from "../lib/api";
import { ago } from "../lib/format";
import { useAgent } from "../lib/store";
import { useAccountName } from "./Auth";

/** The signed-in account: profile, password, sign out. */
export function Account() {
  const { status, refreshStatus } = useAgent();
  const { name, email, deviceAccount } = useAccountName();
  const cp = status?.control_plane;
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);

  return (
    <Page title="Account" subtitle="Who you are in your group, and how this computer is connected to it.">
      <Columns>
        <Stack>
          <Card title="Profile">
            <div className="flex items-center gap-4">
              <Avatar name={name} size={48} />
              <div className="min-w-0">
                <div className="truncate text-[15px] font-semibold text-ink">{name}</div>
                <div className="truncate text-[13px] text-ink-2">{cp?.local_host ? "Group host" : deviceAccount ? "Joined with a join code" : email}</div>
              </div>
            </div>
          </Card>
        </Stack>
        <Stack>
          <Card title="Connection">
            <KV
              rows={[
                ["Group host", cp?.local_host ? "This computer" : cp?.url?.replace(/^https?:\/\//, "") ?? "—"],
                ["Host key", cp?.local_host ? "pinned to this computer" : cp?.url?.startsWith("https://") ? "pinned by your join code" : "—"],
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
          <Card title="Disconnect">
            <p className="text-[13px] leading-relaxed text-ink-2">
              {cp?.local_host
                ? "Disconnecting pauses resource sharing on this computer. You can reconnect from the next screen to manage your group."
                : "Disconnecting pauses sharing on this computer. Paste the join code again to reconnect."}
            </p>
            <div className="mt-4">
              <Button variant="danger" onClick={() => setConfirm(true)}>
                <Icon.SignOut size={15} /> Disconnect
              </Button>
            </div>
          </Card>
        </Stack>
      </Columns>
      {confirm && (
        <Modal
          title="Disconnect this computer?"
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
                {busy ? "Disconnecting…" : "Disconnect"}
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            {cp?.local_host ? "Sharing pauses until you reconnect and turn it on again." : "Sharing pauses and this computer leaves the group view until you paste the join code again."}
          </p>
        </Modal>
      )}
    </Page>
  );
}
