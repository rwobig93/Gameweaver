-- Idempotency keys of server creation: the result of a create, kept for a short window so a
-- repeated request with the same key answers with the first result. The row goes with the
-- server it created and with the account that sent it.
CREATE TABLE idempotency_keys (
    actor_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    server_id TEXT NOT NULL REFERENCES game_servers (id) ON DELETE CASCADE,
    activity_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (actor_id, key)
);

CREATE INDEX idempotency_keys_created_at ON idempotency_keys (created_at);
