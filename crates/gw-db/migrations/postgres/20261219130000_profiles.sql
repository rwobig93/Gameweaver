-- Profiles: a game's default definition (one per game), shared overlays that servers inherit
-- from, and per-server override overlays. definition_json holds a game definition for the
-- default kind and a profile overlay for the others; the API validates it on every write.
-- version is the optimistic concurrency counter, bumped by every update. origin and
-- review_required mark profiles converted from an original GameWeaver export until someone
-- with the edit right has reviewed them.
CREATE TABLE profiles (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('default', 'shared', 'server')),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    owner_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    allow_auto_delete BOOLEAN NOT NULL DEFAULT FALSE,
    origin TEXT NOT NULL DEFAULT 'native' CHECK (origin IN ('native', 'legacy')),
    review_required BOOLEAN NOT NULL DEFAULT FALSE,
    definition_json TEXT NOT NULL,
    schema_version BIGINT NOT NULL CHECK (schema_version >= 1),
    version BIGINT NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (NOT allow_auto_delete OR kind = 'shared')
);

CREATE UNIQUE INDEX profiles_one_default ON profiles (game_id) WHERE kind = 'default';
CREATE INDEX profiles_game_kind ON profiles (game_id, kind);
CREATE INDEX profiles_owner_id ON profiles (owner_id);
CREATE INDEX profiles_auto_delete ON profiles (updated_at) WHERE kind = 'shared' AND allow_auto_delete;

-- games.default_profile_id is the game's default profile; the profile table did not exist when
-- games was created.
ALTER TABLE games ADD CONSTRAINT games_default_profile_fk
    FOREIGN KEY (default_profile_id) REFERENCES profiles (id) ON DELETE SET NULL;
