-- Per-account interface preferences (a validated JSON document) and the re-encoded avatar.
-- Both rows go with their account.
CREATE TABLE user_preferences (
    user_id TEXT PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    data TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE user_avatars (
    user_id TEXT PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    content_type TEXT NOT NULL,
    bytes BYTEA NOT NULL,
    etag TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
