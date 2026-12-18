-- Outbound email queue. A worker sends queued rows with retries and backoff. Values a message
-- needs only at send time, such as a one-time token, are sealed in `secrets` and referenced by
-- `secret_id`; the reference and the secret are removed once the message is sent or has
-- finally failed. Timestamps are fixed-width RFC 3339 UTC text.
CREATE TABLE email_outbox (
    id TEXT PRIMARY KEY NOT NULL,
    to_address TEXT NOT NULL CHECK (length(to_address) BETWEEN 3 AND 320),
    template TEXT NOT NULL CHECK (length(template) BETWEEN 1 AND 64),
    payload_json TEXT NOT NULL CHECK (length(payload_json) <= 16384),
    secret_id TEXT REFERENCES secrets (id) ON DELETE SET NULL,
    status TEXT NOT NULL CHECK (status IN ('queued', 'sent', 'failed')),
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TEXT NOT NULL,
    last_error TEXT CHECK (last_error IS NULL OR length(last_error) <= 500),
    created_at TEXT NOT NULL,
    sent_at TEXT
);

CREATE INDEX email_outbox_due ON email_outbox (status, next_attempt_at);
CREATE INDEX email_outbox_created_at ON email_outbox (created_at);

-- What the SMTP check has proven about the current configuration: one row per level
-- (`validated`, `verified`). The sealed secret holds a digest of the whole SMTP configuration
-- including the password, so a changed setting no longer matches and the status falls back
-- on its own, without the digest exposing the password to someone who reads the database.
CREATE TABLE email_status (
    kind TEXT PRIMARY KEY NOT NULL CHECK (kind IN ('validated', 'verified')),
    secret_id TEXT NOT NULL REFERENCES secrets (id) ON DELETE RESTRICT,
    at TEXT NOT NULL
);
