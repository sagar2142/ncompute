-- Service jobs (JobSpec.service): a request to stop a running service and keep its files.
-- The holder's agent learns it from its next lease renewal.
ALTER TABLE jobs ADD COLUMN stop_requested_at TIMESTAMPTZ;
