-- Automatic Woven updates after a confirmed server update: one rollout per server version,
-- pushed to hosts in batches (a canary of one, then up to five). Kept across restarts so a
-- rollout resumes where it stopped.
CREATE TABLE woven_auto_rollouts (
    id TEXT PRIMARY KEY NOT NULL,
    version TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('waiting', 'running', 'paused', 'completed', 'cancelled')),
    settle_until TEXT NOT NULL,
    pause_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    ended_at TEXT
);

CREATE INDEX woven_auto_rollouts_state ON woven_auto_rollouts (state, created_at);

-- Hosts of a rollout. `position` orders the queue (a busy host goes to the end); `batch` is
-- set when the host is pushed; `command_id` names the `woven_update` command.
CREATE TABLE woven_auto_rollout_hosts (
    rollout_id TEXT NOT NULL REFERENCES woven_auto_rollouts (id) ON DELETE CASCADE,
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    position BIGINT NOT NULL,
    batch BIGINT,
    state TEXT NOT NULL CHECK (state IN ('queued', 'pushed', 'succeeded', 'failed', 'skipped')),
    reason TEXT,
    command_id TEXT,
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (rollout_id, host_id)
);
