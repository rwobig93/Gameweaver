-- Player and memory limits of a game server, pushed to its host as launch values. Null means
-- not set; memory is in megabytes.
ALTER TABLE game_servers ADD COLUMN max_players BIGINT CHECK (max_players IS NULL OR max_players BETWEEN 1 AND 100000);
ALTER TABLE game_servers ADD COLUMN memory_min_mb BIGINT CHECK (memory_min_mb IS NULL OR memory_min_mb BETWEEN 64 AND 1048576);
ALTER TABLE game_servers ADD COLUMN memory_max_mb BIGINT CHECK (memory_max_mb IS NULL OR memory_max_mb BETWEEN 64 AND 1048576);
