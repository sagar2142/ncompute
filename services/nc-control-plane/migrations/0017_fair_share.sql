-- Fair sharing (ADR-0028): a running job asked to make room for a higher-priority waiting job
-- saves a checkpoint first. Until it is put back in the queue (or told to carry on) these
-- record the request and the job it makes room for. Once back in the queue, it waits
-- (`paused_for`, at most until `paused_until`) until that job has been placed, so it does not
-- take the room back while its computer is still stopping it.
ALTER TABLE jobs
    ADD COLUMN preempt_requested_at TIMESTAMPTZ,
    ADD COLUMN preempted_for UUID REFERENCES jobs(id) ON DELETE SET NULL,
    ADD COLUMN paused_for UUID REFERENCES jobs(id) ON DELETE SET NULL,
    ADD COLUMN paused_until TIMESTAMPTZ;
CREATE INDEX jobs_preempting ON jobs (preempted_for) WHERE preempt_requested_at IS NOT NULL;
