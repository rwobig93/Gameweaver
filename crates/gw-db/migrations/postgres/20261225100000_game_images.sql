-- The server's own copies of game art, one row per game, kind and source: `steam` is the default
-- from Steam, `custom` the copy of the link an admin set in games.cover_image_url or
-- games.header_image_url. origin is what the copy was made for (app:<id>, server:<id> or the
-- link); a row whose origin no longer matches the game is ignored and removed. The files are
-- named by sha256 under the data directory; an empty sha256 means there is no copy yet and the
-- next attempt is due at next_attempt_at.
CREATE TABLE game_images (
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('cover', 'header')),
    source TEXT NOT NULL CHECK (source IN ('steam', 'custom')),
    origin TEXT NOT NULL CHECK (length(origin) BETWEEN 1 AND 512),
    remote_url TEXT NOT NULL DEFAULT '' CHECK (length(remote_url) <= 1024),
    sha256 TEXT NOT NULL DEFAULT '' CHECK (length(sha256) IN (0, 64)),
    size_bytes BIGINT NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    fetched_at TEXT,
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    next_attempt_at TEXT NOT NULL,
    PRIMARY KEY (game_id, kind, source)
);
