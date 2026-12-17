import { useState } from "react";
import { AnnounceSwitch } from "../components/NearbyGroups";
import { Button, Card, Columns, Dot, Empty, Field, Grid, inputClass, Modal, Notice, Page, Stack, StatusBadge } from "../components/ui";
import { api, AgentError } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import { deviceBattery } from "../lib/sharingState";
import type { RoomView } from "../lib/types";
import { InviteDialog } from "./Home";
import { Icon } from "../components/icons";
import { BackupHostChoice, BackupHostStandby, GroupBackup, GroupHealth } from "./GroupRecovery";

export function Rooms({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 8000, [signedIn], "rooms");
  const [name, setName] = useState("");
  const [code, setCode] = useState("");
  const [msg, setMsg] = useState<{ tone: "info" | "error"; text: string } | null>(null);
  const [invites, setInvites] = useState<Record<string, string>>({});
  const [joinCodeFor, setJoinCodeFor] = useState<RoomView | null>(null);
  const [removing, setRemoving] = useState<{ room: RoomView; device: RoomView["devices"][number] } | null>(null);
  const [removingMember, setRemovingMember] = useState<{ room: RoomView; member: RoomView["members"][number] } | null>(null);

  const run = async (f: () => Promise<unknown>, ok: string) => {
    setMsg(null);
    try {
      await f();
      setMsg({ tone: "info", text: ok });
      await rooms.refresh();
    } catch (e) {
      setMsg({ tone: "error", text: e instanceof AgentError ? e.message : String(e) });
    }
  };

  if (!signedIn) {
    return (
      <Page title="Groups & invites">
        <Empty title="Sign in to use groups" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("account")}>Account</button>}>
          A compute room is a private cluster: its members can submit work to the computers that owners chose to share into it.
        </Empty>
      </Page>
    );
  }

  return (
    <Page title="Groups & invites" subtitle="Private groups of computers. Members submit work; owners decide which of their computers each group may use.">
      {msg && <Notice tone={msg.tone === "error" ? "error" : "info"}>{msg.text}</Notice>}
      <Columns>
        <Stack>
          {rooms.error && <Notice tone="error">{rooms.error.message}</Notice>}
          {rooms.data?.length === 0 && <Empty title="You are not in any group yet">Create one below, or join one with a code from its host.</Empty>}
          {rooms.data?.map((r) => {
            const mine = r.devices.some((d) => d.id === status?.device_id);
            return (
              <Card
                key={r.id}
                title={<span>{r.name} <span className="ml-1 text-xs font-normal text-ink-3">{r.my_role}</span></span>}
                aside={
                  <>
                    {(r.my_role === "owner" || r.my_role === "admin") && (
                      <>
                        <Button variant="primary" onClick={() => setJoinCodeFor(r)}>
                          <Icon.Link size={15} /> Invite a device
                        </Button>
                        <Button onClick={() => api.invite(r.id).then((i) => setInvites((m) => ({ ...m, [r.id]: i.code })))}>Invite an account</Button>
                      </>
                    )}
                    {!mine && r.my_role !== "viewer" && (
                      <Button variant="primary" onClick={() => run(() => api.shareThisDevice(r.id), `This computer is now shared into “${r.name}” (within your sharing limits)`)}>
                        Share this computer
                      </Button>
                    )}
                  </>
                }
              >
                {invites[r.id] && (
                  <div className="mb-3">
                    <Notice>
                      Invite code <span className="select-all font-mono font-semibold">{invites[r.id]}</span>, valid 7 days, up to 10 uses.
                    </Notice>
                  </div>
                )}
                <div className="grid grid-cols-1 gap-6 @min-[520px]:grid-cols-2 @min-[820px]:grid-cols-1 @min-[1200px]:grid-cols-2">
                  <div>
                    <div className="mb-2 text-xs font-medium text-ink-2">Members ({r.members.length})</div>
                    <ul className="flex flex-col gap-1">
                      {r.members.map((m) => {
                        const manager = r.my_role === "owner" || r.my_role === "admin";
                        const self = m.email === status?.control_plane.signed_in_as;
                        return (
                          <li key={m.account_id} className="group flex items-center justify-between gap-2 text-[13px]">
                            <span className="min-w-0 truncate text-ink">
                              {m.display_name} <span className="text-ink-3">{m.email.endsWith(".invalid") ? "joined with a code" : m.email}</span>
                            </span>
                            <span className="flex shrink-0 items-center gap-2">
                              <span className="text-xs text-ink-2">{m.role}</span>
                              {manager && !self && m.role !== "owner" && (
                                <button
                                  onClick={() => setRemovingMember({ room: r, member: m })}
                                  className="rounded-[4px] p-1 text-ink-3 opacity-60 hover:bg-critical-soft hover:text-critical hover:opacity-100 group-hover:opacity-100"
                                  title={`Remove ${m.display_name} from ${r.name}`}
                                  aria-label={`Remove ${m.display_name} from ${r.name}`}
                                >
                                  <Icon.Trash size={14} />
                                </button>
                              )}
                            </span>
                          </li>
                        );
                      })}
                    </ul>
                  </div>
                  <div>
                    <div className="mb-2 text-xs font-medium text-ink-2">Shared computers ({r.devices.length})</div>
                    {r.devices.length === 0 ? (
                      <p className="text-xs text-ink-3">No computers shared into this group yet.</p>
                    ) : (
                      <ul className="flex flex-col gap-1.5">
                        {r.devices.map((d) => {
                          const canRemove = r.my_role === "owner" || r.my_role === "admin" || d.owner_email === status?.control_plane.signed_in_as;
                          return (
                            <li key={d.id} className="group flex items-center justify-between gap-2 text-[13px]">
                              <span className="flex min-w-0 items-center gap-2">
                                <Dot tone={d.online ? "ok" : "na"} />
                                <span className="text-ink">{d.name}</span>
                                <span className="truncate text-xs text-ink-3">{d.owner_email.endsWith(".invalid") ? "joined with a code" : d.owner_email}</span>
                              </span>
                              <span className="flex shrink-0 items-center gap-2">
                                {d.online ? <StatusBadge state={d.health} battery={deviceBattery(d)} /> : <span className="text-xs text-ink-3">offline</span>}
                                {canRemove && d.id !== status?.device_id && (
                                  <button
                                    onClick={() => setRemoving({ room: r, device: d })}
                                    className="rounded-[4px] p-1 text-ink-3 opacity-60 hover:bg-critical-soft hover:text-critical hover:opacity-100 group-hover:opacity-100"
                                    title={`Remove ${d.name} from ${r.name}`}
                                    aria-label={`Remove ${d.name} from ${r.name}`}
                                  >
                                    <Icon.Trash size={14} />
                                  </button>
                                )}
                              </span>
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </div>
                </div>
              </Card>
            );
          })}
        </Stack>
        <Stack>
          <GroupHealth rooms={rooms.data ?? []} onEngine={() => go("engine")} />
          {status?.control_plane.local_host ? <BackupHostChoice rooms={rooms.data ?? []} /> : <BackupHostStandby />}
        </Stack>
      </Columns>
      {status?.control_plane.local_host && (
        <Grid cols={2}>
          <GroupBackup />
          <Card title="On this network"><AnnounceSwitch /></Card>
        </Grid>
      )}
      <Grid cols={2}>
        <Card title="Create a group">
          <form className="flex items-end gap-2" onSubmit={(e) => { e.preventDefault(); run(() => api.createRoom(name), `Group “${name}” created`).then(() => setName("")); }}>
            <div className="flex-1"><Field label="Name"><input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={80} /></Field></div>
            <Button type="submit" variant="primary">Create</Button>
          </form>
        </Card>
        <Card title="Join with an invite code">
          <form className="flex items-end gap-2" onSubmit={(e) => { e.preventDefault(); run(() => api.joinRoom(code), "You joined the group").then(() => setCode("")); }}>
            <div className="flex-1"><Field label="Invite code"><input className={`${inputClass} font-mono uppercase`} placeholder="ABCD-EFGH-JKLM" value={code} onChange={(e) => setCode(e.target.value)} required /></Field></div>
            <Button type="submit">Join</Button>
          </form>
        </Card>
      </Grid>
      {joinCodeFor && <InviteDialog room={joinCodeFor} onClose={() => setJoinCodeFor(null)} />}
      {removingMember && (
        <Modal
          title={`Remove ${removingMember.member.display_name} from ${removingMember.room.name}?`}
          onClose={() => setRemovingMember(null)}
          footer={
            <>
              <Button onClick={() => setRemovingMember(null)}>Cancel</Button>
              <Button
                variant="danger"
                onClick={() => {
                  const x = removingMember;
                  setRemovingMember(null);
                  run(() => api.removeMember(x.room.id, x.member.account_id), `${x.member.display_name} was removed from ${x.room.name}`);
                }}
              >
                Remove member
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            They can no longer see the group or submit work, and their computers leave the group with them. Jobs running on those computers continue
            elsewhere from their last checkpoint. They can come back only with a new invite.
          </p>
        </Modal>
      )}
      {removing && (
        <Modal
          title={`Remove ${removing.device.name} from ${removing.room.name}?`}
          onClose={() => setRemoving(null)}
          footer={
            <>
              <Button onClick={() => setRemoving(null)}>Cancel</Button>
              <Button
                variant="danger"
                onClick={() => {
                  const x = removing;
                  setRemoving(null);
                  run(() => api.removeFromRoom(x.room.id, x.device.id), `${x.device.name} was removed from ${x.room.name}`);
                }}
              >
                Remove computer
              </Button>
            </>
          }
        >
          <p className="text-[13px] leading-relaxed text-ink-2">
            The group stops placing work on this computer; jobs running there continue on other computers from their last checkpoint. Its owner can join
            again only with a new join code.
          </p>
        </Modal>
      )}
    </Page>
  );
}
