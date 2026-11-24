-- Control plane schema, part 7 (Phase 12): distributed object memory. Named immutable
-- objects published by jobs (scope: the job, or the DISTRIBUTED group of a stage), held in
-- devices' content-addressed stores and fetched peer-to-peer by consumers.
CREATE TABLE objects (
    id             UUID PRIMARY KEY,
    scope_job      UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name           TEXT NOT NULL,
    manifest_hash  BYTEA NOT NULL CHECK (octet_length(manifest_hash) = 32),
    size_bytes     BIGINT NOT NULL,
    producer_job   UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    producer_epoch BIGINT NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (scope_job, name)
);

-- Which devices hold which bytes of an object (a republish changes the manifest).
CREATE TABLE object_replicas (
    object_id     UUID NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
    device_id     UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    manifest_hash BYTEA NOT NULL,
    at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (object_id, device_id)
);
CREATE INDEX object_replicas_device ON object_replicas (device_id);
