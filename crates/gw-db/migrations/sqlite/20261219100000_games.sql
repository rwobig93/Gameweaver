-- The game catalogue. A game is installed from Steam (steam_server_app_id names the dedicated
-- server) or from files the owner supplies (manual). default_profile_id names the default
-- profile; its foreign key is declared with the profiles table. Image columns hold https URLs only; the
-- API checks the host against ui.allowed_image_hosts.
CREATE TABLE games (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    slug TEXT NOT NULL UNIQUE CHECK (length(slug) BETWEEN 1 AND 64),
    description TEXT NOT NULL DEFAULT '' CHECK (length(description) <= 4000),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('steam', 'manual')),
    steam_app_id BIGINT CHECK (steam_app_id IS NULL OR steam_app_id > 0),
    steam_server_app_id BIGINT CHECK (steam_server_app_id IS NULL OR steam_server_app_id > 0),
    supports_windows BOOLEAN NOT NULL DEFAULT FALSE,
    supports_linux BOOLEAN NOT NULL DEFAULT FALSE,
    latest_version TEXT NOT NULL DEFAULT '' CHECK (length(latest_version) <= 128),
    latest_version_checked_at TEXT,
    default_profile_id TEXT REFERENCES profiles (id) ON DELETE SET NULL,
    cover_image_url TEXT NOT NULL DEFAULT '' CHECK (length(cover_image_url) <= 512),
    header_image_url TEXT NOT NULL DEFAULT '' CHECK (length(header_image_url) <= 512),
    store_url TEXT NOT NULL DEFAULT '' CHECK (length(store_url) <= 512),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (source_kind <> 'steam' OR steam_server_app_id IS NOT NULL)
);

CREATE INDEX games_source_kind ON games (source_kind);
CREATE INDEX games_steam_server_app_id ON games (steam_server_app_id);

-- Developers, publishers and genres are JSON arrays of text; one row per game.
CREATE TABLE game_metadata (
    game_id TEXT PRIMARY KEY NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    developers TEXT NOT NULL DEFAULT '[]' CHECK (length(developers) <= 4000),
    publishers TEXT NOT NULL DEFAULT '[]' CHECK (length(publishers) <= 4000),
    genres TEXT NOT NULL DEFAULT '[]' CHECK (length(genres) <= 4000)
);

-- Versions a game was seen at, newest detection last. At most one row per game is current.
CREATE TABLE game_versions (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 128),
    build_id TEXT NOT NULL DEFAULT '' CHECK (length(build_id) <= 64),
    detected_at TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('steam', 'manual_url', 'manual_upload', 'manual')),
    notes TEXT NOT NULL DEFAULT '' CHECK (length(notes) <= 2000),
    is_current BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE INDEX game_versions_game ON game_versions (game_id, detected_at);
CREATE UNIQUE INDEX game_versions_current ON game_versions (game_id) WHERE is_current;
