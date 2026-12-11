# ADR-0031: Pipelines

- Status: accepted
- Date: 2026-12-10
- Owners: control plane, agent, SDK, desktop

## Context
Real work comes in steps: prepare data, train, evaluate, report. Schedules and workflows
(Phase 14) could chain up to six inline Python steps, each reading its predecessor's saved files.
They could not run a project folder, a sweep or a GPU job as a step, start several steps at once,
or pass a step's result to the next. Members chained jobs by hand instead: they waited for one
to finish and then submitted the next.

Objects (Phase 12) already let a job consume what another job published. Placement already
waits for an object input whose producer has not finished yet.

## Decision
- **Spec.** `JobSpec.after` lists up to 32 jobs of the same group. The host checks that they
  exist in the job's group when it is submitted, before the job is stored, so a job cannot run
  after itself or after a job of another group.
- **Waiting.** A job whose `after` jobs have not all succeeded is not placed. Its waiting reason
  names the step it waits for.
- **Failure.** When one of them fails or is cancelled, the host's sweep fails the job without
  running it ("Did not run: “prep”, which it runs after, failed."), and so the jobs after it in
  turn. The same holds for a job whose object input will never be published because its
  producer failed. Nothing waits forever.
- **Results.** When the job starts, its agent fetches the results of the jobs it runs after
  (`GET /v1/jobs/{id}/after-results`, only for the job's current executor) and writes each to
  `/nc/in/after/<job id>.json`. The `after` directory is reserved: a job cannot ship files there.
- **Pipeline files.** `ncompute pipeline FILE` reads TOML or JSON with one `[[step]]` table per
  step (`name`, `run`, `after`, `inputs = ["step/object"]`, and the settings of
  `ncompute run`). It is submitted as one request of up to 64 steps that name each other by
  key. The host orders them (a cycle is refused), gives each its job ID in advance and submits
  them in that order. Each step gets `NC_PIPELINE`, `NC_STEP` and `NC_AFTER_<STEP>` (the path of
  that step's result). If one step cannot be submitted, the steps already submitted are cancelled.
- **Interfaces.** **Run after** in the job editor, `ncompute run --after JOB` (repeatable,
  `last` for the latest job), `ncompute pipeline FILE`. The job page lists the steps a job
  runs after and the steps that run after it.

## Security
- A job can depend only on jobs of its own group, so it cannot read the result of another
  group's job or learn whether one exists.
- Results are served only to the device that holds the job's lease, as with its other inputs.
- A pipeline runs as its submitter. Each step is checked like a job submitted on its own.

## Consequences
- Multi-step work runs unattended, and a failure ends the steps after it at once.
- Steps are ordinary jobs. Each can be a project folder, a sweep, a GPU job or a service, and
  each is placed, retried and shown like any job.
- Schedules and workflows keep working. A scheduled workflow can be rewritten as a pipeline.

## Alternatives considered
- **Extending Phase 14 workflows.** They are stored definitions with inline steps. Pipelines
  needed to chain any job, including ones submitted from the command line.
- **A separate DAG engine.** It would duplicate the placement queue, retries and job history.
  A dependency field on jobs reuses all of them.
