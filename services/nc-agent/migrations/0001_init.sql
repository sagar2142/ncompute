-- nc-agent local durable state (SQLite, WAL). See docs/architecture/03-database-schema.md §2.

CREATE TABLE settings (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

-- Owner sharing policy. Exactly one row (id = 1). The owner's local copy is authoritative.
CREATE TABLE sharing_policy (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    version     INTEGER NOT NULL,
    policy_json TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

-- Security-relevant local events (sharing changes, emergency stops, rejected requests).
CREATE TABLE audit_local (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    at          TEXT NOT NULL,
    action      TEXT NOT NULL,
    detail_json TEXT NOT NULL
);

CREATE INDEX audit_local_at ON audit_local (at);
