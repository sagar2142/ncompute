-- Backup host (ADR-0027): one row per control plane. `generation` grows by one each time
-- another computer takes over hosting with the same key; agents follow the highest
-- generation and an older host that sees a newer one stands down.
CREATE TABLE host_state (
    id               BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    generation       BIGINT NOT NULL DEFAULT 0 CHECK (generation >= 0),
    backup_device    UUID REFERENCES devices(id) ON DELETE SET NULL,
    backup_set_at    TIMESTAMPTZ,
    backup_synced_at TIMESTAMPTZ
);
INSERT INTO host_state DEFAULT VALUES;
