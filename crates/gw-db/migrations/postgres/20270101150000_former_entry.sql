-- The entry a game followed before somebody unlinked it. The game keeps standing for that entry,
-- whatever its slug is by then, so nothing adds a second one.
ALTER TABLE games ADD COLUMN former_managed_by TEXT
    CHECK (former_managed_by IN ('catalog', 'upstream'));
ALTER TABLE games ADD COLUMN former_entry_id TEXT
    CHECK ((former_entry_id IS NULL) = (former_managed_by IS NULL));
-- For a game that was unlinked before this column existed, the slug is the best guess: it was that
-- of the entry unless somebody changed it. Only a game of the catalog has the digest of an entry.
UPDATE games SET former_entry_id = slug, former_managed_by = CASE WHEN EXISTS (
        SELECT 1 FROM game_catalog c WHERE c.game_id = games.id AND c.applied_digest <> ''
    ) THEN 'catalog' ELSE 'upstream' END
    WHERE unlinked;
