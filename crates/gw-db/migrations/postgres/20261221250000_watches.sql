-- Accounts that want notifications about a server or a host. Owners are always notified and
-- need no row.
CREATE TABLE server_watches (
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY (server_id, user_id)
);

CREATE INDEX server_watches_user_id ON server_watches (user_id);

CREATE TABLE host_watches (
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY (host_id, user_id)
);

CREATE INDEX host_watches_user_id ON host_watches (user_id);
