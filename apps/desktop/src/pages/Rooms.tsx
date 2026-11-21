import { useState } from "react";
import { Button, Card, Dot, Empty, Field, Grid, inputClass, Notice, Page, StatusBadge } from "../components/ui";
import { api, AgentError } from "../lib/api";
import { useAgent, usePoll } from "../lib/store";
import type { RoomView } from "../lib/types";

export function Rooms({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 8000, [signedIn]);
  const [name, setName] = useState("");
  const [code, setCode] = useState("");
  const [msg, setMsg] = useState<{ tone: "info" | "error"; text: string } | null>(null);
  const [invites, setInvites] = useState<Record<string, string>>({});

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
      <Page title="Compute rooms">
        <Empty title="Sign in to use compute rooms" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("security")}>Go to sign-in</button>}>
          A compute room is a private cluster: its members can submit work to the computers that owners chose to share into it.
        </Empty>
      </Page>
    );
  }

  return (
    <Page title="Compute rooms" subtitle="Private clusters. Members submit work; owners decide which of their computers each room may use.">
      {msg && <Notice tone={msg.tone === "error" ? "error" : "info"}>{msg.text}</Notice>}
      <Grid cols={2}>
        <Card title="Create a room">
          <form className="flex items-end gap-2" onSubmit={(e) => { e.preventDefault(); run(() => api.createRoom(name), `Room “${name}” created`).then(() => setName("")); }}>
            <div className="flex-1"><Field label="Name"><input className={inputClass} value={name} onChange={(e) => setName(e.target.value)} required maxLength={80} /></Field></div>
            <Button type="submit" variant="primary">Create</Button>
          </form>
        </Card>
        <Card title="Join with an invite code">
          <form className="flex items-end gap-2" onSubmit={(e) => { e.preventDefault(); run(() => api.joinRoom(code), "Joined room").then(() => setCode("")); }}>
            <div className="flex-1"><Field label="Invite code"><input className={`${inputClass} font-mono uppercase`} placeholder="ABCD-EFGH-JKLM" value={code} onChange={(e) => setCode(e.target.value)} required /></Field></div>
            <Button type="submit">Join</Button>
          </form>
        </Card>
      </Grid>

      {rooms.error && <Notice tone="error">{rooms.error.message}</Notice>}
      {rooms.data?.length === 0 && <Empty title="You are not in any rooms yet" />}
      {rooms.data?.map((r) => {
        const mine = r.devices.some((d) => d.id === status?.device_id);
        return (
          <Card
            key={r.id}
            title={<span>{r.name} <span className="ml-1 text-xs font-normal text-ink-3">{r.my_role}</span></span>}
            aside={
              <>
                {(r.my_role === "owner" || r.my_role === "admin") && (
                  <Button onClick={() => api.invite(r.id).then((i) => setInvites((m) => ({ ...m, [r.id]: i.code })))}>Create invite</Button>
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
            <div className="grid grid-cols-1 gap-6 md:grid-cols-[1fr_1.4fr]">
              <div>
                <div className="mb-2 text-xs font-medium text-ink-2">Members ({r.members.length})</div>
                <ul className="flex flex-col gap-1">
                  {r.members.map((m) => (
                    <li key={m.account_id} className="flex justify-between text-[13px]">
                      <span className="truncate text-ink">{m.display_name} <span className="text-ink-3">{m.email}</span></span>
                      <span className="text-xs text-ink-2">{m.role}</span>
                    </li>
                  ))}
                </ul>
              </div>
              <div>
                <div className="mb-2 text-xs font-medium text-ink-2">Shared computers ({r.devices.length})</div>
                {r.devices.length === 0 ? (
                  <p className="text-xs text-ink-3">No computers shared into this room yet.</p>
                ) : (
                  <ul className="flex flex-col gap-1.5">
                    {r.devices.map((d) => (
                      <li key={d.id} className="flex items-center justify-between gap-2 text-[13px]">
                        <span className="flex items-center gap-2 truncate">
                          <Dot tone={d.online ? "ok" : "na"} />
                          <span className="text-ink">{d.name}</span>
                          <span className="text-xs text-ink-3">{d.owner_email}</span>
                        </span>
                        {d.online ? <StatusBadge state={d.health} /> : <span className="text-xs text-ink-3">offline</span>}
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          </Card>
        );
      })}
    </Page>
  );
}
