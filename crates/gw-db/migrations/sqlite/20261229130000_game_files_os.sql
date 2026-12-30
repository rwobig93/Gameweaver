-- A file may be for the hosts of one operating system only; empty means every host. The current
-- file is then one per system.
ALTER TABLE game_files ADD COLUMN os TEXT NOT NULL DEFAULT '' CHECK (os IN ('', 'windows', 'linux'));
DROP INDEX game_files_current;
CREATE UNIQUE INDEX game_files_current ON game_files (game_id, os) WHERE is_current;
