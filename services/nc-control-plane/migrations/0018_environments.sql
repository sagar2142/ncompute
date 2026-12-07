-- Package environments (ADR-0029): one per group, image and canonical package list. A job of
-- the group installs the packages and publishes them as object `env`; every job listing the
-- same packages mounts that object. `key` is the BLAKE3 hash of (kind, image, packages).
CREATE TABLE environments (
    id           UUID PRIMARY KEY,
    room_id      UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    key          TEXT NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('python', 'node')),
    image        TEXT NOT NULL,
    summary      TEXT NOT NULL,
    install_job  UUID REFERENCES jobs(id) ON DELETE SET NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (room_id, key)
);
CREATE INDEX environments_install_job ON environments (install_job);
