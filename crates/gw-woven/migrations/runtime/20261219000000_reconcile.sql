-- Reconciliation bookkeeping per server, kept across launches: the crash-loop counters and
-- the earliest next start, the hold after a host reboot when auto start is off, and the stop
-- after too many crashes. Additive only (docs/dev/adr/0003).

CREATE TABLE server_reconcile (
    server_id TEXT PRIMARY KEY NOT NULL,
    restart_count INTEGER NOT NULL DEFAULT 0,
    window_started_at INTEGER,
    next_start_at INTEGER,
    held_since INTEGER,
    gave_up_at INTEGER,
    updated_at INTEGER NOT NULL
);
