-- Control plane schema, part 3: checkpoints, device commands, durable migrations.

-- Registered checkpoints. Insert is conditional on the job's current epoch (fencing).
CREATE TABLE checkpoints (
    id            UUID PRIMARY KEY,
    job_id        UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    epoch         BIGINT NOT NULL,
    seq           BIGINT NOT NULL,
    manifest_hash BYTEA NOT NULL CHECK (octet_length(manifest_hash) = 32),
    size_bytes    BIGINT NOT NULL,
    new_bytes     BIGINT NOT NULL,
    step          BIGINT,
    state_digest  TEXT,
    meta          JSONB NOT NULL DEFAULT '{}',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (job_id, epoch, seq)
);
CREATE INDEX checkpoints_job ON checkpoints (job_id, created_at DESC);

-- Which devices hold a checkpoint's chunks (for restore after the creator disappears).
CREATE TABLE checkpoint_replicas (
    checkpoint_id UUID NOT NULL REFERENCES checkpoints(id) ON DELETE CASCADE,
    device_id     UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (checkpoint_id, device_id)
);

-- Idempotent instructions to devices, delivered via the assignments long-poll.
CREATE TABLE device_commands (
    id         BIGSERIAL PRIMARY KEY,
    device_id  UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    command    JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    acked_at   TIMESTAMPTZ,
    result     JSONB
);
CREATE INDEX device_commands_pending ON device_commands (device_id, id) WHERE acked_at IS NULL;

CREATE TABLE migrations (
    id             UUID PRIMARY KEY,
    job_id         UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    source_device  UUID NOT NULL REFERENCES devices(id),
    dest_device    UUID NOT NULL REFERENCES devices(id),
    from_epoch     BIGINT NOT NULL,
    to_epoch       BIGINT,
    state          TEXT NOT NULL,
    reason         TEXT,
    error          TEXT,
    checkpoint_id  UUID REFERENCES checkpoints(id),
    requested_by   UUID REFERENCES accounts(id),
    metrics        JSONB NOT NULL DEFAULT '{}',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at    TIMESTAMPTZ
);
-- At most one active migration per job.
CREATE UNIQUE INDEX migrations_one_active ON migrations (job_id)
    WHERE state NOT IN ('COMPLETED', 'FAILED', 'ROLLED_BACK');

CREATE TABLE migration_events (
    seq          BIGSERIAL PRIMARY KEY,
    migration_id UUID NOT NULL REFERENCES migrations(id) ON DELETE CASCADE,
    at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    from_state   TEXT,
    to_state     TEXT NOT NULL,
    detail       JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX migration_events_m ON migration_events (migration_id, seq);
