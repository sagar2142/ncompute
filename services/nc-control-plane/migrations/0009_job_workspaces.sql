CREATE TABLE job_projects (
    id uuid PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    room_id uuid NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    files jsonb NOT NULL
);

CREATE TABLE job_output_files (
    job_id uuid PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    files jsonb NOT NULL,
    warning text
);

CREATE INDEX jobs_room_history ON jobs (room_id, created_at DESC, id DESC)
    WHERE parent_id IS NULL;
