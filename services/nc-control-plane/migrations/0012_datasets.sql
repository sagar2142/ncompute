CREATE TABLE datasets (
    id UUID PRIMARY KEY,
    room_id UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    files JSONB NOT NULL,
    published BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX datasets_room ON datasets(room_id);

CREATE TABLE dataset_chunks (
    room_id UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    hash TEXT NOT NULL,
    data BYTEA NOT NULL,
    PRIMARY KEY(room_id,hash)
);
