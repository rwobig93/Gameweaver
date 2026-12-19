-- Files of manual games. storage_path is relative to the data directory and built by the
-- server from the game and file ids only; the upload's file name is metadata. At most one
-- file per game is current.
CREATE TABLE game_files (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 128),
    filename TEXT NOT NULL CHECK (length(filename) BETWEEN 1 AND 255),
    format TEXT NOT NULL CHECK (format IN ('binary', 'zip', 'tar_gz')),
    size BIGINT NOT NULL CHECK (size >= 0),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    storage_path TEXT NOT NULL CHECK (length(storage_path) BETWEEN 1 AND 255),
    uploaded_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    is_current BOOLEAN NOT NULL DEFAULT FALSE,
    notes TEXT NOT NULL DEFAULT '' CHECK (length(notes) <= 2000)
);

CREATE INDEX game_files_game ON game_files (game_id, created_at);
CREATE UNIQUE INDEX game_files_current ON game_files (game_id) WHERE is_current;

-- How a manual game's upstream version is looked up. config_json holds the URL and selectors
-- (validated by the API); allowed_download_hosts is a JSON array of host names every request
-- and redirect hop of the check must stay within. configured_by is told about new versions.
CREATE TABLE game_version_checks (
    game_id TEXT PRIMARY KEY NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    auto_fetch BOOLEAN NOT NULL DEFAULT FALSE,
    config_json TEXT NOT NULL CHECK (length(config_json) <= 8000),
    allowed_download_hosts TEXT NOT NULL DEFAULT '[]' CHECK (length(allowed_download_hosts) <= 4000),
    configured_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    updated_at TEXT NOT NULL,
    last_checked_at TEXT,
    last_error TEXT NOT NULL DEFAULT '' CHECK (length(last_error) <= 500)
);
