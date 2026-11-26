CREATE INDEX device_challenges_live_by_device ON device_challenges (device_id, expires_at)
    WHERE used_at IS NULL;

CREATE INDEX device_challenges_expiry ON device_challenges (expires_at);
