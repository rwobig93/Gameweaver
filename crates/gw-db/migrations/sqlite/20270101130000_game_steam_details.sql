-- The texts Steam has for the description, developers, publishers and genres of a game, next to
-- those of its entry in game_catalog.applied_info. A game shows the one or the other, and a text
-- that is neither was written here and stays. fetched_at is null until Steam answered. The next
-- question is due at next_attempt_at.
CREATE TABLE game_steam_details (
    game_id TEXT PRIMARY KEY NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    steam_app_id BIGINT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    developers TEXT NOT NULL DEFAULT '[]',
    publishers TEXT NOT NULL DEFAULT '[]',
    genres TEXT NOT NULL DEFAULT '[]',
    fetched_at TEXT,
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    next_attempt_at TEXT NOT NULL DEFAULT ''
);

-- Until now nothing said whether a text came from Steam or from a person. The audit trail tells,
-- and where it does not, the text counts as written by a person:
--   whole    an event from before the game is still there, so retention removed nothing about it,
--            and nobody made the game by hand or imported a file since, which names no games
--   the rest the fields that no change of the game names; a change that does not say what it
--            changed, as releases before 0.3.0 wrote it, may have been any of them
CREATE TABLE untouched_texts AS
WITH whole AS (
    SELECT g.id FROM games g
    WHERE EXISTS (SELECT 1 FROM audit_events a WHERE a.at <= g.created_at)
      AND NOT EXISTS (
          SELECT 1 FROM audit_events a
          WHERE a.target_type = 'game' AND a.target_id = g.id AND a.action = 'game.create'
      )
      AND NOT EXISTS (
          SELECT 1 FROM audit_events a
          WHERE a.action IN ('catalog.import', 'catalogue.import', 'portable.import')
            AND a.actor_type <> 'system' AND a.at >= g.created_at
      )
),
changes AS (
    SELECT a.target_id AS game_id, a.summary,
        a.summary LIKE 'saved game %'
        OR a.summary LIKE 'uploaded the cover image of %'
        OR a.summary LIKE 'uploaded the header image of %'
        OR a.summary LIKE 'removed the cover image set for %'
        OR a.summary LIKE 'removed the header image set for %'
        OR (a.summary LIKE 'changed % of game %' AND (
            a.summary LIKE 'changed name%'
            OR a.summary LIKE 'changed slug%'
            OR a.summary LIKE 'changed description%'
            OR a.summary LIKE 'changed Steam app ids%'
            OR a.summary LIKE 'changed supported systems%'
            OR a.summary LIKE 'changed cover image%'
            OR a.summary LIKE 'changed header image%'
            OR a.summary LIKE 'changed store page%'
            OR a.summary LIKE 'changed developers%'
            OR a.summary LIKE 'changed publishers%'
            OR a.summary LIKE 'changed genres%'
        )) AS names_fields
    FROM audit_events a
    WHERE a.target_type = 'game' AND a.action = 'game.update'
)
SELECT w.id AS game_id,
    NOT EXISTS (
        SELECT 1 FROM changes x WHERE x.game_id = w.id
          AND (NOT x.names_fields OR x.summary LIKE '%description%')
    ) AS description,
    NOT EXISTS (
        SELECT 1 FROM changes x WHERE x.game_id = w.id
          AND (NOT x.names_fields OR x.summary LIKE '%developers%')
    ) AS developers,
    NOT EXISTS (
        SELECT 1 FROM changes x WHERE x.game_id = w.id
          AND (NOT x.names_fields OR x.summary LIKE '%publishers%')
    ) AS publishers,
    NOT EXISTS (
        SELECT 1 FROM changes x WHERE x.game_id = w.id
          AND (NOT x.names_fields OR x.summary LIKE '%genres%')
    ) AS genres
FROM whole w;

-- Texts that nobody wrote here and that the entry does not have came from Steam.
INSERT INTO game_steam_details (
    game_id, steam_app_id, description, developers, publishers, genres
)
SELECT g.id, g.steam_app_id,
    CASE WHEN u.description AND g.description IS DISTINCT FROM
        CASE WHEN json_valid(c.applied_info) THEN json_extract(c.applied_info, '$.description') END
        THEN g.description ELSE '' END,
    CASE WHEN u.developers AND m.developers IS DISTINCT FROM
        CASE WHEN json_valid(c.applied_info) THEN json_extract(c.applied_info, '$.developers') END
        THEN m.developers ELSE '[]' END,
    CASE WHEN u.publishers AND m.publishers IS DISTINCT FROM
        CASE WHEN json_valid(c.applied_info) THEN json_extract(c.applied_info, '$.publishers') END
        THEN m.publishers ELSE '[]' END,
    CASE WHEN u.genres AND m.genres IS DISTINCT FROM
        CASE WHEN json_valid(c.applied_info) THEN json_extract(c.applied_info, '$.genres') END
        THEN m.genres ELSE '[]' END
FROM games g
JOIN game_metadata m ON m.game_id = g.id
JOIN untouched_texts u ON u.game_id = g.id
LEFT JOIN game_catalog c ON c.game_id = g.id
WHERE g.steam_app_id IS NOT NULL AND g.managed_by <> 'upstream';

-- Those of a game that follows an upstream catalog came from there, which was not recorded.
INSERT INTO game_catalog (game_id, applied_info)
SELECT g.id, json_object(
    'description', CASE WHEN u.description THEN g.description ELSE '' END,
    'developers', CASE WHEN u.developers THEN m.developers ELSE '[]' END,
    'publishers', CASE WHEN u.publishers THEN m.publishers ELSE '[]' END,
    'genres', CASE WHEN u.genres THEN m.genres ELSE '[]' END
)
FROM games g
JOIN game_metadata m ON m.game_id = g.id
JOIN untouched_texts u ON u.game_id = g.id
WHERE g.managed_by = 'upstream'
ON CONFLICT (game_id) DO NOTHING;

DROP TABLE untouched_texts;
