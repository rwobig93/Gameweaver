-- Launch steps that are down while the primary step runs, as step keys joined by commas in
-- start order, as Woven last reported them. Empty when every step runs.
ALTER TABLE game_servers ADD COLUMN degraded_steps TEXT NOT NULL DEFAULT '';
