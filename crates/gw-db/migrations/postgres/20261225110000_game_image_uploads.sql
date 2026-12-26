-- Images an admin uploaded for a game, at most one per game and kind, re-encoded like every other
-- game image. They cannot be fetched again, so unlike the copies in game_images they are kept in
-- the database, where backups include them. A game with an upload has no link of the same kind in
-- games.cover_image_url or games.header_image_url. bytes comes last, so reading the other
-- columns never loads it.
CREATE TABLE game_image_uploads (
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('cover', 'header')),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    uploaded_at TEXT NOT NULL,
    bytes BYTEA NOT NULL CHECK (length(bytes) BETWEEN 1 AND 4194304),
    PRIMARY KEY (game_id, kind)
);
