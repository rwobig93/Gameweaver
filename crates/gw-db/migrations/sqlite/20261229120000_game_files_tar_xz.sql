-- Game files may be xz-compressed tar archives. SQLite changes a check only with a new table.
-- Dropping the old one deletes its rows, which empties mods.file_id, so that is kept aside.
CREATE TABLE game_files_new (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 128),
    filename TEXT NOT NULL CHECK (length(filename) BETWEEN 1 AND 255),
    format TEXT NOT NULL CHECK (format IN ('binary', 'zip', 'tar_gz', 'tar_xz')),
    size BIGINT NOT NULL CHECK (size >= 0),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    storage_path TEXT NOT NULL CHECK (length(storage_path) BETWEEN 1 AND 255),
    uploaded_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    is_current BOOLEAN NOT NULL DEFAULT FALSE,
    notes TEXT NOT NULL DEFAULT '' CHECK (length(notes) <= 2000)
);
INSERT INTO game_files_new (id, game_id, version, filename, format, size, sha256, storage_path,
        uploaded_by, created_at, is_current, notes)
    SELECT id, game_id, version, filename, format, size, sha256, storage_path,
        uploaded_by, created_at, is_current, notes
    FROM game_files;
CREATE TABLE mod_files AS SELECT id, file_id FROM mods WHERE file_id IS NOT NULL;

DROP TABLE game_files;
ALTER TABLE game_files_new RENAME TO game_files;
CREATE INDEX game_files_game ON game_files (game_id, created_at);
CREATE UNIQUE INDEX game_files_current ON game_files (game_id) WHERE is_current;

UPDATE mods SET file_id = (SELECT file_id FROM mod_files WHERE mod_files.id = mods.id)
    WHERE id IN (SELECT id FROM mod_files);
DROP TABLE mod_files;
