-- Game files may be xz-compressed tar archives.
ALTER TABLE game_files DROP CONSTRAINT game_files_format_check;
ALTER TABLE game_files ADD CONSTRAINT game_files_format_check
    CHECK (format IN ('binary', 'zip', 'tar_gz', 'tar_xz'));
