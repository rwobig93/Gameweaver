-- Steam accounts users store for SteamCMD logins. The password is sealed in `secrets` and
-- never leaves the server except to the Woven host running an install for a server of the
-- account's owner. Only the owner reads or changes an account; administrators list and
-- delete.
CREATE TABLE steam_accounts (
    id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 64),
    username TEXT NOT NULL CHECK (length(username) BETWEEN 1 AND 64),
    password_secret_id TEXT NOT NULL UNIQUE REFERENCES secrets (id) ON DELETE RESTRICT,
    guard_mode TEXT NOT NULL CHECK (guard_mode IN ('none', 'email', 'mobile')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX steam_accounts_owner_id ON steam_accounts (owner_id);

-- The sealed password leaves with its row, also when the owner is deleted.
CREATE FUNCTION steam_accounts_drop_secret() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM secrets WHERE id = OLD.password_secret_id;
    RETURN OLD;
END;
$$;

CREATE TRIGGER steam_accounts_drop_secret AFTER DELETE ON steam_accounts
    FOR EACH ROW EXECUTE FUNCTION steam_accounts_drop_secret();

-- The Steam account a game server installs with; no row means an anonymous login. A deleted
-- account or server takes its selection with it.
CREATE TABLE server_steam_accounts (
    server_id TEXT PRIMARY KEY NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    steam_account_id TEXT NOT NULL REFERENCES steam_accounts (id) ON DELETE CASCADE
);

CREATE INDEX server_steam_accounts_account ON server_steam_accounts (steam_account_id);
