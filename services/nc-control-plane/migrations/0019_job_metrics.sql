-- Experiment tracking: numbers a workload records with ncompute.metric(name=value, step=n).
-- A retried execution that records the same step again replaces the value. Bounded per job
-- by the control plane (64 names, 10,000 steps each); deleted with the job.
CREATE TABLE job_metrics (
    job_id UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name   TEXT NOT NULL,
    step   BIGINT NOT NULL,
    value  DOUBLE PRECISION NOT NULL,
    at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (job_id, name, step)
);
