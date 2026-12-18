-- What a host reports about itself: the latest inventory and how its Woven was built, the
-- ranges the server may allocate ports from, and a one-minute rollup of host metrics. The
-- live sample is kept in memory only; rollups are pruned by a job.
ALTER TABLE hosts ADD COLUMN inventory_json TEXT;
ALTER TABLE hosts ADD COLUMN inventory_at TEXT;
ALTER TABLE hosts ADD COLUMN install_kind TEXT NOT NULL DEFAULT '' CHECK (length(install_kind) <= 32);
ALTER TABLE hosts ADD COLUMN target TEXT NOT NULL DEFAULT '' CHECK (length(target) <= 128);
ALTER TABLE hosts ADD COLUMN failed_versions TEXT NOT NULL DEFAULT '[]';
ALTER TABLE hosts ADD COLUMN port_ranges TEXT NOT NULL DEFAULT '' CHECK (length(port_ranges) <= 256);

-- minute is the start of the minute, fixed-width RFC 3339 UTC. Memory and network rates are
-- whole bytes (per second for the rates).
CREATE TABLE host_metrics_1m (
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    minute TEXT NOT NULL,
    cpu_avg DOUBLE PRECISION NOT NULL CHECK (cpu_avg >= 0),
    ram_avg BIGINT NOT NULL CHECK (ram_avg >= 0),
    rx_avg BIGINT NOT NULL CHECK (rx_avg >= 0),
    tx_avg BIGINT NOT NULL CHECK (tx_avg >= 0),
    PRIMARY KEY (host_id, minute)
);

CREATE INDEX host_metrics_1m_minute ON host_metrics_1m (minute);
