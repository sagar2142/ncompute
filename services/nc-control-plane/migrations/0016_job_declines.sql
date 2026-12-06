-- A device that turned a job down for a passing reason (no room right now, owner busy,
-- health, sharing paused) is not asked again for that job until `until`; then placement
-- may choose it again. Permanent refusals still go to jobs.excluded_devices.
CREATE TABLE job_declines (
    job_id    UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    device_id UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    until     TIMESTAMPTZ NOT NULL,
    reason    TEXT NOT NULL,
    PRIMARY KEY (job_id, device_id)
);
