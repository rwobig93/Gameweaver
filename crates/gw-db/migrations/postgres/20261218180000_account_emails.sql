-- One-time tokens for email address confirmation and email changes, stored as SHA-256. A
-- token is deleted when it is used, so it works once. `target_email` is the address the
-- token confirms: for `verify` the account's current address, for `change_email` the new one.
-- Password reset tokens stay in `password_reset_tokens`.
CREATE TABLE email_tokens (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK (purpose IN ('verify', 'change_email')),
    token_hash BYTEA NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    target_email TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX email_tokens_user_id ON email_tokens (user_id);
CREATE INDEX email_tokens_expires_at ON email_tokens (expires_at);

-- Pending invitations to create an account. The token is stored as SHA-256 and the row is
-- deleted when the invitation is accepted or revoked. One pending invitation per address.
CREATE TABLE invitations (
    id TEXT PRIMARY KEY NOT NULL,
    email TEXT NOT NULL UNIQUE,
    token_hash BYTEA NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    invited_by TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

-- Global roles the invited account receives when it accepts.
CREATE TABLE invitation_roles (
    invitation_id TEXT NOT NULL REFERENCES invitations (id) ON DELETE CASCADE,
    role_id TEXT NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    PRIMARY KEY (invitation_id, role_id)
);

CREATE INDEX invitation_roles_role_id ON invitation_roles (role_id);
