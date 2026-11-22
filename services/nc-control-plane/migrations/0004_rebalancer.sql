-- Control plane schema, part 4: the rebalancer's decision log (Phases 10–11).
-- One row each time a running job's automatic-migration outcome, or the reason for it,
-- changes. The log shows why work moved and why it did not ("held: cooldown",
-- "held: gain does not justify cost", ...).

CREATE TABLE rebalance_decisions (
    id            BIGSERIAL PRIMARY KEY,
    at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    room_id       UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    job_id        UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    source_device UUID NOT NULL REFERENCES devices(id),
    trigger       TEXT NOT NULL CHECK (trigger IN ('predicted_critical','low_battery','sustained_throttling')),
    outcome       TEXT NOT NULL CHECK (outcome IN ('migrate','hold')),
    code          TEXT NOT NULL,
    reason        TEXT NOT NULL,
    dest_device   UUID REFERENCES devices(id),
    migration_id  UUID REFERENCES migrations(id) ON DELETE SET NULL,
    detail        JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX rebalance_decisions_room ON rebalance_decisions (room_id, id DESC);
CREATE INDEX rebalance_decisions_job ON rebalance_decisions (job_id, id DESC);
