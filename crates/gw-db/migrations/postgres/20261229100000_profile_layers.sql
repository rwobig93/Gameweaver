-- Who manages a game's default profile. Existing games stay with this instance. A managed game
-- names the entry it follows, and one entry has at most one game.
ALTER TABLE games ADD COLUMN managed_by TEXT NOT NULL DEFAULT 'local'
    CHECK (managed_by IN ('local', 'catalog', 'upstream'));
ALTER TABLE games ADD COLUMN catalog_entry_id TEXT
    CHECK ((catalog_entry_id IS NULL) = (managed_by = 'local'));
CREATE UNIQUE INDEX games_catalog_entry ON games (managed_by, catalog_entry_id)
    WHERE catalog_entry_id IS NOT NULL;

-- Hash of the launch, path, stop, readiness and query patches in the definition the host holds, and
-- of the one last handed to it with the command that carries it. Empty means none, which is what
-- every existing server has.
ALTER TABLE game_servers ADD COLUMN host_profile_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_profile_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_profile_command_id TEXT;
CREATE INDEX game_servers_sent_profile ON game_servers (sent_profile_command_id)
    WHERE sent_profile_command_id IS NOT NULL;

-- Whether the host got this server's configuration files and launch values at least once.
ALTER TABLE game_servers ADD COLUMN host_configured BOOLEAN NOT NULL DEFAULT FALSE;
UPDATE game_servers SET host_configured = TRUE
WHERE actual_state NOT IN ('not_installed', 'installing');
