-- Control plane schema, part 6 (Phase 5): DISTRIBUTED map jobs. A group row is never
-- placed; it runs as partition rows (and an optional reduce row), each an ordinary job with
-- its own leases, epochs, retries, checkpoints and migrations.
ALTER TABLE jobs
    ADD COLUMN kind      TEXT NOT NULL DEFAULT 'single' CHECK (kind IN ('single','group','partition','reduce')),
    ADD COLUMN parent_id UUID REFERENCES jobs(id) ON DELETE CASCADE,
    ADD COLUMN partition INT CHECK (partition >= 0),
    ADD CONSTRAINT jobs_stage_has_parent CHECK ((kind IN ('partition','reduce')) = (parent_id IS NOT NULL));
CREATE INDEX jobs_parent ON jobs (parent_id) WHERE parent_id IS NOT NULL;
CREATE INDEX jobs_running_groups ON jobs (created_at) WHERE kind = 'group' AND state = 'RUNNING';
