-- API tokens for scripts and service accounts. id is the public lookup id embedded in the
-- token (gw_<id>_<secret>); only the SHA-256 of the whole token is stored. Revoked and
-- expired rows stay for listing and audit.
CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 8),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    token_hash BYTEA NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    last_used_at TEXT,
    last_used_ip TEXT,
    revoked_at TEXT
);

CREATE INDEX api_tokens_user_id ON api_tokens (user_id);

-- The verbs a token may use; its effective permissions are these intersected with the
-- owner's current grants.
CREATE TABLE api_token_scopes (
    token_id TEXT NOT NULL REFERENCES api_tokens (id) ON DELETE CASCADE,
    verb TEXT NOT NULL CHECK (length(verb) BETWEEN 1 AND 128),
    PRIMARY KEY (token_id, verb)
);
