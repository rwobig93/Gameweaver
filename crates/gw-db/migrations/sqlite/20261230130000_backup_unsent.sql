-- Save commands before a backup that did not reach the running game, as a JSON array: the archive
-- may lack what the game had not saved yet.
ALTER TABLE backups ADD COLUMN unsent_json TEXT NOT NULL DEFAULT '[]';
