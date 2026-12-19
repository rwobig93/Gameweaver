-- Scheduled tasks of game servers. schedule_kind is `cron` (schedule holds five fields) or
-- `daily_at` (schedule holds HH:MM), evaluated in the IANA zone `tz`. params_json holds the
-- action's parameters (a command line, a cleanup plan, ...). A warning is sent
-- warn_before_secs ahead of a run through warn_via (`console` or `rcon`) from the template.
-- missed_policy decides what a run that came due while the server was down does: `skip` or
-- `run_once`. created_by made the schedule; run_as is the account whose permissions it needs
-- (the last account that edited it) and the schedule is disabled, with disabled_reason, when
-- that account loses them. warned_for is the next_run_at value the warning was sent for.
CREATE TABLE server_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('cron', 'daily_at')),
    schedule TEXT NOT NULL CHECK (length(schedule) BETWEEN 1 AND 128),
    tz TEXT NOT NULL CHECK (length(tz) BETWEEN 1 AND 64),
    action TEXT NOT NULL CHECK (action IN ('restart', 'command', 'rcon', 'backup', 'update', 'cleanup')),
    params_json TEXT NOT NULL DEFAULT '{}' CHECK (length(params_json) <= 4096),
    warn_before_secs BIGINT NOT NULL DEFAULT 0 CHECK (warn_before_secs BETWEEN 0 AND 3600),
    warn_command_template TEXT NOT NULL DEFAULT '' CHECK (length(warn_command_template) <= 512),
    warn_via TEXT NOT NULL DEFAULT 'console' CHECK (warn_via IN ('console', 'rcon')),
    missed_policy TEXT NOT NULL DEFAULT 'skip' CHECK (missed_policy IN ('skip', 'run_once')),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    disabled_reason TEXT CHECK (disabled_reason IS NULL OR length(disabled_reason) <= 256),
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    run_as TEXT REFERENCES users (id) ON DELETE SET NULL,
    next_run_at TEXT,
    warned_for TEXT,
    last_run_at TEXT,
    last_outcome TEXT CHECK (last_outcome IS NULL OR length(last_outcome) <= 32),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX server_schedules_server_id ON server_schedules (server_id);
CREATE INDEX server_schedules_next_run_at ON server_schedules (next_run_at)
    WHERE enabled AND next_run_at IS NOT NULL;
CREATE INDEX server_schedules_run_as ON server_schedules (run_as);

-- Run history, bounded per schedule by the server. outcome: `running` while the queued command
-- is open, then `succeeded`, `failed`, `skipped` (an earlier run of the server was still
-- active) or `missed` (it came due during downtime and the policy skips it).
CREATE TABLE server_schedule_runs (
    id TEXT PRIMARY KEY NOT NULL,
    schedule_id TEXT NOT NULL REFERENCES server_schedules (id) ON DELETE CASCADE,
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    scheduled_for TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN ('running', 'succeeded', 'failed', 'skipped', 'missed')),
    message TEXT NOT NULL DEFAULT '' CHECK (length(message) <= 512),
    command_id TEXT
);

CREATE INDEX server_schedule_runs_schedule_id ON server_schedule_runs (schedule_id, started_at);
CREATE INDEX server_schedule_runs_server_id ON server_schedule_runs (server_id)
    WHERE outcome = 'running';
