# ADR-0028: Job priority, fair sharing and making room

- Status: accepted
- Date: 2026-12-07
- Owners: control plane, scheduler, SDK, desktop

## Context
Placement took waiting jobs oldest first. In a group where one member submits a sweep of a
hundred trials and another member submits one job, the single job waited behind all hundred.
Nothing let an urgent job get ahead either: a long training run that filled a computer kept it
until it finished, even though it saves checkpoints and could continue later from where it
stopped. Migration (ADR-0008) and the rebalancer already pause a checkpointing job and resume it
elsewhere; the queue did not use that.

## Decision
- **Priority.** `JobSpec.priority` is `low`, `normal` (default, not serialized, so older clients
  and stored specs are unchanged) or `high`. Anyone may submit `low` or `normal`; `high` is for
  the group's owner and admins (403 otherwise), so it keeps meaning something. The desktop job
  composer, `ncompute run --priority`, `%%ncompute --priority` and `@remote(priority=...)` set it.
- **Fair order.** Each placement tick (`placement_pass`) builds a queue of waiting jobs and
  places up to 32 of them in this order: highest priority first; within a priority, the job of
  the member who currently uses the least of that group's computers (cores of their scheduled,
  running, checkpointing and migrating jobs, a GPU counting as 8 000 millicores); then the
  oldest. A member's use grows with each job placed in the same tick, so members take turns
  instead of first come, first served. Use is current use, not a decaying history: simple to
  explain ("whoever has the least right now goes next"), and it needs no accounting table.
- **Making room.** A `normal` or `high` job that has waited at least `--preempt-after-s`
  (default 20 s) and fits on no computer may pause running jobs of a lower priority. Only jobs
  that save checkpoints (adapter other than `none`), have run at least `--preempt-min-run-s`
  (default 60 s), are not migrating and are not already making way are considered. Of the
  computers where it could run, the one where pausing the fewest of them lets it fit is chosen;
  there the lowest priority and the most recently started go first. Up to 8 waiting jobs are
  considered per tick. The waiting job's reason says "Making room on <computer>: pausing N
  lower-priority job(s) once it has saved a checkpoint".
- **Pausing.** The control plane marks the job (`preempt_requested_at`, `preempted_for`, migration
  0017) and sends the agent the checkpoint command a migration uses, with `pause: true` and no
  migration id. When the agent acknowledges a saved checkpoint and
  the waiting job is still waiting, the paused job goes back in the queue: state `PENDING`, its
  lease cleared, its execution `FENCED` ("paused for a higher-priority job"), so the computer
  stops it through the usual fencing; its waiting reason says it was paused and resumes from its
  latest checkpoint. Its attempt count is lowered again, so a pause never uses up a retry. When
  placed again (anywhere it may run) it restores that checkpoint.
- **Holding the room.** The paused job is not placed again while the job it made room for still
  waits (`paused_for`, `paused_until`, at most 120 s): otherwise it could take the freed cores
  back first, for example while the waiting job's first grant is turned down, and the two would
  take turns pausing. On the computer, the stopped container's cores are only free once it has
  exited, so the agent waits up to 10 s for a job it is stopping before it turns down a grant
  for lack of room.
- **Calling it off.** If the waiting job is placed elsewhere, cancelled or otherwise leaves the
  queue first, or the checkpoint does not arrive within 60 s and the job has no earlier
  checkpoint, the paused job is told to resume (`Resume` without a migration id) and keeps its
  lease. A checkpoint that is late but has an earlier one to fall back on still requeues.
- **Off switch.** `--no-preemption` keeps fair order but never pauses anything. The rebalancer
  skips jobs that are making way.

## Security
- Raising priority is a management action: only owners and admins can submit `high`, checked on
  the server against the room role, not in the app.
- Pausing never discards work beyond the restart: only jobs that save checkpoints are paused,
  and only after a checkpoint is saved (or an earlier one exists). A job without checkpoints is
  never paused, whatever its priority.
- The paused run is fenced like any re-granted job (ADR-0003): the old execution's epoch is no
  longer valid, so it cannot write results or checkpoints after the requeue.

## Consequences
- A member's single job no longer waits behind another member's sweep, and an urgent job gets a
  computer within about `preempt-after + checkpoint time` when lower-priority checkpointing work
  holds it.
- A low-priority job may be paused and resumed several times; each pause costs a checkpoint and
  a restart (seconds for typical PyTorch state). `--preempt-min-run-s` keeps it from thrashing.
- Order is decided within one tick: a computer freed mid-pass (a job finishing between two
  placements) can go to a job later in the order. The next tick corrects the order; tests drive
  `placement_pass` directly for that reason.
- Jobs that cannot checkpoint (plain scripts, Node.js, Bash) still benefit from fair order but
  are never paused; a high-priority job waits for them to finish.
- Priority is per job and per group. Quotas (a member may use at most N cores) and usage
  history are not part of this decision.
