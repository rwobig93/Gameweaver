-- Local accounts. username and email are stored case-folded; display_name keeps the casing
-- the user chose. is_admin marks holders of the built-in Admin role.
CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL UNIQUE,
    email TEXT UNIQUE,
    email_verified_at TEXT,
    display_name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('user', 'service')),
    is_admin BOOLEAN NOT NULL DEFAULT FALSE,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK ((kind = 'user' AND email IS NOT NULL) OR (kind = 'service' AND email IS NULL))
);

-- Browser sessions. Only the SHA-256 of the session id is stored.
CREATE TABLE sessions (
    id_hash BYTEA PRIMARY KEY NOT NULL CHECK (length(id_hash) = 32),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    absolute_expiry TEXT NOT NULL,
    ip TEXT,
    user_agent TEXT,
    mfa_satisfied BOOLEAN NOT NULL DEFAULT FALSE,
    mfa_enrollment_required BOOLEAN NOT NULL DEFAULT FALSE,
    mfa_verified_at TEXT
);

CREATE INDEX sessions_user_id ON sessions (user_id);
CREATE INDEX sessions_absolute_expiry ON sessions (absolute_expiry);

-- One-time password reset tokens, stored as SHA-256.
CREATE TABLE password_reset_tokens (
    token_hash BYTEA PRIMARY KEY NOT NULL CHECK (length(token_hash) = 32),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX password_reset_tokens_user_id ON password_reset_tokens (user_id);

-- First-run setup claim; the singleton key makes every concurrent setup but one fail.
CREATE TABLE setup_claim (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    user_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    claimed_at TEXT NOT NULL
);
