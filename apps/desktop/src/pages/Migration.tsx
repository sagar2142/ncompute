import { useState } from "react";
import { Button, Card, Empty, Notice, Page, inputClass } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { ago, bytes } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { JobView, MigrationView, RoomView } from "../lib/types";

const STEPS = [
  "REQUESTED", "AUTHORIZED", "DEST_VALIDATED", "DEST_RESERVED", "CHECKPOINTING", "TRANSFERRING",
  "VERIFYING", "RESTORING", "DEST_READY", "OWNERSHIP_TRANSFERRED", "RESUMED", "SOURCE_STOPPED", "COMPLETED",
];

const ms = (v: number | undefined) => (v == null ? "—" : v >= 1000 ? `${(v / 1000).toFixed(1)} s` : `${v} ms`);

export function Migration({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 15000, [signedIn]);
  const room = rooms.data?.[0];
  const jobs = usePoll(() => (room ? api.jobs(room.id) : Promise.resolve([] as JobView[])), 3000, [room?.id]);
  const migrations = usePoll(() => (room ? api.migrations(room.id) : Promise.resolve([] as MigrationView[])), 2000, [room?.id]);

  if (!signedIn || !room) {
    return (
      <Page title="Migration">
        <Empty title="Sign in and join a compute room first" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("security")}>Go to sign-in</button>} />
      </Page>
    );
  }
  const movable = (jobs.data ?? []).filter((j) => j.state === "RUNNING" && j.spec.checkpoint.adapter !== "none");

  return (
    <Page
      title="Migration"
      subtitle="Move a running, checkpoint-capable workload to another computer. It continues from its checkpoint: no restart from zero, and the source is fenced before the destination resumes."
    >
      <Card title="Running jobs that can migrate">
        {movable.length === 0 ? (
          <p className="text-xs text-ink-2">
            No running checkpoint-capable jobs. A job can migrate when it declares a checkpoint adapter (PyTorch or app-protocol) and
            calls <span className="font-mono">Checkpointer.should_checkpoint()</span> at safe points.
          </p>
        ) : (
          <ul className="flex flex-col divide-y divide-line">
            {movable.map((j) => (
              <MoveRow key={j.id} job={j} room={room} onDone={() => { jobs.refresh(); migrations.refresh(); }} />
            ))}
          </ul>
        )}
      </Card>

      {migrations.data?.length === 0 && <Empty title="No migrations yet" />}
      {migrations.data?.map((m) => <MigrationCard key={m.id} m={m} />)}
    </Page>
  );
}

function MoveRow({ job, room, onDone }: { job: JobView; room: RoomView; onDone: () => void }) {
  const [dest, setDest] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const targets = room.devices.filter((d) => d.id !== job.lease_holder && d.online);
  return (
    <li className="flex flex-wrap items-center justify-between gap-3 py-2">
      <div>
        <div className="text-[13px] text-ink">{job.name}</div>
        <div className="text-xs text-ink-2">
          on {job.lease_holder_name} · epoch {job.epoch} · {job.progress ? `${(job.progress.fraction * 100).toFixed(0)}%` : "starting"} · {job.spec.checkpoint.adapter}
        </div>
      </div>
      <div className="flex items-center gap-2">
        <select className={inputClass} value={dest} onChange={(e) => setDest(e.target.value)}>
          <option value="">Best compatible computer</option>
          {targets.map((d) => (
            <option key={d.id} value={d.id}>{d.name}</option>
          ))}
        </select>
        <Button
          variant="primary"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            setErr(null);
            try {
              await api.migrate(job.id, dest || null);
              onDone();
            } catch (e) {
              setErr(e instanceof AgentError ? e.message : String(e));
            } finally {
              setBusy(false);
            }
          }}
        >
          Migrate
        </Button>
      </div>
      {err && <div className="w-full"><Notice tone="error">{err}</Notice></div>}
    </li>
  );
}

function MigrationCard({ m }: { m: MigrationView }) {
  const reached = new Set(m.events.map((e) => e.to_state));
  const failed = m.state === "FAILED" || m.state === "ROLLED_BACK";
  const ck = m.metrics.checkpoint;
  const rs = m.metrics.restore;
  return (
    <Card
      title={<span>{m.job_name}: {m.source_name} → {m.dest_name}</span>}
      aside={<span className="num">{m.state.replace(/_/g, " ").toLowerCase()} · {ago(m.created_at)}</span>}
    >
      <div className="flex flex-col gap-4">
        <ol className="grid grid-cols-2 gap-x-4 gap-y-1 text-xs sm:grid-cols-4 lg:grid-cols-7">
          {STEPS.map((s, i) => (
            <li key={s} className="flex items-center gap-1.5">
              <span className={`inline-flex size-4 items-center justify-center rounded-full text-[9px] font-semibold ${reached.has(s) ? "bg-accent text-accent-fg" : "bg-surface-3 text-ink-3"}`}>{i + 1}</span>
              <span className={reached.has(s) ? "text-ink" : "text-ink-3"}>{s.replace(/_/g, " ").toLowerCase()}</span>
            </li>
          ))}
        </ol>
        {failed && <Notice tone="warn">{m.error ?? "migration failed"}. {m.state === "ROLLED_BACK" ? "The source resumed from where it paused; no progress was lost." : ""}</Notice>}
        <div className="grid grid-cols-2 gap-4 text-[13px] sm:grid-cols-4">
          <Metric label="Checkpoint" value={ck ? `${bytes(ck.size_bytes)} · ${ms(ck.create_ms)}` : "—"} sub={ck ? `seq ${ck.seq} · ${bytes(ck.new_bytes)} new after dedup` : undefined} />
          <Metric label="Transfer" value={rs?.transfer ? `${bytes(rs.transfer.bytes_on_wire)} · ${ms(rs.transfer.ms)}` : "—"} sub={rs?.transfer ? `${rs.transfer.chunks_fetched} chunks fetched · ${rs.transfer.chunks_already_present} already present` : undefined} />
          <Metric label="Restore" value={ms(rs?.restore_ms)} sub="launch → verified state" />
          <Metric label="Interruption" value={ms(m.metrics.interruption_upper_bound_ms)} sub="upper bound: pause → resume" />
        </div>
        <div className="text-xs text-ink-2">
          Ownership: epoch {m.from_epoch} on {m.source_name}{m.to_epoch ? ` → epoch ${m.to_epoch} on ${m.dest_name}` : ""}
        </div>
      </div>
    </Card>
  );
}

function Metric({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div>
      <div className="text-xs text-ink-2">{label}</div>
      <div className="num text-[15px] font-semibold text-ink">{value}</div>
      {sub && <div className="text-[11px] text-ink-3">{sub}</div>}
    </div>
  );
}
