-- Installs that wait for the file of their game. The command stays `queued` and is not handed out
-- while its row is here. The row goes only when the install goes on or the command ends or is
-- deleted: nothing else may remove it, so the server and the game are no foreign keys.
CREATE TABLE install_waits (
    command_id TEXT PRIMARY KEY NOT NULL REFERENCES commands (id) ON DELETE CASCADE,
    server_id TEXT NOT NULL UNIQUE,
    game_id TEXT NOT NULL,
    os TEXT NOT NULL CHECK (os IN ('windows', 'linux')),
    has_file BOOLEAN NOT NULL,
    wait_until TEXT NOT NULL,
    outcome TEXT CHECK (outcome IS NULL OR outcome IN ('done', 'failed')),
    created_at TEXT NOT NULL
);

CREATE INDEX install_waits_game_id ON install_waits (game_id);
