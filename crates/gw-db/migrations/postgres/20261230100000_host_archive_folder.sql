-- The folder of the archive that the files of a manual server come from: of the files on the
-- host, of the definition last handed over, and of the files kept for a rollback. Empty stands for
-- the whole archive, which is right for every server so far.
ALTER TABLE game_servers ADD COLUMN host_archive_folder TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_archive_folder TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN previous_archive_folder TEXT NOT NULL DEFAULT '';
