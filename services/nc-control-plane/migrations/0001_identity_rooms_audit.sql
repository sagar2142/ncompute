-- Control plane schema, part 1: identity, devices, rooms, audit.
-- See docs/architecture/03-database-schema.md.

CREATE TABLE accounts (
    id            UUID PRIMARY KEY,
    email         TEXT NOT NULL,
    display_name  TEXT NOT NULL,
    password_hash TEXT NOT NULL,          -- Argon2id PHC string
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX accounts_email_lower ON accounts (lower(email));

CREATE TABLE devices (
    id               UUID PRIMARY KEY,
    owner_id         UUID NOT NULL REFERENCES accounts(id),
    name             TEXT NOT NULL,
    spki_fingerprint BYTEA NOT NULL UNIQUE CHECK (octet_length(spki_fingerprint) = 32),
    public_key       BYTEA NOT NULL,
    cert_der         BYTEA NOT NULL,
    os               TEXT NOT NULL,
    arch             TEXT NOT NULL,
    agent_version    TEXT NOT NULL,
    inventory        JSONB NOT NULL,
    registered_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at     TIMESTAMPTZ,
    revoked_at       TIMESTAMPTZ
);
CREATE INDEX devices_owner ON devices (owner_id);

-- Bearer tokens. Only the BLAKE3 hash is stored.
CREATE TABLE tokens (
    token_hash BYTEA PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('session', 'device')),
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    device_id  UUID REFERENCES devices(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    CHECK ((kind = 'device') = (device_id IS NOT NULL))
);
CREATE INDEX tokens_expiry ON tokens (expires_at);

CREATE TABLE device_challenges (
    id         UUID PRIMARY KEY,
    device_id  UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    nonce      BYTEA NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at    TIMESTAMPTZ
);

-- Latest heartbeat summary per device (not a time series).
CREATE TABLE device_snapshots (
    device_id         UUID PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    at                TIMESTAMPTZ NOT NULL,
    health            TEXT NOT NULL,
    health_confidence TEXT NOT NULL,
    capacity          JSONB NOT NULL,
    summary           JSONB NOT NULL,
    candidates        JSONB NOT NULL DEFAULT '[]'
);

-- Owner sharing policy as last reported by the device (the device's copy is authoritative).
CREATE TABLE sharing_policies (
    device_id  UUID PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    version    BIGINT NOT NULL,
    policy     JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE rooms (
    id         UUID PRIMARY KEY,
    name       TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    owner_id   UUID NOT NULL REFERENCES accounts(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE room_members (
    room_id    UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    role       TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, account_id)
);
CREATE INDEX room_members_account ON room_members (account_id);

CREATE TABLE room_devices (
    room_id  UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    device_id UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    added_by UUID NOT NULL REFERENCES accounts(id),
    added_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, device_id)
);
CREATE INDEX room_devices_device ON room_devices (device_id);

CREATE TABLE room_invites (
    code       TEXT PRIMARY KEY,
    room_id    UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    created_by UUID NOT NULL REFERENCES accounts(id),
    role       TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('admin', 'member', 'viewer')),
    expires_at TIMESTAMPTZ NOT NULL,
    max_uses   INT NOT NULL DEFAULT 10,
    uses       INT NOT NULL DEFAULT 0
);

-- Hash-chained, append-only audit log.
CREATE TABLE audit_log (
    seq           BIGSERIAL PRIMARY KEY,
    at            TIMESTAMPTZ NOT NULL,
    actor_account UUID,
    actor_device  UUID,
    action        TEXT NOT NULL,
    target        TEXT,
    detail        JSONB NOT NULL DEFAULT '{}',
    prev_hash     BYTEA NOT NULL,
    hash          BYTEA NOT NULL UNIQUE
);

CREATE FUNCTION audit_log_immutable() RETURNS trigger AS $$
BEGIN
    RAISE EXCEPTION 'audit_log is append-only';
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER audit_log_no_update BEFORE UPDATE OR DELETE ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_log_immutable();
