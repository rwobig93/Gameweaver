-- Woven state that an update rollback may snapshot and restore. Runtime identity, launch
-- secrets and the command journal live in runtime.db instead.

CREATE TABLE servers (
    server_id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL,
    install_dir TEXT NOT NULL,
    desired_state TEXT NOT NULL,
    actual_state TEXT NOT NULL,
    build_version TEXT,
    definition_json TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

-- Messages waiting for the server connection, drained in id order. class is result, event
-- or metric; metrics are dropped first when the cap is reached, results never. A result in
-- envelope_json has the outcome succeeded, failed or canceled.
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    class TEXT NOT NULL,
    envelope_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX outbox_class_id ON outbox (class, id);

CREATE TABLE local_secrets (
    name TEXT PRIMARY KEY NOT NULL,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
