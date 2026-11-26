CREATE TABLE automations (
    id UUID PRIMARY KEY,
    room_id UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    device_id UUID REFERENCES devices(id) ON DELETE SET NULL,
    name TEXT NOT NULL,
    templates UUID[] NOT NULL,
    repeat_minutes INTEGER,
    next_at TIMESTAMPTZ,
    status TEXT NOT NULL DEFAULT 'waiting',
    step INTEGER NOT NULL DEFAULT 0,
    jobs UUID[] NOT NULL DEFAULT '{}',
    last_run_at TIMESTAMPTZ,
    message TEXT,
    checked_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX automations_due ON automations(next_at) WHERE next_at IS NOT NULL;
CREATE INDEX automations_room ON automations(room_id);
