-- Who may create servers on a host and how many fit. A public host accepts servers from
-- every signed-in account; a private host only from accounts with a grant on it. The
-- limits are optional; the reserves keep part of the host's CPU, memory and disk free.
ALTER TABLE hosts ADD COLUMN visibility TEXT NOT NULL DEFAULT 'private'
    CHECK (visibility IN ('public', 'private'));
ALTER TABLE hosts ADD COLUMN max_servers BIGINT
    CHECK (max_servers IS NULL OR max_servers BETWEEN 1 AND 100000);
ALTER TABLE hosts ADD COLUMN max_servers_per_user BIGINT
    CHECK (max_servers_per_user IS NULL OR max_servers_per_user BETWEEN 1 AND 100000);
ALTER TABLE hosts ADD COLUMN reserve_cpu_pct BIGINT NOT NULL DEFAULT 0
    CHECK (reserve_cpu_pct BETWEEN 0 AND 100);
ALTER TABLE hosts ADD COLUMN reserve_ram_mb BIGINT NOT NULL DEFAULT 0
    CHECK (reserve_ram_mb BETWEEN 0 AND 16777216);
ALTER TABLE hosts ADD COLUMN reserve_disk_gb BIGINT NOT NULL DEFAULT 0
    CHECK (reserve_disk_gb BETWEEN 0 AND 1048576);
