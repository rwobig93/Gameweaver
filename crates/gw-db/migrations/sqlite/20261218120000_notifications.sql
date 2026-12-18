-- In-app notifications, one row per recipient. Timestamps are fixed-width RFC 3339 UTC
-- text; ids are time-ordered, so ordering by id lists newest first. Rows older than the
-- retention period are purged by a background job.
CREATE TABLE notifications (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    level TEXT NOT NULL CHECK (level IN ('info', 'success', 'warning', 'error')),
    title TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 200),
    body TEXT NOT NULL DEFAULT '' CHECK (length(body) <= 2000),
    link TEXT CHECK (link IS NULL OR length(link) <= 512),
    created_at TEXT NOT NULL,
    read_at TEXT
);

CREATE INDEX notifications_user_id ON notifications (user_id, id);
CREATE INDEX notifications_unread ON notifications (user_id, id) WHERE read_at IS NULL;
CREATE INDEX notifications_created_at ON notifications (created_at);
