-- Games somebody removed. No job adds them again: an entry of a catalog or of the list of Steam
-- servers counts as removed when it has the entry, the Steam server app or the slug of a row. The
-- rows of a game go when somebody adds it again.
CREATE TABLE catalog_dismissed (
    id TEXT PRIMARY KEY NOT NULL,
    entry_id TEXT,
    steam_server_app_id BIGINT,
    slug TEXT NOT NULL,
    name TEXT NOT NULL,
    dismissed_at TEXT NOT NULL,
    dismissed_by TEXT REFERENCES users (id) ON DELETE SET NULL
);
