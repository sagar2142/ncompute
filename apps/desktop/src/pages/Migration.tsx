import { useState } from "react";
import { Button, Card, Empty, Notice, Page, inputClass } from "../components/ui";
import { AgentError, api } from "../lib/api";
import { ago, bytes } from "../lib/format";
import { useAgent, usePoll } from "../lib/store";
import type { JobView, MigrationView, RebalanceDecisionView, RebalanceDetail, RoomView } from "../lib/types";

const STEPS = [
  "REQUESTED", "AUTHORIZED", "DEST_VALIDATED", "DEST_RESERVED", "DEST_PREPARING", "CHECKPOINTING", "TRANSFERRING",
  "VERIFYING", "RESTORING", "DEST_READY", "OWNERSHIP_TRANSFERRED", "RESUMED", "SOURCE_STOPPED", "COMPLETED",
];

const ms = (v: number | undefined) => (v == null ? "—" : v >= 1000 ? `${(v / 1000).toFixed(1)} s` : `${v} ms`);
const secs = (v: number | null | undefined) => (v == null ? "unknown" : v >= 120 ? `${(v / 60).toFixed(1)} min` : `${v.toFixed(1)} s`);

const TRIGGER: Record<RebalanceDecisionView["trigger"], string> = {
  sustained_throttling: "Sustained throttling",
  predicted_critical: "Heading to critical",
  low_battery: "Low battery",
  owner_busy: "Owner is using the computer",
  memory_pressure: "Memory pressure",
  imbalance: "Faster device available",
};

export function Migration({ go }: { go: (p: string) => void }) {
  const { status } = useAgent();
  const signedIn = !!status?.control_plane.signed_in_as;
  const rooms = usePoll(() => (signedIn ? api.rooms() : Promise.resolve([] as RoomView[])), 15000, [signedIn]);
  const room = rooms.data?.[0];
  const jobs = usePoll(() => (room ? api.jobs(room.id) : Promise.resolve([] as JobView[])), 3000, [room?.id]);
  const migrations = usePoll(() => (room ? api.migrations(room.id) : Promise.resolve([] as MigrationView[])), 2000, [room?.id]);
  const decisions = usePoll(() => (room ? api.rebalance(room.id) : Promise.resolve([] as RebalanceDecisionView[])), 5000, [room?.id]);

  if (!signedIn || !room) {
    return (
      <Page title="Move a job">
        <Empty title="Join a group first" action={<button className="text-[13px] font-medium text-accent hover:underline" onClick={() => go("account")}>Account</button>} />
      </Page>
    );
  }
  const movable = (jobs.data ?? []).filter((j) => j.state === "RUNNING" && j.spec.checkpoint.adapter !== "none");

  return (
    <Page
      title="Move a job"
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

      <RebalanceLog rows={decisions.data ?? []} />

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
      aside={
        <>
          <OriginTag automatic={!!m.automatic} />
          <span className="num">{m.state.replace(/_/g, " ").toLowerCase()} · {ago(m.created_at)}</span>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        {m.automatic && m.metrics.rebalance ? (
          <CostLine d={m.metrics.rebalance} />
        ) : (
          m.reason && <div className="text-xs text-ink-2">Reason: {m.reason}</div>
        )}
        <ol className="grid grid-cols-2 gap-x-4 gap-y-1 text-xs sm:grid-cols-4 lg:grid-cols-7">
          {STEPS.map((s, i) => (
            <li key={s} className="flex items-center gap-1.5">
              <span className={`inline-flex size-4 items-center justify-center rounded-[4px] text-[9px] font-semibold ${reached.has(s) ? "bg-accent text-accent-fg" : "bg-surface-3 text-ink-3"}`}>{i + 1}</span>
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

function OriginTag({ automatic }: { automatic: boolean }) {
  return (
    <span
      className="rounded border border-line-strong px-1.5 py-px text-[10px] font-semibold tracking-wide text-ink-2"
      title={automatic ? "Started by the control plane's rebalancer" : "Requested by a person"}
    >
      {automatic ? "AUTOMATIC" : "MANUAL"}
    </span>
  );
}

/** Why an automatic move happened, in the cost model's own terms. */
function CostLine({ d }: { d: RebalanceDetail }) {
  const i = d.inputs;
  return (
    <div className="flex flex-col gap-1 rounded-[var(--radius)] border border-line bg-surface-2 px-3 py-2 text-xs text-ink">
      <div>
        <span className="font-medium">Trigger:</span> {d.trigger_detail ?? "—"}
      </div>
      {i && (
        <div className="num text-ink-2">
          Cost {secs(d.decision?.cost_s)} = checkpoint {secs(i.checkpoint_s)} + transfer {secs(i.transfer_s)} + restore {secs(i.restore_s)}
          {" · "}work left here {secs(i.remaining_work_s_at_source)} vs. there {secs(i.remaining_work_s_at_dest)}
          {i.dest_thermal_headroom_c != null && ` · destination headroom ${i.dest_thermal_headroom_c.toFixed(0)} °C`}
        </div>
      )}
      {d.decision && <div className="text-ink-2">Decision: {d.decision.reason}</div>}
    </div>
  );
}

function RebalanceLog({ rows }: { rows: RebalanceDecisionView[] }) {
  return (
    <Card title="Automatic rebalancing" aside={<span>{rows.length ? `last ${rows.length} decisions` : "no decisions yet"}</span>}>
      <p className="mb-3 text-xs text-ink-2">
        The control plane moves checkpoint-capable work off a computer that has throttled for a sustained period, whose
        temperature trend reaches critical within two minutes, or that runs on battery below its owner&apos;s floor. It only
        moves to a healthy computer with at least 10 °C of thermal headroom, and a move for speed must gain more than 1.25×
        its cost. One move per job per 10 minutes. A computer that is already critical stops its work immediately instead.
      </p>
      {rows.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-xs">
            <thead className="text-ink-2">
              <tr className="border-b border-line">
                <th className="py-1.5 pr-3 font-medium">When</th>
                <th className="py-1.5 pr-3 font-medium">Job</th>
                <th className="py-1.5 pr-3 font-medium">On</th>
                <th className="py-1.5 pr-3 font-medium">Trigger</th>
                <th className="py-1.5 pr-3 font-medium">Outcome</th>
                <th className="py-1.5 font-medium">Why</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {rows.map((r) => (
                <tr key={r.id} className="align-top">
                  <td className="num whitespace-nowrap py-1.5 pr-3 text-ink-2">{ago(r.at)}</td>
                  <td className="py-1.5 pr-3 text-ink">{r.job_name}</td>
                  <td className="py-1.5 pr-3 text-ink">{r.source_name}</td>
                  <td className="whitespace-nowrap py-1.5 pr-3 text-ink">{TRIGGER[r.trigger] ?? r.trigger}</td>
                  <td className="whitespace-nowrap py-1.5 pr-3">
                    {r.outcome === "migrate" ? (
                      <span className="font-medium text-accent">Moved{r.detail.destination ? ` → ${r.detail.destination}` : ""}</span>
                    ) : (
                      <span className="text-ink-2">Held</span>
                    )}
                  </td>
                  <td className="py-1.5 text-ink-2">{r.reason}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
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
