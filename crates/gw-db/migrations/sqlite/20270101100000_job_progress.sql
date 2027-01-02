-- What a job run does while it works, its log and who started it. A lease is proven alive by a
-- counter its holder raises, not by a time, so a changed clock cannot end it.
ALTER TABLE job_runs ADD COLUMN started_by TEXT;
ALTER TABLE job_runs ADD COLUMN stage TEXT NOT NULL DEFAULT '';
ALTER TABLE job_runs ADD COLUMN done BIGINT NOT NULL DEFAULT 0;
ALTER TABLE job_runs ADD COLUMN total BIGINT;
ALTER TABLE job_runs ADD COLUMN counters TEXT NOT NULL DEFAULT '{}';
ALTER TABLE job_runs ADD COLUMN log_lines BIGINT NOT NULL DEFAULT 0;
ALTER TABLE job_runs ADD COLUMN log_dropped BIGINT NOT NULL DEFAULT 0;
ALTER TABLE job_runs ADD COLUMN progress_at TEXT;

CREATE INDEX job_runs_running ON job_runs (id) WHERE outcome = 'running';

CREATE TABLE job_run_log (
    run_id TEXT NOT NULL REFERENCES job_runs (id) ON DELETE CASCADE,
    seq BIGINT NOT NULL,
    at TEXT NOT NULL,
    level TEXT NOT NULL CHECK (level IN ('info', 'warning', 'error')),
    text TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
);

ALTER TABLE job_locks DROP COLUMN until;
ALTER TABLE job_locks ADD COLUMN run_id TEXT NOT NULL DEFAULT '';
ALTER TABLE job_locks ADD COLUMN beat BIGINT NOT NULL DEFAULT 0;
