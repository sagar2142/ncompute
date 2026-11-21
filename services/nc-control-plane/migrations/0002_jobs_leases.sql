-- Control plane schema, part 2: jobs, execution leases with epoch fencing (ADR-0007),
-- scheduler decision log.

CREATE TABLE jobs (
    id               UUID PRIMARY KEY,
    room_id          UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    submitter_id     UUID NOT NULL REFERENCES accounts(id),
    submitter_device UUID REFERENCES devices(id),
    name             TEXT NOT NULL,
    spec             JSONB NOT NULL,
    state            TEXT NOT NULL CHECK (state IN ('PENDING','SCHEDULED','RUNNING','CHECKPOINTING',
                                                   'MIGRATING','SUCCEEDED','FAILED','CANCELLED','LOST')),
    -- Fencing token. Only ever increases; every commit is conditional on it.
    current_epoch    BIGINT NOT NULL DEFAULT 0,
    lease_holder     UUID REFERENCES devices(id),
    lease_expires_at TIMESTAMPTZ,
    attempts         INT NOT NULL DEFAULT 0,
    max_retries      INT NOT NULL DEFAULT 2,
    excluded_devices UUID[] NOT NULL DEFAULT '{}',
    progress         JSONB,
    result           JSONB,
    error            TEXT,
    waiting_reason   TEXT,
    log_tail         JSONB NOT NULL DEFAULT '[]',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at       TIMESTAMPTZ,
    finished_at      TIMESTAMPTZ,
    CHECK ((lease_holder IS NULL) = (lease_expires_at IS NULL))
);
CREATE INDEX jobs_room ON jobs (room_id, created_at DESC);
CREATE INDEX jobs_lease_holder ON jobs (lease_holder) WHERE lease_holder IS NOT NULL;
CREATE INDEX jobs_schedulable ON jobs (created_at) WHERE state IN ('PENDING', 'LOST');

-- One row per granted epoch: the full execution history of a job.
CREATE TABLE job_executions (
    job_id     UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    epoch      BIGINT NOT NULL,
    device_id  UUID NOT NULL REFERENCES devices(id),
    state      TEXT NOT NULL CHECK (state IN ('GRANTED','RUNNING','SUCCEEDED','FAILED','REJECTED',
                                              'LOST','CANCELLED','FENCED')),
    gpu_index  INT,
    granted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ,
    ended_at   TIMESTAMPTZ,
    exit       JSONB,
    reason     TEXT,
    PRIMARY KEY (job_id, epoch)
);
CREATE INDEX job_executions_device ON job_executions (device_id, granted_at DESC);

CREATE TABLE scheduler_decisions (
    id            BIGSERIAL PRIMARY KEY,
    job_id        UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    chosen_device UUID,
    decision      JSONB NOT NULL,
    latency_us    BIGINT NOT NULL
);
CREATE INDEX scheduler_decisions_job ON scheduler_decisions (job_id, id DESC);
