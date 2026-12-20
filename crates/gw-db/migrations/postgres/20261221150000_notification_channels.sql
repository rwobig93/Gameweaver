-- Outbound notification channels (generic webhook, Discord webhook) defined by administrators,
-- the queue of deliveries to them and the per-user email subscriptions.
--
-- A channel's destination URL and, for a webhook, its signing secret are sealed together in
-- `secrets`; `host` keeps only the destination host name for display. `events` is a JSON array
-- of event type ids the channel receives. Timestamps are fixed-width RFC 3339 UTC text.
CREATE TABLE notification_channels (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('webhook', 'discord')),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    host TEXT NOT NULL CHECK (length(host) BETWEEN 1 AND 253),
    secret_id TEXT NOT NULL REFERENCES secrets (id) ON DELETE RESTRICT,
    events TEXT NOT NULL CHECK (length(events) <= 1024),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_status TEXT CHECK (last_status IS NULL OR last_status IN ('ok', 'failed')),
    last_error TEXT CHECK (last_error IS NULL OR length(last_error) <= 500),
    last_attempt_at TEXT,
    last_success_at TEXT
);

-- Queued deliveries to channels. A worker sends due rows with retries and backoff.
CREATE TABLE notification_deliveries (
    id TEXT PRIMARY KEY NOT NULL,
    channel_id TEXT NOT NULL REFERENCES notification_channels (id) ON DELETE CASCADE,
    event_type TEXT NOT NULL CHECK (length(event_type) BETWEEN 1 AND 64),
    payload_json TEXT NOT NULL CHECK (length(payload_json) <= 8192),
    status TEXT NOT NULL CHECK (status IN ('queued', 'sent', 'failed')),
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TEXT NOT NULL,
    last_error TEXT CHECK (last_error IS NULL OR length(last_error) <= 500),
    created_at TEXT NOT NULL,
    sent_at TEXT
);

CREATE INDEX notification_deliveries_due ON notification_deliveries (status, next_attempt_at);
CREATE INDEX notification_deliveries_channel ON notification_deliveries (channel_id, status);

-- Event types a user also wants by email; in-app delivery needs no row.
CREATE TABLE notification_subscriptions (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    event_type TEXT NOT NULL CHECK (length(event_type) BETWEEN 1 AND 64),
    channel TEXT NOT NULL CHECK (channel IN ('email')),
    PRIMARY KEY (user_id, event_type, channel)
);
