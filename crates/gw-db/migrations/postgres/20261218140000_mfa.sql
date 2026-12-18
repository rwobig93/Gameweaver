-- TOTP second factors, one per account. enabled_at stays NULL until the first code confirms
-- the enrollment. The secret is sealed in `secrets`; last_used_step is the newest accepted
-- 30-second time step, so each code is accepted once.
CREATE TABLE user_mfa (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    totp_secret_id TEXT NOT NULL UNIQUE REFERENCES secrets (id) ON DELETE RESTRICT,
    enabled_at TEXT,
    last_used_step BIGINT,
    created_at TEXT NOT NULL
);

-- The sealed secret leaves with its row, also when the account itself is deleted.
CREATE FUNCTION user_mfa_drop_secret() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM secrets WHERE id = OLD.totp_secret_id;
    RETURN OLD;
END;
$$;

CREATE TRIGGER user_mfa_drop_secret AFTER DELETE ON user_mfa
    FOR EACH ROW EXECUTE FUNCTION user_mfa_drop_secret();

-- One-time recovery codes, stored as SHA-256 only.
CREATE TABLE recovery_codes (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    code_hash BYTEA NOT NULL CHECK (length(code_hash) = 32),
    used_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX recovery_codes_user_id ON recovery_codes (user_id);
