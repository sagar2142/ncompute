-- Game mode: the rebalancer moves work off a computer whose owner is using it
-- (full-screen app, or share-only-while-away). See ADR-0024.
ALTER TABLE rebalance_decisions DROP CONSTRAINT rebalance_decisions_trigger_check;
ALTER TABLE rebalance_decisions ADD CONSTRAINT rebalance_decisions_trigger_check
    CHECK (trigger IN ('predicted_critical','low_battery','owner_busy','memory_pressure','sustained_throttling','imbalance'));
