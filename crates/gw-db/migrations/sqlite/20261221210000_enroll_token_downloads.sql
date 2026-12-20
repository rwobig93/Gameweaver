-- Install downloads admitted per enrollment token. Downloading the Woven installers from the
-- server checks the token without consuming it; this count caps how often one token may be
-- used that way. Rows go with their token, so the cleanup of expired tokens removes them.
CREATE TABLE enroll_token_downloads (
    token_id TEXT PRIMARY KEY NOT NULL REFERENCES enroll_tokens (id) ON DELETE CASCADE,
    attempts INTEGER NOT NULL CHECK (attempts >= 0),
    last_attempt_at TEXT NOT NULL
);
