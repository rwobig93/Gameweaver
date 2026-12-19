-- Ports allocated to game servers, one row per port and transport on a host. The primary key
-- is the single source of truth for conflicts: a spec that needs TCP and UDP on one number
-- stores two rows (protocol is never 'both'), so any overlap on a host violates it. Rows go
-- with their server and their host.
CREATE TABLE port_allocations (
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    port BIGINT NOT NULL CHECK (port BETWEEN 1 AND 65535),
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('game', 'peer', 'query', 'rcon')),
    PRIMARY KEY (host_id, port, protocol)
);

CREATE UNIQUE INDEX port_allocations_role ON port_allocations (server_id, role, protocol);
