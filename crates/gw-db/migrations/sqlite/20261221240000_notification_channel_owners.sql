-- Channels owned by one account. A NULL owner marks an instance-wide channel defined by an
-- administrator; an owned channel only receives events of entities its owner owns.
ALTER TABLE notification_channels ADD COLUMN owner_id TEXT;

CREATE INDEX notification_channels_owner ON notification_channels (owner_id);

-- Names are unique per owner; instance-wide channels (NULL owner) share one namespace.
CREATE UNIQUE INDEX notification_channels_owner_name ON notification_channels (COALESCE(owner_id, ''), name);
