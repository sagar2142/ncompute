-- Peer keys pinned by this device (trust on first use, owner verification). Device-side
-- defence against a control plane that offers a different key for a known device.
CREATE TABLE known_peers (
    device_id   TEXT PRIMARY KEY NOT NULL,
    fingerprint TEXT NOT NULL,
    name        TEXT NOT NULL,
    first_seen  TEXT NOT NULL,
    verified_at TEXT
);
