-- Mods Woven installed into a server. files_json lists every file the install placed and
-- every directory it created, relative to the server directory; an uninstall removes exactly
-- those and nothing else. The rows go with their server.

CREATE TABLE server_mods (
    server_id TEXT NOT NULL,
    mod_id TEXT NOT NULL,
    version TEXT NOT NULL,
    files_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server_id, mod_id)
);

CREATE TRIGGER server_mods_follow_server AFTER DELETE ON servers
BEGIN
    DELETE FROM server_mods WHERE server_id = OLD.server_id;
END;
