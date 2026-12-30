-- Where the license agreement of a game is published that a user accepts for each server. The row
-- stays when the game stops following its catalog entry.
CREATE TABLE game_licenses (
    game_id TEXT PRIMARY KEY REFERENCES games (id) ON DELETE CASCADE,
    url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 2048)
);
