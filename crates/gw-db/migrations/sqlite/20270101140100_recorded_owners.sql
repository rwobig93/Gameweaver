-- A transfer used to move the owner grant first and the owner column in a statement of its own,
-- so one that broke off in between left the column with the account before. The grant decides who
-- may do what and is the newer of the two. Rows without an owner grant stay as they are, because
-- a column alone must not give anybody access.
UPDATE game_servers
SET owner_id = (
    SELECT g.user_id FROM grants g
    WHERE g.scope_type = 'server' AND g.scope_id = game_servers.id AND g.owner
)
WHERE EXISTS (
    SELECT 1 FROM grants g
    WHERE g.scope_type = 'server' AND g.scope_id = game_servers.id AND g.owner
        AND (game_servers.owner_id IS NULL OR game_servers.owner_id <> g.user_id)
);

UPDATE hosts
SET owner_id = (
    SELECT g.user_id FROM grants g
    WHERE g.scope_type = 'host' AND g.scope_id = hosts.id AND g.owner
)
WHERE EXISTS (
    SELECT 1 FROM grants g
    WHERE g.scope_type = 'host' AND g.scope_id = hosts.id AND g.owner
        AND (hosts.owner_id IS NULL OR hosts.owner_id <> g.user_id)
);
