-- Background job history, operator settings and the lease that keeps a job to one running
-- instance across server processes. Timestamps are fixed-width RFC 3339 UTC text.
CREATE TABLE job_runs (
    id TEXT PRIMARY KEY NOT NULL,
    job TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN ('running', 'success', 'failed', 'timeout', 'cancelled', 'interrupted')),
    message TEXT NOT NULL DEFAULT '',
    trigger_kind TEXT NOT NULL DEFAULT 'schedule' CHECK (trigger_kind IN ('schedule', 'manual'))
);

CREATE INDEX job_runs_job_started ON job_runs (job, started_at);
CREATE INDEX job_runs_started ON job_runs (started_at);

CREATE TABLE job_settings (
    job TEXT PRIMARY KEY NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    schedule_override TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE job_locks (
    job TEXT PRIMARY KEY NOT NULL,
    holder TEXT NOT NULL,
    until TEXT NOT NULL
);
