-- One-minute rollups of per-server metrics. minute is the start of the minute, fixed-width
-- RFC 3339 UTC. Memory and network rates are whole bytes (per second for the rates); the
-- network and player columns are null when the host or the game cannot report them. The live
-- sample is kept in memory only; rollups are pruned by a job.
CREATE TABLE server_metrics_1m (
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    minute TEXT NOT NULL,
    cpu_avg DOUBLE PRECISION NOT NULL CHECK (cpu_avg >= 0),
    ram_avg BIGINT NOT NULL CHECK (ram_avg >= 0),
    players_avg DOUBLE PRECISION CHECK (players_avg IS NULL OR players_avg >= 0),
    rx_avg BIGINT CHECK (rx_avg IS NULL OR rx_avg >= 0),
    tx_avg BIGINT CHECK (tx_avg IS NULL OR tx_avg >= 0),
    PRIMARY KEY (server_id, minute)
);

CREATE INDEX server_metrics_1m_minute ON server_metrics_1m (minute);
