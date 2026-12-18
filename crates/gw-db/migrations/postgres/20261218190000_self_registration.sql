-- Accounts that registered themselves and have not confirmed their email address yet. An
-- account listed here cannot sign in; the row is deleted when the address is confirmed, and
-- accounts still listed after 24 hours are removed with everything that belongs to them.
CREATE TABLE pending_registrations (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL
);

CREATE INDEX pending_registrations_created_at ON pending_registrations (created_at);
