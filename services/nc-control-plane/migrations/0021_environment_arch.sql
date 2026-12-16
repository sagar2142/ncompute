-- What is installed on an Intel or AMD computer does not run on an ARM one (a Raspberry Pi), so
-- each processor type among a group's computers has its own copy of an environment (ADR-0029).
-- `arch` is the type as the computers report it. Environments from before belong to the type of
-- the computer that installed them.
ALTER TABLE environments ADD COLUMN arch TEXT NOT NULL DEFAULT 'x86_64';
UPDATE environments e SET arch = d.arch
FROM job_executions x JOIN devices d ON d.id = x.device_id
WHERE x.job_id = e.install_job AND x.state = 'SUCCEEDED';
ALTER TABLE environments ALTER COLUMN arch DROP DEFAULT;
ALTER TABLE environments DROP CONSTRAINT environments_room_id_key_key;
ALTER TABLE environments ADD CONSTRAINT environments_room_id_key_arch_key UNIQUE (room_id, key, arch);
