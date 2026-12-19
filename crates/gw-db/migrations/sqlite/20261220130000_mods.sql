-- Mods of the games. A workshop mod is a Steam Workshop item (external_id is its published
-- file id, latest_version its time_updated); a manual mod is named after a file of the game
-- (external_id is the file name, file_id the newest file of that name, latest_version its
-- version).
CREATE TABLE mods (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('workshop', 'manual', 'modrinth')),
    external_id TEXT NOT NULL CHECK (length(external_id) BETWEEN 1 AND 255),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
    latest_version TEXT NOT NULL DEFAULT '' CHECK (length(latest_version) <= 128),
    latest_checked_at TEXT,
    file_id TEXT REFERENCES game_files (id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX mods_game_source_external ON mods (game_id, source, external_id);

-- The mods of a game server. state follows the last mod command (command_id): installing,
-- installed, failed or uninstalling; installed_version is what the host reported.
CREATE TABLE server_mods (
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    mod_id TEXT NOT NULL REFERENCES mods (id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('installing', 'installed', 'failed', 'uninstalling')),
    installed_version TEXT NOT NULL DEFAULT '' CHECK (length(installed_version) <= 128),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    load_order BIGINT NOT NULL DEFAULT 0,
    command_id TEXT,
    last_error TEXT NOT NULL DEFAULT '' CHECK (length(last_error) <= 500),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (server_id, mod_id)
);

CREATE INDEX server_mods_mod ON server_mods (mod_id);
CREATE INDEX server_mods_command ON server_mods (command_id);
