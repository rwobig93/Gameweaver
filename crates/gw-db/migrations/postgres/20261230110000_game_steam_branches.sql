-- The Steam branches that servers of a game on one operating system are or were installed from,
-- with the newest build of each. A row starts with the first install, so a game that goes back to
-- the default branch is known: SteamCMD stays on a branch until it is told another one.
CREATE TABLE game_steam_branches (
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    os TEXT NOT NULL CHECK (os IN ('windows', 'linux')),
    branch TEXT NOT NULL CHECK (length(branch) BETWEEN 1 AND 64),
    build_id TEXT NOT NULL DEFAULT '' CHECK (length(build_id) <= 64),
    checked_at TEXT,
    PRIMARY KEY (game_id, os, branch)
);
