# ADR-0032: Experiment tracking and early stopping

- Status: accepted
- Date: 2026-12-10
- Owners: control plane, agent, executor, SDK, desktop

## Context
Sweeps (Phase 9) ran every combination of parameters and showed each trial's final result side
by side. A trial's progress while it ran, such as its loss after each epoch, was only in its
log. A sweep of 24 trials on a handful of computers also ran every trial to the end, including
the ones that were clearly behind after a few epochs, while the remaining trials waited for a
computer.

## Decision
- **Recording.** `ncompute.metric(loss=0.31, accuracy=0.88, step=epoch)` (or a dict for names
  that are not Python names) writes a `##NC {"event":"metric",…}` line, like progress and
  results. Names are 1–64 of letters, digits and `_ . / -`. Values are finite numbers, at most
  32 per call. Without `step`, each call is the step after the previous one. Recording a step
  again replaces it, as a run resumed from a checkpoint does. Other languages print the same
  line.
- **Transport.** The executor parses the lines, and the agent sends the pending points with its
  lease renewals (at most 1,000 per renewal, 5,000 kept between renewals) and with its
  completion. The host stores them only from the current lease, fenced like logs, and keeps at
  most 64 names and 10,000 steps per name for a job. Invalid names and non-finite values are
  dropped.
- **Reading.** `GET /v1/jobs/{id}/metrics` returns a job's points, or every trial's for a sweep.
  The job page charts them per trial. `ncompute metrics JOB` prints the latest values (`--json`
  for every point).
- **Early stopping.** A sweep's `stop_early = { metric, goal: min | max, after_steps = 5,
  min_trials = 3 }` (**Stop trials that fall behind** in the sweep settings) applies the median
  stopping rule. At most every 5 s, the host looks at each running trial that has reached step
  `after_steps` or later. It compares the trial's best value up to its latest step with the
  median of the best values of the other trials at that same step, counting only when at least
  `min_trials` others reached it. A trial that is worse is cancelled with, for example, "Stopped
  early: best loss 0.9 by step 2 was higher than the median 0.6 of 3 other trials.", audited
  as `job.stopped_early`. Its computer is free for
  the trials still waiting. A trial stopped early does not count as a failure of the sweep.
- **Metrics of services.** A service can record metrics too. The shared model server records
  its tokens per second.

## Security
- Metrics come only from the workload, through its agent, under the current lease. A device
  that no longer holds the lease cannot add points to the job.
- The limits per call, per renewal and per job bound how much one workload can store on the
  host.
- Metrics are visible to the members who can see the job.

## Consequences
- Training runs are visible while they run, without parsing logs.
- Sweeps finish sooner on a small group: weak trials give up their computers early.
- The median rule can stop a trial that would have caught up later. `after_steps` and
  `min_trials` trade that risk against saved time, and early stopping is off unless a sweep
  asks for it.

## Alternatives considered
- **An external tracker (MLflow, Weights & Biases).** It needs its own server or account and
  network access from the workloads, which have none.
- **Successive halving or Hyperband.** Better at allocating budget, but they decide how many
  trials to start and need resumable trials. The median rule works with any existing sweep and
  needs only the metric.
