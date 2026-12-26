-- The Steam sync works from a list the server ships, so the Web API key has no use any more: remove
-- the setting and its sealed value. The settings row references the secret, so it goes first.
CREATE TABLE retired_steam_secret AS
SELECT secret_id FROM settings WHERE key = 'steam.web_api_key' AND secret_id IS NOT NULL;
DELETE FROM settings WHERE key = 'steam.web_api_key';
DELETE FROM secrets WHERE id IN (SELECT secret_id FROM retired_steam_secret);
DROP TABLE retired_steam_secret;

-- These rows judge apps by the old search through every Steam app, for example a listed server as
-- none. The next sync records its own.
DELETE FROM steam_import_failures;
