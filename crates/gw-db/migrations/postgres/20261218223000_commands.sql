-- Commands the server leases to Woven hosts. Every state change is a compare-and-set on the
-- expected previous state. Secret fields of the payload are sealed in `secrets` and the
-- payload holds their ids; `command_secrets` ties them to the command so they are removed
-- with it. Timestamps are fixed-width RFC 3339 UTC text. `actor_id` is NULL for commands the
-- server issues itself.
CREATE TABLE commands (
    id TEXT PRIMARY KEY NOT NULL,
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    server_id TEXT CHECK (server_id IS NULL OR length(server_id) BETWEEN 1 AND 64),
    kind TEXT NOT NULL CHECK (length(kind) BETWEEN 1 AND 64),
    mutating BOOLEAN NOT NULL,
    payload_json TEXT NOT NULL CHECK (length(payload_json) <= 1048576),
    actor_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    target_id TEXT REFERENCES commands (id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('queued', 'dispatched', 'acked', 'running', 'succeeded', 'failed', 'cancelled', 'expired')),
    attempt BIGINT NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    max_attempts BIGINT NOT NULL CHECK (max_attempts >= 1),
    lease_until TEXT,
    expires_at TEXT,
    expect_version TEXT CHECK (expect_version IS NULL OR length(expect_version) <= 64),
    phase TEXT CHECK (phase IS NULL OR length(phase) <= 128),
    percent BIGINT CHECK (percent IS NULL OR percent BETWEEN 0 AND 100),
    message TEXT CHECK (message IS NULL OR length(message) <= 4096),
    error_code TEXT CHECK (error_code IS NULL OR length(error_code) <= 128),
    result_json TEXT CHECK (result_json IS NULL OR length(result_json) <= 1048576),
    completed_after_expiry BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    updated_at TEXT NOT NULL,
    CHECK (attempt <= max_attempts)
);

CREATE INDEX commands_host_state ON commands (host_id, state);
CREATE INDEX commands_server_id ON commands (server_id, id);
CREATE INDEX commands_state_lease ON commands (state, lease_until);
CREATE INDEX commands_actor_id ON commands (actor_id);
CREATE INDEX commands_target_id ON commands (target_id);

-- At most one mutating command per server is handed to Woven at a time; a dispatch that
-- would break this is refused by the database and the command stays queued.
CREATE UNIQUE INDEX commands_one_active_mutating ON commands (server_id)
    WHERE mutating AND state IN ('dispatched', 'acked', 'running');

-- One cancellation per command, so repeating a cancel request is a no-op.
CREATE UNIQUE INDEX commands_one_cancel ON commands (target_id) WHERE kind = 'cancel';

CREATE TABLE command_secrets (
    command_id TEXT NOT NULL REFERENCES commands (id) ON DELETE CASCADE,
    position BIGINT NOT NULL CHECK (position >= 0),
    secret_id TEXT NOT NULL REFERENCES secrets (id) ON DELETE CASCADE,
    PRIMARY KEY (command_id, position)
);

CREATE INDEX command_secrets_secret_id ON command_secrets (secret_id);

CREATE FUNCTION command_secrets_drop_secret() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM secrets WHERE id = OLD.secret_id;
    RETURN OLD;
END;
$$;

CREATE TRIGGER command_secrets_drop_secret AFTER DELETE ON command_secrets
    FOR EACH ROW EXECUTE FUNCTION command_secrets_drop_secret();
