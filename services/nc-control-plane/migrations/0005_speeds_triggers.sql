-- Control plane schema, part 5: measured device speed per workload class (placement ECT and
-- the migration cost model), and the rebalancer's new triggers.

-- Speed index: progress rate × the submitter's reference runtime (1.0 = as fast as the
-- reference), measured while the device was not throttling, as a running average.
CREATE TABLE device_speeds (
    device_id  UUID NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    class      TEXT NOT NULL,
    speed      DOUBLE PRECISION NOT NULL CHECK (speed > 0),
    samples    INT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (device_id, class)
);

ALTER TABLE rebalance_decisions DROP CONSTRAINT rebalance_decisions_trigger_check;
ALTER TABLE rebalance_decisions ADD CONSTRAINT rebalance_decisions_trigger_check
    CHECK (trigger IN ('predicted_critical','low_battery','memory_pressure','sustained_throttling','imbalance'));
