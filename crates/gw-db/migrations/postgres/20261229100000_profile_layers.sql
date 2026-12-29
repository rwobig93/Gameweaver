-- Who manages a game's default profile. Existing games stay with this instance. A managed game
-- names the entry it follows, and one entry has at most one game.
ALTER TABLE games ADD COLUMN managed_by TEXT NOT NULL DEFAULT 'local'
    CHECK (managed_by IN ('local', 'catalog', 'upstream'));
ALTER TABLE games ADD COLUMN catalog_entry_id TEXT
    CHECK ((catalog_entry_id IS NULL) = (managed_by = 'local'));
CREATE UNIQUE INDEX games_catalog_entry ON games (managed_by, catalog_entry_id)
    WHERE catalog_entry_id IS NOT NULL;
-- Someone unlinked the game, so no import may start to manage it again on its own.
ALTER TABLE games ADD COLUMN unlinked BOOLEAN NOT NULL DEFAULT FALSE;

-- Hash of the launch, path, stop, readiness and query patches in the definition the host holds, and
-- of the one last handed to it with the command that carries it. Empty means none, which is what
-- every existing server has. The paths of the same definitions are JSON lists; null means that
-- they were never recorded.
ALTER TABLE game_servers ADD COLUMN host_profile_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_profile_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_profile_command_id TEXT;
ALTER TABLE game_servers ADD COLUMN host_profile_paths TEXT;
ALTER TABLE game_servers ADD COLUMN sent_profile_paths TEXT;
CREATE INDEX game_servers_sent_profile ON game_servers (sent_profile_command_id)
    WHERE sent_profile_command_id IS NOT NULL;

-- Whether the host got this server's configuration files or launch values at least once. A start
-- sends both first, so a server that ran has them. One without a trace of either starts as
-- before, and only a later change of how it starts asks for an update.
ALTER TABLE game_servers ADD COLUMN host_configured BOOLEAN NOT NULL DEFAULT FALSE;
UPDATE game_servers SET host_configured = TRUE
WHERE actual_state IN ('starting', 'running', 'stopping', 'crashed')
    OR EXISTS (
        SELECT 1 FROM commands
        WHERE commands.server_id = game_servers.id
            AND commands.state = 'succeeded'
            AND commands.kind IN (
                'config_apply', 'launch_values_set', 'server_start', 'server_restart'
            )
    );
