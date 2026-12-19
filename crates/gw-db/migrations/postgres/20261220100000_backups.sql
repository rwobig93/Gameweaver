-- Backups of game servers. A row outlives its server: server_id becomes NULL when the server
-- is deleted, source_server_id keeps the id the archive is stored under on its host
-- (backups_root/<source_server_id>/<id>.tar.zst), and owner_id is the server's owner when the
-- backup was taken; it never follows later grants. include_json lists the paths the archive
-- holds (relative to the server directory), skipped_json what was left out and why.
-- status: pending until the host reports the archive, ready, failed, or deleting while the
-- host removes the archive. command_id is the backup_create the row waits for.
CREATE TABLE backups (
    id TEXT PRIMARY KEY NOT NULL,
    server_id TEXT REFERENCES game_servers (id) ON DELETE SET NULL,
    source_server_id TEXT NOT NULL CHECK (length(source_server_id) BETWEEN 1 AND 64),
    owner_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    server_name_snapshot TEXT NOT NULL CHECK (length(server_name_snapshot) BETWEEN 1 AND 64),
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    game_id TEXT NOT NULL CHECK (length(game_id) BETWEEN 1 AND 64),
    kind TEXT NOT NULL CHECK (kind IN ('scheduled', 'manual', 'pre_update')),
    status TEXT NOT NULL CHECK (status IN ('pending', 'ready', 'failed', 'deleting')),
    size BIGINT NOT NULL DEFAULT 0 CHECK (size >= 0),
    sha256 TEXT NOT NULL DEFAULT '' CHECK (length(sha256) IN (0, 64)),
    path_on_woven TEXT NOT NULL CHECK (length(path_on_woven) BETWEEN 1 AND 256),
    include_json TEXT NOT NULL DEFAULT '[]',
    files BIGINT NOT NULL DEFAULT 0 CHECK (files >= 0),
    skipped_json TEXT NOT NULL DEFAULT '[]',
    skipped_total BIGINT NOT NULL DEFAULT 0 CHECK (skipped_total >= 0),
    note TEXT NOT NULL DEFAULT '' CHECK (length(note) <= 512),
    error TEXT CHECK (error IS NULL OR length(error) <= 1024),
    command_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX backups_server_id ON backups (server_id, created_at);
CREATE INDEX backups_source_server_id ON backups (source_server_id, created_at);
CREATE INDEX backups_owner_id ON backups (owner_id);
CREATE INDEX backups_host_id ON backups (host_id);
CREATE INDEX backups_command_id ON backups (command_id) WHERE command_id IS NOT NULL;

-- Backup settings of a server: a five-field cron schedule (NULL for none), how many scheduled
-- backups to keep, and whether a backup is taken before every update. next_run_at is the
-- next scheduled run.
CREATE TABLE backup_schedules (
    server_id TEXT PRIMARY KEY NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    cron TEXT CHECK (cron IS NULL OR length(cron) BETWEEN 1 AND 128),
    keep_last BIGINT NOT NULL DEFAULT 7 CHECK (keep_last BETWEEN 1 AND 1000),
    pre_update BOOLEAN NOT NULL DEFAULT FALSE,
    next_run_at TEXT,
    last_run_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE INDEX backup_schedules_next_run_at ON backup_schedules (next_run_at)
    WHERE next_run_at IS NOT NULL;
