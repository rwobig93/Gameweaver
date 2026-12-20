-- Database restores after an update rollback or `gw-server restore`. A restore replaces the
-- whole database with an older snapshot; this row is written into the restored database
-- right after, so it survives in the state the server continues from.
--
-- snapshot_sha256 is unique: a restore of the same snapshot never runs twice. undone holds a
-- JSON array of the auth-state changes made after the snapshot that the restore undid, taken
-- from the carried-over audit rows, shown to admins until dismissed.
CREATE TABLE update_db_restores (
    id TEXT PRIMARY KEY NOT NULL,
    snapshot_sha256 TEXT NOT NULL UNIQUE,
    restored_at TEXT NOT NULL,
    source TEXT NOT NULL,
    from_version TEXT,
    to_version TEXT,
    carried_over BIGINT NOT NULL DEFAULT 0,
    sessions_revoked BIGINT NOT NULL DEFAULT 0,
    tokens_revoked BIGINT NOT NULL DEFAULT 0,
    undone TEXT NOT NULL DEFAULT '[]',
    dismissed_at TEXT
);

-- Audit rows re-appended by a restore. audit_events stays untouched (append-only); this marks
-- which of its rows were carried over and by which restore.
CREATE TABLE update_carried_audit (
    audit_id TEXT PRIMARY KEY NOT NULL,
    restore_id TEXT NOT NULL REFERENCES update_db_restores (id) ON DELETE CASCADE
);

CREATE INDEX update_carried_audit_restore ON update_carried_audit (restore_id);

-- The last restore each host was told about in its session welcome, so Woven replays the
-- journal results the server may have lost exactly once per restore.
CREATE TABLE woven_restore_notices (
    host_id TEXT PRIMARY KEY NOT NULL,
    restore_id TEXT NOT NULL
);
