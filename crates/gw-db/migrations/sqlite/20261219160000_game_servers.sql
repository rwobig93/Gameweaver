-- Game servers. A server runs one game on one host; its configuration is the game's default
-- profile, an optional shared profile and its own override profile (kind 'server'), in that
-- order. The owner also holds the owner grant on the server.
--
-- desired_state is what the user asked for and what Woven reconciles towards, also after a
-- host reboot; actual_state is the last state Woven reported, with its reason in state_reason.
-- Passwords are sealed rows in secrets and never stored here in plaintext.
-- version is the optimistic concurrency counter of the settings (name, profiles, flags,
-- passwords, ports, owner); runtime state reported by Woven does not bump it.
-- delete_command_id is the uninstall a deletion waits for; the row goes once it succeeds.
CREATE TABLE game_servers (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    owner_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    game_id TEXT NOT NULL REFERENCES games (id),
    override_profile_id TEXT NOT NULL UNIQUE REFERENCES profiles (id),
    shared_profile_id TEXT REFERENCES profiles (id),
    desired_state TEXT NOT NULL DEFAULT 'stopped' CHECK (desired_state IN ('running', 'stopped')),
    actual_state TEXT NOT NULL DEFAULT 'not_installed' CHECK (actual_state IN (
        'not_installed', 'installing', 'stopped', 'starting', 'running', 'stopping',
        'updating', 'crashed', 'failed'
    )),
    state_reason TEXT CHECK (state_reason IS NULL OR length(state_reason) <= 1024),
    state_changed_at TEXT,
    build_version TEXT NOT NULL DEFAULT '' CHECK (length(build_version) <= 128),
    config_hash TEXT NOT NULL DEFAULT '' CHECK (length(config_hash) <= 128),
    config_revision BIGINT NOT NULL DEFAULT 0 CHECK (config_revision >= 0),
    game_port BIGINT CHECK (game_port BETWEEN 1 AND 65535),
    peer_port BIGINT CHECK (peer_port BETWEEN 1 AND 65535),
    query_port BIGINT CHECK (query_port BETWEEN 1 AND 65535),
    rcon_port BIGINT CHECK (rcon_port BETWEEN 1 AND 65535),
    password_secret_id TEXT REFERENCES secrets (id) ON DELETE SET NULL,
    admin_password_secret_id TEXT REFERENCES secrets (id) ON DELETE SET NULL,
    rcon_password_secret_id TEXT REFERENCES secrets (id) ON DELETE SET NULL,
    is_private BOOLEAN NOT NULL DEFAULT FALSE,
    eula_accepted_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    eula_accepted_at TEXT,
    delete_requested_at TEXT,
    delete_backups BOOLEAN NOT NULL DEFAULT FALSE,
    delete_command_id TEXT,
    version BIGINT NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX game_servers_host_id ON game_servers (host_id);
CREATE INDEX game_servers_game_id ON game_servers (game_id);
CREATE INDEX game_servers_owner_id ON game_servers (owner_id);
CREATE INDEX game_servers_shared_profile_id ON game_servers (shared_profile_id);
CREATE INDEX game_servers_delete_command_id ON game_servers (delete_command_id)
    WHERE delete_command_id IS NOT NULL;

-- Servers a user marked as favourites.
CREATE TABLE favorites (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY (user_id, server_id)
);

CREATE INDEX favorites_server_id ON favorites (server_id);
