-- The highest publish accepted from a source of the game catalog, per signing key. A scope is a
-- source that counts as one: `official` for both public repositories, or one custom address.
CREATE TABLE catalog_trust (
    scope TEXT NOT NULL CHECK (length(scope) BETWEEN 1 AND 64),
    key_id TEXT NOT NULL CHECK (length(key_id) = 16),
    sequence BIGINT NOT NULL CHECK (sequence > 0),
    digest TEXT NOT NULL CHECK (length(digest) = 64),
    accepted_at TEXT NOT NULL,
    PRIMARY KEY (scope, key_id)
);

-- What the last runs of the catalog sync found, as one JSON document.
CREATE TABLE catalog_sync (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    state_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- The catalog entry a game last got, and the update of it that waits.
CREATE TABLE game_catalog (
    game_id TEXT PRIMARY KEY REFERENCES games (id) ON DELETE CASCADE,
    applied_digest TEXT NOT NULL DEFAULT '',
    applied_info TEXT NOT NULL DEFAULT '',
    paths_revision BIGINT NOT NULL DEFAULT 0 CHECK (paths_revision >= 0),
    min_woven_version TEXT NOT NULL DEFAULT '',
    applied_at TEXT,
    held_digest TEXT NOT NULL DEFAULT '',
    held_reason TEXT NOT NULL DEFAULT ''
        CHECK (held_reason IN ('', 'new_issues', 'missing_ports', 'paths_changed', 'refused')),
    held_details TEXT NOT NULL DEFAULT '[]',
    held_at TEXT
);

-- Hash of how the definition a host holds starts, stops and checks the game, whatever layer said
-- so. Empty means that it was never recorded, as for every existing server.
ALTER TABLE game_servers ADD COLUMN host_definition_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE game_servers ADD COLUMN sent_definition_hash TEXT NOT NULL DEFAULT '';

-- What the Woven of the host announced it can do, as a JSON list; known while it is offline too.
ALTER TABLE hosts ADD COLUMN capabilities TEXT NOT NULL DEFAULT '[]';
