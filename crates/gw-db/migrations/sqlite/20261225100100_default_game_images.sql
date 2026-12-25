-- The Steam sync used to store its image links in the columns that now mean "set by an admin".
-- A link on a Steam image host below /apps/<the game's own app id>/ came from the sync: clear it so
-- the game follows the Steam default.
UPDATE games SET cover_image_url = ''
WHERE steam_app_id IS NOT NULL
  AND cover_image_url LIKE '%/apps/' || CAST(steam_app_id AS TEXT) || '/%'
  AND (cover_image_url LIKE 'https://cdn.cloudflare.steamstatic.com/%'
    OR cover_image_url LIKE 'https://shared.cloudflare.steamstatic.com/%'
    OR cover_image_url LIKE 'https://cdn.akamai.steamstatic.com/%'
    OR cover_image_url LIKE 'https://shared.akamai.steamstatic.com/%'
    OR cover_image_url LIKE 'https://cdn.fastly.steamstatic.com/%'
    OR cover_image_url LIKE 'https://shared.fastly.steamstatic.com/%');
UPDATE games SET header_image_url = ''
WHERE steam_app_id IS NOT NULL
  AND header_image_url LIKE '%/apps/' || CAST(steam_app_id AS TEXT) || '/%'
  AND (header_image_url LIKE 'https://cdn.cloudflare.steamstatic.com/%'
    OR header_image_url LIKE 'https://shared.cloudflare.steamstatic.com/%'
    OR header_image_url LIKE 'https://cdn.akamai.steamstatic.com/%'
    OR header_image_url LIKE 'https://shared.akamai.steamstatic.com/%'
    OR header_image_url LIKE 'https://cdn.fastly.steamstatic.com/%'
    OR header_image_url LIKE 'https://shared.fastly.steamstatic.com/%');
